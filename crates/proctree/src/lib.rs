//! Spawn an external program and end its *whole process tree* (#570).
//!
//! `Child::kill` ends only the process that was spawned. A launcher shim
//! (a Chocolatey or Scoop `ffplay.exe`, a wrapper script) starts the real
//! program as a child and waits for it, so killing the shim leaves the real
//! program running. For an audio player that means an operator stop that does
//! not silence the voice. A [`ProcessTree`] therefore puts the program in a
//! Windows Job Object (`KILL_ON_JOB_CLOSE`) or a Unix process group, and
//! [`ProcessTree::kill`] ends every member and says whether it is *known* to
//! be gone.
//!
//! This is the only crate in the workspace that uses `unsafe`; every block
//! is a single OS call with its invariant stated.
#![deny(unsafe_op_in_unsafe_fn)]

use std::io;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus};
use std::time::{Duration, Instant};

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as sys;
#[cfg(windows)]
use windows as sys;

/// How long [`ProcessTree::kill`] waits to confirm the tree is gone. It must
/// stay well inside the app's stop bound (100 ms); a SIGKILL or job
/// termination completes in well under a millisecond.
pub const CONFIRM_BOUND: Duration = Duration::from_millis(40);
const CONFIRM_POLL: Duration = Duration::from_millis(1);

/// What a [`ProcessTree::kill`] achieved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeEnd {
    /// Every process of the tree is known to have ended.
    Gone,
    /// The kill was issued but the tree could not be confirmed gone: the
    /// confirmation bound passed, or the program could not be placed in a
    /// job (so descendants cannot be tracked). Audio may still be audible.
    Unconfirmed,
}

/// A spawned program and, where the OS allows, all its descendants.
#[derive(Debug)]
pub struct ProcessTree {
    child: Child,
    tracking: sys::Tracking,
}

impl ProcessTree {
    /// Spawn `command` so that its descendants can be ended with it.
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let (child, tracking) = sys::spawn(command)?;
        Ok(Self { child, tracking })
    }

    /// Take the piped standard streams the command was configured with
    /// (`Stdio::piped()`), so a caller can speak a line protocol with the
    /// program while the tree still owns its lifetime. Each is `None` when it
    /// was not piped or was already taken.
    pub fn take_stdio(&mut self) -> (Option<ChildStdin>, Option<ChildStdout>, Option<ChildStderr>) {
        (
            self.child.stdin.take(),
            self.child.stdout.take(),
            self.child.stderr.take(),
        )
    }

    /// OS process id of the spawned program (the shim, not a descendant).
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Whether the spawned program itself is still running.
    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait()
    }

    /// End the whole tree and report whether it is known to be gone. Bounded
    /// by [`CONFIRM_BOUND`]; safe to call on an already-finished tree.
    pub fn kill(&mut self) -> TreeEnd {
        let issued = sys::kill_tree(&mut self.child, &self.tracking);
        // The leader is also ended directly: the tree kill can be a no-op
        // when tracking failed, and a plain kill is idempotent.
        let _ = self.child.kill();
        let deadline = Instant::now() + CONFIRM_BOUND;
        loop {
            let leader_gone = !matches!(self.child.try_wait(), Ok(None));
            if leader_gone && sys::tree_is_gone(&self.tracking) {
                break;
            }
            if Instant::now() >= deadline {
                return TreeEnd::Unconfirmed;
            }
            std::thread::sleep(CONFIRM_POLL);
        }
        if issued && sys::tracks_descendants(&self.tracking) {
            TreeEnd::Gone
        } else {
            TreeEnd::Unconfirmed
        }
    }
}

impl Drop for ProcessTree {
    /// Dropping a tree that is still running ends it (the Windows job closes;
    /// on Unix the group is signalled while its leader is not yet reaped, so
    /// a recycled group id is never signalled). The app exiting therefore
    /// never leaves a player sounding.
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = sys::kill_tree(&mut self.child, &self.tracking);
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
