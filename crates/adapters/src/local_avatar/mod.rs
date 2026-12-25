//! Local avatar adapter: a loopback HTTP + WebSocket host for the bundled
//! renderer page (ADR-0003, issue #219).
//!
//! The renderer page is the WebSocket *client*. The Rust side owns ordering,
//! freshness and authorization:
//!
//! * the renderer mints the epoch (in `hello`), the host mints a strictly
//!   increasing `seq` per epoch starting at 1 (the first frame of every epoch
//!   is `reset`, sent only after `ready`);
//! * the outbound queue is bounded and is never replayed across epochs;
//! * nothing here can block or fail the caller: [`LocalAvatarHandle::enqueue`]
//!   only takes a short mutex and either queues or drops-and-counts.

mod panel;
mod presets;
mod protocol;
mod server;
pub mod vrm;

pub use panel::*;
pub use presets::{PresetKind, PresetMapping, map_preset};
pub use protocol::*;
pub use server::LocalAvatarServer;

/// How many ports above the requested one a fallback bind may try before it
/// asks the OS for any free port (#569).
pub const PORT_FALLBACK_SPAN: u16 = 10;

/// Binds 127.0.0.1 only (never a wider address). With `fallback`, a port that
/// is already in use (and only that error) is replaced by the next
/// [`PORT_FALLBACK_SPAN`] ports and then by an OS-chosen one; the bound port
/// is whatever `local_addr()` reports. Any other error is returned untouched.
pub(crate) fn bind_loopback(port: u16, fallback: bool) -> std::io::Result<std::net::TcpListener> {
    bind_loopback_with(port, fallback, |p| {
        std::net::TcpListener::bind(std::net::SocketAddrV4::new(
            std::net::Ipv4Addr::LOCALHOST,
            p,
        ))
    })
}

fn bind_loopback_with<T>(
    port: u16,
    fallback: bool,
    mut bind: impl FnMut(u16) -> std::io::Result<T>,
) -> std::io::Result<T> {
    let first = bind(port);
    let in_use =
        |r: &std::io::Result<T>| matches!(r, Err(e) if e.kind() == std::io::ErrorKind::AddrInUse);
    // Port 0 already means "any free port"; there is nothing to fall back to.
    if !fallback || port == 0 || !in_use(&first) {
        return first;
    }
    let mut last = first;
    let candidates = (1..=PORT_FALLBACK_SPAN)
        .filter_map(|offset| port.checked_add(offset))
        .chain(std::iter::once(0));
    for candidate in candidates {
        last = bind(candidate);
        if !in_use(&last) {
            break;
        }
    }
    last
}

pub use vrm::{VrmError, VrmMeta, VrmSpec, VrmWarning};

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Max commands sent but not yet acked/rejected. Beyond this the renderer is
/// considered unresponsive (`Degraded`) and sending pauses.
pub(crate) const MAX_IN_FLIGHT: usize = 64;

#[derive(Clone)]
pub struct LocalAvatarConfig {
    /// TCP port on 127.0.0.1. `0` picks an ephemeral port (tests).
    pub port: u16,
    /// Directory of the static renderer bundle; `None` serves 404 for pages.
    pub page_dir: Option<PathBuf>,
    /// Bounded outbound queue capacity; when full, commands are dropped.
    pub queue_capacity: usize,
    /// A queued command older than this when it would be sent is dropped as
    /// expired (the dispatch window has passed).
    pub max_command_age: Duration,
}

impl Default for LocalAvatarConfig {
    fn default() -> Self {
        Self {
            port: 8765,
            page_dir: None,
            queue_capacity: 64,
            max_command_age: Duration::from_millis(250),
        }
    }
}

impl fmt::Debug for LocalAvatarConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalAvatarConfig")
            .field("port", &self.port)
            .field("page_dir", &self.page_dir)
            .field("queue_capacity", &self.queue_capacity)
            .field("max_command_age", &self.max_command_age)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalAvatarState {
    /// No renderer connection.
    Disconnected,
    /// Connected; waiting for `hello` and `ready`.
    Handshaking,
    Ready,
    /// Ready but the renderer has too many unanswered commands.
    Degraded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DropReason {
    /// Outbound queue was full.
    QueueFull,
    /// The command's dispatch window had passed before it could be sent.
    Expired,
    /// No renderer connection.
    NotReady,
    /// Queued for a previous epoch/connection; never replayed.
    StaleEpoch,
    /// The command has no wire form (for example an unknown gaze target).
    Unmapped,
    /// An expression/gesture preset the renderer has no honest equivalent
    /// for; the name is tracked in `LocalAvatarHealth::unmapped_presets`.
    UnmappedPreset,
}

/// Max distinct unmapped preset names tracked; further new names only bump
/// `unmapped_preset_overflow`.
pub const MAX_TRACKED_UNMAPPED_PRESETS: usize = 32;

/// Bounded health snapshot: closed enums for every counter key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalAvatarHealth {
    pub state: LocalAvatarState,
    pub sent: u64,
    pub acked: u64,
    pub rejected: BTreeMap<RejectReason, u64>,
    pub dropped: BTreeMap<DropReason, u64>,
    /// Renderer connections after the first one.
    pub reconnects: u64,
    /// Frames from the renderer that were malformed or out of protocol.
    pub protocol_errors: u64,
    /// Acks/rejects for an unknown epoch or seq.
    pub stray_acks: u64,
    /// Unmapped/unsupported preset name (sanitized, <= 64 chars) -> count.
    /// At most [`MAX_TRACKED_UNMAPPED_PRESETS`] distinct names.
    pub unmapped_presets: BTreeMap<String, u64>,
    /// Unmapped presets whose name did not fit in `unmapped_presets`.
    pub unmapped_preset_overflow: u64,
}

impl LocalAvatarHealth {
    fn new() -> Self {
        Self {
            state: LocalAvatarState::Disconnected,
            sent: 0,
            acked: 0,
            rejected: BTreeMap::new(),
            dropped: BTreeMap::new(),
            reconnects: 0,
            protocol_errors: 0,
            stray_acks: 0,
            unmapped_presets: BTreeMap::new(),
            unmapped_preset_overflow: 0,
        }
    }

    pub fn dropped_count(&self, reason: DropReason) -> u64 {
        self.dropped.get(&reason).copied().unwrap_or(0)
    }

    pub fn rejected_count(&self, reason: RejectReason) -> u64 {
        self.rejected.get(&reason).copied().unwrap_or(0)
    }
}

pub(crate) struct Queued {
    pub cmd: WireCommand,
    pub enqueued: Instant,
}

pub(crate) struct Inner {
    pub queue: VecDeque<Queued>,
    pub health: LocalAvatarHealth,
    pub session_active: bool,
    pub sessions_seen: u64,
    pub selection_revision: u64,
    /// SHA-256 of the model bytes the connected page reported in its `hello`
    /// (#362); `None` while no page is connected.
    pub renderer_model: Option<String>,
    /// What the page should show as the caption now (empty: nothing). Held as
    /// state, not queued, so a full queue or an expired command can never
    /// leave an old line on the stream.
    pub caption: String,
    /// The operator switch. While off the page is told to show nothing.
    pub captions_enabled: bool,
    /// Bumped by every caption change; a session sends only changes made after
    /// it began, so a reloaded page never replays one.
    pub caption_revision: u64,
}

/// Which model file the page is served (#362). `path: None` means the sample
/// that ships in the page directory (`model.vrm`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ActiveModel {
    pub path: Option<PathBuf>,
    /// Operator-installed 2D file in the page directory, not an arbitrary path.
    pub local_name: Option<String>,
    /// The model's SHA-256 (lowercase hex), or empty when nobody has set one.
    /// The page compares it with the one it loaded to know when to reload.
    pub id: String,
}

impl Inner {
    pub fn drop_one(&mut self, reason: DropReason) {
        *self.health.dropped.entry(reason).or_insert(0) += 1;
    }

    /// Drops everything queued, e.g. at an epoch boundary.
    pub fn purge(&mut self, reason: DropReason) {
        let n = self.queue.len() as u64;
        self.queue.clear();
        if n > 0 {
            *self.health.dropped.entry(reason).or_insert(0) += n;
        }
    }
}

pub(crate) struct Shared {
    pub inner: Mutex<Inner>,
    pub model: Mutex<ActiveModel>,
    /// Per-launch secret. Never logged; see the `Debug` impls.
    pub token: String,
    /// `http://127.0.0.1:<port>`: the only acceptable `Origin`.
    pub origin: String,
    /// `127.0.0.1:<port>`: the only acceptable `Host` (DNS-rebinding guard).
    pub host: String,
    pub config: LocalAvatarConfig,
    pub shutdown: AtomicBool,
}

impl Shared {
    pub fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn new(config: LocalAvatarConfig, token: String, port: u16) -> Self {
        Self {
            inner: Mutex::new(Inner {
                queue: VecDeque::new(),
                health: LocalAvatarHealth::new(),
                session_active: false,
                sessions_seen: 0,
                selection_revision: 0,
                renderer_model: None,
                caption: String::new(),
                captions_enabled: true,
                caption_revision: 0,
            }),
            model: Mutex::new(ActiveModel::default()),
            token,
            origin: format!("http://127.0.0.1:{port}"),
            host: format!("127.0.0.1:{port}"),
            config,
            shutdown: AtomicBool::new(false),
        }
    }
}

/// Cloneable, non-blocking producer-side view of the adapter.
#[derive(Clone)]
pub struct LocalAvatarHandle {
    pub(crate) shared: Arc<Shared>,
}

impl fmt::Debug for LocalAvatarHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalAvatarHandle")
            .field("origin", &self.shared.origin)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

impl LocalAvatarHandle {
    /// Never blocks on the renderer or the network: queue or drop-and-count.
    pub fn enqueue(&self, cmd: WireCommand) -> Result<(), DropReason> {
        let mut inner = self.shared.lock();
        let reason = if inner.health.state == LocalAvatarState::Disconnected {
            Some(DropReason::NotReady)
        } else if inner.queue.len() >= self.shared.config.queue_capacity {
            Some(DropReason::QueueFull)
        } else {
            None
        };
        if let Some(reason) = reason {
            inner.drop_one(reason);
            return Err(reason);
        }
        inner.queue.push_back(Queued {
            cmd,
            enqueued: Instant::now(),
        });
        Ok(())
    }

    /// Replaces the caption the page shows; `None` clears it. Never blocks.
    /// The text is flattened and bounded by [`caption_text`].
    pub fn set_caption(&self, text: Option<&str>) {
        let next = text.map(caption_text).unwrap_or_default();
        let mut inner = self.shared.lock();
        if inner.caption != next {
            inner.caption = next;
            inner.caption_revision += 1;
        }
    }

    /// The operator's caption switch, on by default. It applies to the line on
    /// screen at once, and so does turning it back on while speech goes on.
    pub fn set_captions_enabled(&self, enabled: bool) {
        let mut inner = self.shared.lock();
        if inner.captions_enabled != enabled {
            inner.captions_enabled = enabled;
            inner.caption_revision += 1;
        }
    }

    pub fn captions_enabled(&self) -> bool {
        self.shared.lock().captions_enabled
    }

    /// Counts a preset that was deliberately not sent (unsupported by the
    /// renderer, or unknown). Bounded: see [`MAX_TRACKED_UNMAPPED_PRESETS`].
    pub fn record_unmapped_preset(&self, name: &str) {
        let key = presets::tracked_name(name);
        let mut inner = self.shared.lock();
        inner.drop_one(DropReason::UnmappedPreset);
        let health = &mut inner.health;
        if let Some(count) = health.unmapped_presets.get_mut(&key) {
            *count += 1;
        } else if health.unmapped_presets.len() < MAX_TRACKED_UNMAPPED_PRESETS {
            health.unmapped_presets.insert(key, 1);
        } else {
            health.unmapped_preset_overflow += 1;
        }
    }

    /// Counts a command that could not be mapped to a wire command.
    pub fn record_drop(&self, reason: DropReason) {
        self.shared.lock().drop_one(reason);
    }

    /// Chooses the model file the avatar page is served and loads (#362). The
    /// page notices the changed `id` on its next poll and reloads; no restart.
    /// `path: None` serves the sample in the page directory. `id` is the
    /// model's SHA-256 in lowercase hex. The path is chosen by the composition
    /// root from its own model store, never from a request.
    pub fn set_active_model(&self, path: Option<PathBuf>, id: &str) {
        self.replace_active_model(ActiveModel {
            path,
            local_name: None,
            id: id.to_owned(),
        });
    }

    /// Trusted composition/controller callers select an already validated local
    /// file. The renderer discovers its format through the authenticated poll.
    pub fn set_active_local_model(&self, name: &str, id: &str) {
        self.replace_active_model(ActiveModel {
            path: None,
            local_name: Some(name.to_owned()),
            id: id.to_owned(),
        });
    }

    fn replace_active_model(&self, next: ActiveModel) {
        let mut model = self.shared.model.lock().unwrap_or_else(|e| e.into_inner());
        if *model != next {
            let mut inner = self.shared.lock();
            *model = next;
            inner.selection_revision += 1;
            inner.purge(DropReason::StaleEpoch);
            inner.health.state = LocalAvatarState::Disconnected;
            inner.renderer_model = None;
        }
    }

    pub fn active_local_name(&self) -> Option<String> {
        self.shared
            .model
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .local_name
            .clone()
    }

    pub fn page_dir(&self) -> Option<&std::path::Path> {
        self.shared.config.page_dir.as_deref()
    }

    /// The SHA-256 of the model the connected page says it loaded, or `None`
    /// when no page is connected.
    pub fn renderer_model(&self) -> Option<String> {
        self.shared.lock().renderer_model.clone()
    }

    pub fn health(&self) -> LocalAvatarHealth {
        self.shared.lock().health.clone()
    }

    pub fn origin(&self) -> &str {
        &self.shared.origin
    }
}

#[cfg(test)]
mod bind_fallback_tests {
    use super::*;
    use std::io::{Error, ErrorKind};

    fn busy() -> Error {
        Error::new(ErrorKind::AddrInUse, "busy")
    }

    #[test]
    fn a_busy_port_moves_to_the_next_free_one() {
        let mut tried = Vec::new();
        let got = bind_loopback_with(8765, true, |p| {
            tried.push(p);
            if p < 8767 { Err(busy()) } else { Ok(p) }
        });
        assert_eq!(got.unwrap(), 8767);
        assert_eq!(tried, [8765, 8766, 8767]);
    }

    #[test]
    fn the_fallback_is_bounded_and_ends_with_an_os_chosen_port() {
        let mut tried = Vec::new();
        let got = bind_loopback_with(8765, true, |p| {
            tried.push(p);
            if p == 0 { Ok(40000) } else { Err(busy()) }
        });
        assert_eq!(got.unwrap(), 40000);
        assert_eq!(tried.len(), 1 + usize::from(PORT_FALLBACK_SPAN) + 1);
        assert_eq!(tried.last(), Some(&0));
        let mut all_busy = 0;
        let err = bind_loopback_with(8765, true, |_| -> std::io::Result<u16> {
            all_busy += 1;
            Err(busy())
        })
        .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AddrInUse);
        assert_eq!(all_busy, 12);
    }

    #[test]
    fn the_top_of_the_port_range_does_not_overflow() {
        let mut tried = Vec::new();
        let _ = bind_loopback_with(65535, true, |p| {
            tried.push(p);
            if p == 0 { Ok(p) } else { Err(busy()) }
        });
        assert_eq!(tried, [65535, 0]);
    }

    #[test]
    fn only_addr_in_use_falls_back() {
        let mut calls = 0;
        let err = bind_loopback_with(8765, true, |_| -> std::io::Result<u16> {
            calls += 1;
            Err(Error::new(ErrorKind::PermissionDenied, "denied"))
        })
        .unwrap_err();
        assert_eq!((calls, err.kind()), (1, ErrorKind::PermissionDenied));
    }

    #[test]
    fn opting_out_or_asking_for_port_zero_binds_once() {
        let mut calls = 0;
        let err = bind_loopback_with(8765, false, |_| -> std::io::Result<u16> {
            calls += 1;
            Err(busy())
        })
        .unwrap_err();
        assert_eq!((calls, err.kind()), (1, ErrorKind::AddrInUse));
    }
}
