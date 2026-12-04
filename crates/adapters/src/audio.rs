use aivtuber_domain::{EngineError, EngineErrorKind};
use aivtuber_proctree::{ProcessTree, TreeEnd};
use std::collections::VecDeque;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const AUDIO_SCHEME: &str = "audio://";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessAudioConfig {
    pub root: PathBuf,
    pub program: String,
    pub args: Vec<String>,
}

impl Default for ProcessAudioConfig {
    fn default() -> Self {
        Self {
            root: PathBuf::from("."),
            program: "ffplay".to_owned(),
            args: vec![
                "-nodisp".to_owned(),
                "-autoexit".to_owned(),
                "-loglevel".to_owned(),
                "error".to_owned(),
                "-af".to_owned(),
                "atempo={tempo}".to_owned(),
                "{audio}".to_owned(),
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioPlayRequest {
    /// 呼び出し側（アプリ層の generation 等）が割り当てる任意の再生識別子 (#354)。
    /// キューに先行投入された未開始フレーズのリコールに使用する。
    pub id: Option<u64>,
    pub audio_ref: String,
    pub speed_factor: f64,
    /// A later phrase of a reply that is already playing (#83 S3d). A backend
    /// that queues gaplessly appends it behind the audio in flight; every
    /// other backend treats it like any other request.
    pub continuation: bool,
}

/// Largest fade a stop request may ask for (ADR-0005 S-3).
pub const MAX_AUDIO_STOP_FADE_MS: u32 = 150;

/// What an [`AudioPlayer::stop`] request did, so the caller can report it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioStopOutcome {
    /// Nothing was audible or tracked.
    NothingPlaying,
    /// The volume ramps to silence over `fade_ms`, then playback ends. The
    /// call itself returned at once.
    Faded { fade_ms: u32 },
    /// Playback was ended abruptly: the backend cannot ramp (an external
    /// player process) or no fade was requested.
    HardStopped,
    /// The backend has no stop; audio already started plays out.
    Unsupported,
    /// A stop was issued to an external player but its whole process tree
    /// could not be confirmed gone (a launcher shim's child may still be
    /// sounding, #570). Never counts as silent.
    TreeUnconfirmed,
}

pub trait AudioPlayer: Send + Sync {
    fn play(&self, request: &AudioPlayRequest) -> Result<(), EngineError>;

    /// Stop what this player started, fading over at most `fade_ms` when the
    /// backend can. It carries no authority: callers (the app's own cancel
    /// path) decide when to call it. The default is "cannot stop".
    fn stop(&self, fade_ms: u32) -> Result<AudioStopOutcome, EngineError> {
        let _ = fade_ms;
        Ok(AudioStopOutcome::Unsupported)
    }

    /// Whether this backend can be handed a continuation phrase *before* the
    /// previous one has ended and then start it sample-exactly behind it
    /// (#83 S3d). Only then may the app release continuation commands a short
    /// lookahead early. The default is `false`: the command is handed over at
    /// its logical start, as for the process player.
    fn supports_gapless_queue(&self) -> bool {
        false
    }

    /// まだ最初のサンプルが出力されていないキュー内アイテムを識別子で取り消す (#354)。
    fn cancel_queued(&self, id: u64) -> bool {
        let _ = id;
        false
    }
}

/// Playback processes still alive, so a stop can end them. Bounded.
const MAX_TRACKED_PROCESSES: usize = 16;
const REAP_POLL: Duration = Duration::from_millis(20);

/// Phrases that may wait for the player tree in flight (#575). A reply is
/// at most a few phrases and the app hands one over per logical start, so a
/// longer line is a stall, not a reply.
pub const MAX_QUEUED_PLAYS: usize = 4;

/// How long a phrase may wait behind the tree in flight before it is stale and
/// dropped instead of played. Normal operation waits only for the previous
/// phrase's player start-up and device tail (a few hundred ms); this bound
/// exists so a stalled player can never release a backlog of old speech at
/// once. It is a playback-adapter wall-clock bound: the scheduler's logical
/// times (ADR-0004) are untouched.
pub const QUEUED_PLAY_MAX_WAIT: Duration = Duration::from_millis(3_000);

#[derive(Debug)]
struct Tracked {
    id: u64,
    tree: ProcessTree,
}

#[derive(Debug)]
struct Queued {
    /// The caller's [`AudioPlayRequest::id`], for [`AudioPlayer::cancel_queued`].
    request_id: Option<u64>,
    request: AudioPlayRequest,
    queued_at: Instant,
}

/// What the serializing queue did, for health and tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProcessAudioQueueStats {
    /// Phrases that had to wait for the tree in flight.
    pub queued: u64,
    /// Waited longer than [`QUEUED_PLAY_MAX_WAIT`] and were dropped unplayed.
    pub dropped_stale: u64,
    /// Pushed out because [`MAX_QUEUED_PLAYS`] were already waiting.
    pub dropped_overflow: u64,
}

#[derive(Debug, Default)]
struct State {
    running: Vec<Tracked>,
    queue: VecDeque<Queued>,
    next_id: u64,
    stats: ProcessAudioQueueStats,
}

#[derive(Debug)]
struct Inner {
    config: ProcessAudioConfig,
    state: Mutex<State>,
}

/// At most one player tree is audible at a time (#575): a phrase handed over
/// while a tree is still running waits for it (bounded, see
/// [`QUEUED_PLAY_MAX_WAIT`]) instead of starting a second tree on top. `stop`
/// ends the tree in flight and empties the queue, so operator stop, mute and
/// barge-in silence everything.
#[derive(Debug, Clone)]
pub struct ProcessAudioPlayer {
    inner: Arc<Inner>,
}

impl ProcessAudioPlayer {
    pub fn new(config: ProcessAudioConfig) -> Result<Self, EngineError> {
        if config.root.as_os_str().is_empty() {
            return Err(engine_error(
                EngineErrorKind::InvalidRequest,
                "audio root must not be empty",
            ));
        }
        if config.program.trim().is_empty() {
            return Err(engine_error(
                EngineErrorKind::InvalidRequest,
                "audio player program must not be empty",
            ));
        }
        if !config.args.iter().any(|arg| arg.contains("{audio}")) {
            return Err(engine_error(
                EngineErrorKind::InvalidRequest,
                "audio player args must contain {audio}",
            ));
        }
        Ok(Self {
            inner: Arc::new(Inner {
                config,
                state: Mutex::new(State::default()),
            }),
        })
    }

    /// Playback processes started by this player that are still running.
    pub fn tracked_processes(&self) -> usize {
        let mut state = self.inner.lock();
        state
            .running
            .retain_mut(|tracked| tracked.tree.is_running());
        state.running.len()
    }

    /// Phrases waiting for the tree in flight.
    pub fn queued_plays(&self) -> usize {
        self.inner.lock().queue.len()
    }

    pub fn queue_stats(&self) -> ProcessAudioQueueStats {
        self.inner.lock().stats
    }

    pub fn config(&self) -> &ProcessAudioConfig {
        &self.inner.config
    }

    pub fn resolve_reference(&self, audio_ref: &str) -> Result<PathBuf, EngineError> {
        resolve_audio_reference(&self.inner.config.root, audio_ref)
    }

    #[cfg(test)]
    fn expanded_args(&self, path: &Path, speed_factor: f64) -> Result<Vec<String>, EngineError> {
        self.inner.expanded_args(path, speed_factor)
    }

    /// Start the configured process player and return the child handle.
    ///
    /// The tracked form exists so the #101 benchmark can measure process
    /// startup and stop latency without duplicating command construction or
    /// weakening path validation. It bypasses the serializing queue.
    pub fn start_tracked(&self, request: &AudioPlayRequest) -> Result<ProcessTree, EngineError> {
        self.inner.start_tracked(request)
    }
}

impl Inner {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn expanded_args(&self, path: &Path, speed_factor: f64) -> Result<Vec<String>, EngineError> {
        if !speed_factor.is_finite() || speed_factor <= 0.0 {
            return Err(engine_error(
                EngineErrorKind::InvalidRequest,
                "audio speed_factor must be finite and positive",
            ));
        }
        let audio = path.to_string_lossy();
        let tempo = format!("{:.6}", 1.0 / speed_factor);
        Ok(self
            .config
            .args
            .iter()
            .map(|arg| arg.replace("{audio}", &audio).replace("{tempo}", &tempo))
            .collect())
    }

    fn start_tracked(&self, request: &AudioPlayRequest) -> Result<ProcessTree, EngineError> {
        let candidate = resolve_audio_reference(&self.config.root, &request.audio_ref)?;
        let path = validate_audio_path(&self.config.root, &candidate)?;
        let args = self.expanded_args(&path, request.speed_factor)?;
        // The whole tree, not just the program: a launcher shim (Chocolatey,
        // Scoop) starts the real player as a child, and ending only the shim
        // leaves the voice playing (#570).
        let mut command = Command::new(&self.config.program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        ProcessTree::spawn(&mut command).map_err(|error| {
            engine_error(
                EngineErrorKind::Unavailable,
                format!("failed to start audio player: {error}"),
            )
        })
    }

    /// Start `request` as the tree in flight. The caller holds the state lock.
    fn launch(
        self: &Arc<Self>,
        state: &mut State,
        request: &AudioPlayRequest,
    ) -> Result<(), EngineError> {
        let tree = self.start_tracked(request)?;
        let id = state.next_id;
        state.next_id += 1;
        state
            .running
            .retain_mut(|tracked| tracked.tree.is_running());
        // Never more than the bound: the oldest is ended rather than left
        // running untracked.
        while state.running.len() >= MAX_TRACKED_PROCESSES {
            let oldest = state.running.remove(0);
            end_tree(oldest.tree);
        }
        state.running.push(Tracked { id, tree });
        // The waiter only reaps a tree that exits on its own and then starts
        // the next queued phrase; a stop takes the tree out of the list first.
        let inner = Arc::clone(self);
        thread::spawn(move || inner.watch(id));
        Ok(())
    }

    fn watch(self: Arc<Self>, id: u64) {
        loop {
            thread::sleep(REAP_POLL);
            let mut state = self.lock();
            // Another caller may already have reaped this tree
            // (`tracked_processes`, `play`), and a stop removes it: either way
            // the tree is gone, and whatever waits must still get its turn.
            // After a stop the queue is empty, so this is a no-op there.
            if let Some(position) = state.running.iter().position(|tracked| tracked.id == id) {
                if state.running[position].tree.is_running() {
                    continue;
                }
                state.running.remove(position);
            }
            self.start_next(&mut state);
            return;
        }
    }

    /// Start the oldest queued phrase that is not stale, if nothing sounds.
    fn start_next(self: &Arc<Self>, state: &mut State) {
        state
            .running
            .retain_mut(|tracked| tracked.tree.is_running());
        while state.running.is_empty() {
            let Some(next) = state.queue.pop_front() else {
                return;
            };
            if next.queued_at.elapsed() > QUEUED_PLAY_MAX_WAIT {
                state.stats.dropped_stale += 1;
                continue;
            }
            // A phrase that cannot start is dropped like a failed play; the
            // next one gets its turn.
            let _ = self.launch(state, &next.request);
        }
    }
}

impl AudioPlayer for ProcessAudioPlayer {
    fn play(&self, request: &AudioPlayRequest) -> Result<(), EngineError> {
        let mut state = self.inner.lock();
        state
            .running
            .retain_mut(|tracked| tracked.tree.is_running());
        if state.running.is_empty() && state.queue.is_empty() {
            return self.inner.launch(&mut state, request);
        }
        // Validate now so a bad reference is reported to the caller as before
        // instead of vanishing in the queue.
        let candidate = resolve_audio_reference(&self.inner.config.root, &request.audio_ref)?;
        validate_audio_path(&self.inner.config.root, &candidate)?;
        self.inner.expanded_args(&candidate, request.speed_factor)?;
        while state.queue.len() >= MAX_QUEUED_PLAYS {
            state.queue.pop_front();
            state.stats.dropped_overflow += 1;
        }
        state.stats.queued += 1;
        state.queue.push_back(Queued {
            request_id: request.id,
            request: request.clone(),
            queued_at: Instant::now(),
        });
        // No tree is alive but phrases are queued (their waiter just ended):
        // do not leave the new one stranded.
        self.inner.start_next(&mut state);
        Ok(())
    }

    /// An external player cannot be faded from outside: its whole
    /// process tree is killed (a launcher shim's child included, #570) and the
    /// outcome says so only when the tree is known to be gone; otherwise it is
    /// [`AudioStopOutcome::TreeUnconfirmed`]. Phrases waiting behind it are
    /// discarded. Bounded (`CONFIRM_BOUND`), never waits on a stuck process.
    fn stop(&self, fade_ms: u32) -> Result<AudioStopOutcome, EngineError> {
        let _ = fade_ms;
        let (taken, _) = {
            let mut state = self.inner.lock();
            let queued = std::mem::take(&mut state.queue);
            (std::mem::take(&mut state.running), queued)
        };
        let mut ended = false;
        let mut unconfirmed = false;
        for mut tracked in taken {
            if tracked.tree.is_running() {
                ended = true;
                unconfirmed |= tracked.tree.kill() == TreeEnd::Unconfirmed;
            }
            end_tree(tracked.tree);
        }
        Ok(if unconfirmed {
            AudioStopOutcome::TreeUnconfirmed
        } else if ended {
            AudioStopOutcome::HardStopped
        } else {
            AudioStopOutcome::NothingPlaying
        })
    }

    fn cancel_queued(&self, id: u64) -> bool {
        let mut state = self.inner.lock();
        let before = state.queue.len();
        state.queue.retain(|queued| queued.request_id != Some(id));
        state.queue.len() != before
    }
}

/// Kill what is left of a tree and reap it off-thread (a no-op for a tree
/// that already ended; dropping a still-running tree also ends it).
fn end_tree(mut tree: ProcessTree) {
    thread::spawn(move || {
        let _ = tree.kill();
        let _ = tree.wait();
    });
}

pub(crate) fn resolve_audio_reference(
    root: &Path,
    audio_ref: &str,
) -> Result<PathBuf, EngineError> {
    let relative = audio_ref.strip_prefix(AUDIO_SCHEME).ok_or_else(|| {
        engine_error(
            EngineErrorKind::InvalidRequest,
            "audio reference must use audio://",
        )
    })?;
    if relative.trim().is_empty() {
        return Err(engine_error(
            EngineErrorKind::InvalidRequest,
            "audio reference path must not be empty",
        ));
    }
    let relative_path = Path::new(relative);
    let invalid = relative_path.is_absolute()
        || relative_path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        });
    if invalid {
        return Err(engine_error(
            EngineErrorKind::InvalidRequest,
            "audio reference must remain under the configured root",
        ));
    }
    Ok(root.join(relative_path))
}

pub(crate) fn validate_audio_path(root: &Path, path: &Path) -> Result<PathBuf, EngineError> {
    let root = root.canonicalize().map_err(|error| {
        engine_error(
            EngineErrorKind::Unavailable,
            format!("audio root is unavailable: {error}"),
        )
    })?;
    let resolved = path.canonicalize().map_err(|error| {
        engine_error(
            EngineErrorKind::Unavailable,
            format!("audio file is unavailable: {error}"),
        )
    })?;
    if !resolved.starts_with(&root) {
        return Err(engine_error(
            EngineErrorKind::Unauthorized,
            "audio reference resolved outside the configured root",
        ));
    }
    if !resolved.is_file() {
        return Err(engine_error(
            EngineErrorKind::Unavailable,
            "audio reference is not a regular file",
        ));
    }
    Ok(resolved)
}

pub(crate) fn engine_error(kind: EngineErrorKind, message: impl Into<String>) -> EngineError {
    EngineError::new(kind, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root() -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("aivtuber-audio-{unique}"));
        fs::create_dir_all(&root).expect("temp root");
        root
    }

    #[test]
    fn audio_reference_is_scoped_to_root() {
        let root = temp_root();
        let player = ProcessAudioPlayer::new(ProcessAudioConfig {
            root: root.clone(),
            program: "player".to_owned(),
            args: vec!["{audio}".to_owned()],
        })
        .expect("player");

        assert_eq!(
            player
                .resolve_reference("audio://starter/reaction.opus")
                .expect("reference"),
            root.join("starter/reaction.opus")
        );
        assert!(player.resolve_reference("audio://../secret").is_err());
        assert!(player.resolve_reference("/tmp/secret").is_err());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn command_arguments_expand_without_shell_interpolation() {
        let player = ProcessAudioPlayer::new(ProcessAudioConfig {
            root: PathBuf::from("/tmp/audio root"),
            program: "player".to_owned(),
            args: vec!["--tempo={tempo}".to_owned(), "--file={audio}".to_owned()],
        })
        .expect("player");

        let args = player
            .expanded_args(Path::new("/tmp/audio root/clip.opus"), 2.0)
            .expect("args");
        assert_eq!(args[0], "--tempo=0.500000");
        assert_eq!(args[1], "--file=/tmp/audio root/clip.opus");
    }

    #[test]
    fn player_requires_audio_placeholder() {
        let error = ProcessAudioPlayer::new(ProcessAudioConfig {
            root: PathBuf::from("."),
            program: "player".to_owned(),
            args: vec!["--quiet".to_owned()],
        })
        .expect_err("placeholder");
        assert_eq!(error.kind, EngineErrorKind::InvalidRequest);
    }
}
