//! Output-only bridge to PuruPuru PNGTuber's local OBS input API.
//! The upstream app owns the avatar, rendering and input decay.

use crate::{GazeTarget, JsonHttpRequestTransport, UreqJsonTransport};
use serde::Serialize;
use serde_json::Value;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const FRAME_INTERVAL: Duration = Duration::from_millis(34);
const MAX_INPUT_AGE: Duration = Duration::from_millis(120);
const REQUEST_TIMEOUT: Duration = Duration::from_millis(100);
const PROBE_INTERVAL: Duration = Duration::from_secs(1);
const GAZE_HOLD: Duration = Duration::from_millis(1_200);

#[derive(Debug, Clone, Copy)]
pub enum PuruPuruMotion {
    Gaze(GazeTarget),
    Mouth(f64),
    Reset,
}

#[derive(Debug, Default)]
struct Pose {
    gaze: Option<(Instant, GazeTarget)>,
    mouth: Option<(Instant, f64)>,
}

impl Pose {
    fn update(&mut self, now: Instant, motion: PuruPuruMotion) {
        match motion {
            PuruPuruMotion::Gaze(target) => self.gaze = Some((now, target)),
            PuruPuruMotion::Mouth(weight) => self.mouth = Some((now, weight)),
            PuruPuruMotion::Reset => {
                self.gaze = Some((now, GazeTarget::Camera));
                self.mouth = Some((now, 0.0));
            }
        }
    }

    fn merge_fresh(&mut self, input: Self, now: Instant) -> bool {
        let gaze = fresh(input.gaze, now, MAX_INPUT_AGE);
        let mouth = fresh(input.mouth, now, MAX_INPUT_AGE);
        self.gaze = gaze.or(self.gaze);
        self.mouth = mouth.or(self.mouth);
        gaze.is_some() || mouth.is_some()
    }

    fn frame(&self, now: Instant) -> ObsInput {
        let (angle_x, angle_y) = match fresh(self.gaze, now, GAZE_HOLD).map(|(_, target)| target) {
            None | Some(GazeTarget::Camera) => (0.0, 0.0),
            Some(GazeTarget::Chat) => (-0.55, 0.0),
            Some(GazeTarget::Game) => (0.45, -0.1),
            Some(GazeTarget::Speaker) => (0.0, 0.15),
            Some(GazeTarget::Away) => (0.7, 0.15),
        };
        let voice_raw = fresh(self.mouth, now, MAX_INPUT_AGE).map_or(0.0, |(_, weight)| weight);
        ObsInput {
            angle_x,
            angle_y,
            voice_raw,
        }
    }
}

fn fresh<T: Copy>(
    sample: Option<(Instant, T)>,
    now: Instant,
    limit: Duration,
) -> Option<(Instant, T)> {
    sample.filter(|(at, _)| now.saturating_duration_since(*at) < limit)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ObsInput {
    angle_x: f64,
    angle_y: f64,
    voice_raw: f64,
}

/// Only the worker makes HTTP requests. The mailbox keeps the most recent
/// value for each control, so a slow or absent sidecar cannot build a backlog.
pub struct PuruPuruBridge {
    pending: Arc<Mutex<Pose>>,
    reachable: Arc<AtomicBool>,
    shutdown: Option<mpsc::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl PuruPuruBridge {
    pub fn start(port: u16) -> io::Result<Self> {
        if port == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "PuruPuru port must be nonzero",
            ));
        }
        Self::spawn(port, UreqJsonTransport::default())
    }

    fn spawn(port: u16, http: impl JsonHttpRequestTransport + 'static) -> io::Result<Self> {
        let pending = Arc::new(Mutex::new(Pose::default()));
        let reachable = Arc::new(AtomicBool::new(false));
        let (shutdown, stopped) = mpsc::channel();
        let worker = {
            let pending = Arc::clone(&pending);
            let reachable = Arc::clone(&reachable);
            thread::Builder::new()
                .name("purupuru-avatar".to_owned())
                .spawn(move || {
                    run(port, &http, &pending, &reachable, stopped);
                })?
        };
        Ok(Self {
            pending,
            reachable,
            shutdown: Some(shutdown),
            worker: Some(worker),
        })
    }

    pub fn reachable(&self) -> bool {
        self.reachable.load(Ordering::Acquire)
    }

    pub fn submit(&self, motion: PuruPuruMotion) -> bool {
        if let PuruPuruMotion::Mouth(weight) = motion
            && !(0.0..=1.0).contains(&weight)
        {
            return false;
        }
        let mut pending = self.pending.lock().expect("PuruPuru mailbox");
        if !self.reachable() {
            return false;
        }
        pending.update(Instant::now(), motion);
        true
    }
}

impl Drop for PuruPuruBridge {
    fn drop(&mut self) {
        self.shutdown.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn run(
    port: u16,
    http: &impl JsonHttpRequestTransport,
    pending: &Mutex<Pose>,
    reachable: &AtomicBool,
    stopped: mpsc::Receiver<()>,
) {
    let origin = format!("http://127.0.0.1:{port}");
    let input_endpoint = format!("{origin}/api/obs/input");
    let config_endpoint = format!("{origin}/api/obs/config");
    let mut pose = Pose::default();
    let mut next_probe = Instant::now();
    loop {
        let now = Instant::now();
        let input = std::mem::take(&mut *pending.lock().expect("PuruPuru mailbox"));
        let was_reachable = reachable.load(Ordering::Acquire);
        if was_reachable && pose.merge_fresh(input, now) {
            let body = serde_json::to_vec(&pose.frame(now)).expect("numeric PuruPuru input");
            let ok = request(http, "POST", &input_endpoint, &body).is_some_and(|response| {
                response["ok"].as_bool() == Some(true) && response["seq"].is_u64()
            });
            if !ok {
                let mut pending = pending.lock().expect("PuruPuru mailbox");
                reachable.store(false, Ordering::Release);
                *pending = Pose::default();
                pose = Pose::default();
            }
            next_probe = Instant::now() + PROBE_INTERVAL;
        } else if now >= next_probe {
            let ok = request(http, "GET", &config_endpoint, &[]).is_some_and(|response| {
                matches!(
                    response["preset"].as_str(),
                    Some("light" | "standard" | "high")
                )
            });
            let mut pending = pending.lock().expect("PuruPuru mailbox");
            reachable.store(ok, Ordering::Release);
            if !ok {
                *pending = Pose::default();
                pose = Pose::default();
            }
            next_probe = Instant::now() + PROBE_INTERVAL;
        }
        if stopped.recv_timeout(FRAME_INTERVAL.saturating_sub(now.elapsed()))
            != Err(mpsc::RecvTimeoutError::Timeout)
        {
            return;
        }
    }
}

fn request(
    http: &impl JsonHttpRequestTransport,
    method: &str,
    endpoint: &str,
    body: &[u8],
) -> Option<Value> {
    let response = http
        .request_json(method, endpoint, None, body, REQUEST_TIMEOUT)
        .ok()?;
    (response.status == 200)
        .then(|| serde_json::from_slice(&response.body).ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HttpResponse, HttpTransportError};
    use serde_json::json;

    #[test]
    fn samples_merge_by_control_and_expire_without_new_input() {
        let now = Instant::now();
        let mut pose = Pose::default();
        let mut changes = Pose::default();
        changes.update(now, PuruPuruMotion::Mouth(0.25));
        changes.update(now, PuruPuruMotion::Gaze(GazeTarget::Chat));
        changes.update(now, PuruPuruMotion::Mouth(0.8));
        assert!(pose.merge_fresh(changes, now));
        assert_eq!(
            serde_json::to_value(pose.frame(now)).unwrap(),
            json!({"angleX": -0.55, "angleY": 0.0, "voiceRaw": 0.8})
        );

        let later = now + MAX_INPUT_AGE;
        let mut old = Pose::default();
        old.update(now, PuruPuruMotion::Mouth(1.0));
        assert!(!pose.merge_fresh(old, later));
        assert_eq!(pose.frame(later).voice_raw, 0.0);
        assert_eq!(pose.frame(later).angle_x, -0.55);
        assert_eq!(pose.frame(now + GAZE_HOLD).angle_x, 0.0);

        let mut reset = Pose::default();
        reset.update(later, PuruPuruMotion::Reset);
        assert!(pose.merge_fresh(reset, later));
        assert_eq!(
            serde_json::to_value(pose.frame(later)).unwrap(),
            json!({"angleX": 0.0, "angleY": 0.0, "voiceRaw": 0.0})
        );
    }

    struct Sidecar {
        fail_post: Arc<AtomicBool>,
        allow_probe: Arc<AtomicBool>,
        frames: mpsc::Sender<Value>,
    }

    impl JsonHttpRequestTransport for Sidecar {
        fn request_json(
            &self,
            method: &str,
            endpoint: &str,
            bearer_token: Option<&str>,
            body: &[u8],
            timeout: Duration,
        ) -> Result<HttpResponse, HttpTransportError> {
            assert_eq!(timeout, REQUEST_TIMEOUT);
            assert!(bearer_token.is_none());
            let data = match method {
                "GET" => {
                    assert_eq!(endpoint, "http://127.0.0.1:8223/api/obs/config");
                    assert!(body.is_empty());
                    if !self.allow_probe.load(Ordering::Relaxed) {
                        return Err(HttpTransportError::Timeout);
                    }
                    json!({"preset":"light"})
                }
                "POST" => {
                    assert_eq!(endpoint, "http://127.0.0.1:8223/api/obs/input");
                    self.frames
                        .send(serde_json::from_slice(body).unwrap())
                        .unwrap();
                    if self.fail_post.load(Ordering::Relaxed) {
                        return Err(HttpTransportError::Timeout);
                    }
                    json!({"ok":true,"seq":1})
                }
                _ => panic!("unexpected method"),
            };
            Ok(HttpResponse {
                status: 200,
                body: serde_json::to_vec(&data).unwrap(),
                content_type: Some("application/json".to_owned()),
            })
        }
    }

    fn wait_for(bridge: &PuruPuruBridge, reachable: bool) {
        let deadline = Instant::now() + Duration::from_secs(4);
        while bridge.reachable() != reachable {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn failed_posts_drop_input_and_recovery_needs_fresh_motion() {
        let (frames, received) = mpsc::channel();
        let fail_post = Arc::new(AtomicBool::new(true));
        let allow_probe = Arc::new(AtomicBool::new(true));
        let bridge = PuruPuruBridge::spawn(
            8223,
            Sidecar {
                fail_post: Arc::clone(&fail_post),
                allow_probe: Arc::clone(&allow_probe),
                frames,
            },
        )
        .unwrap();
        wait_for(&bridge, true);
        assert!(!bridge.submit(PuruPuruMotion::Mouth(f64::NAN)));
        allow_probe.store(false, Ordering::Relaxed);
        assert!(bridge.submit(PuruPuruMotion::Gaze(GazeTarget::Game)));
        assert_eq!(
            received.recv_timeout(Duration::from_secs(2)).unwrap()["angleX"],
            0.45
        );
        wait_for(&bridge, false);
        assert!(!bridge.submit(PuruPuruMotion::Mouth(1.0)));

        fail_post.store(false, Ordering::Relaxed);
        allow_probe.store(true, Ordering::Relaxed);
        wait_for(&bridge, true);
        assert!(received.try_recv().is_err());
        assert!(bridge.submit(PuruPuruMotion::Mouth(0.6)));
        let frame = received.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(frame, json!({"angleX":0.0,"angleY":0.0,"voiceRaw":0.6}));
    }
}
