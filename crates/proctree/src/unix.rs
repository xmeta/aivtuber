use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};

/// The process group is the child's own pid; nothing else to hold.
#[derive(Debug)]
pub(crate) struct Tracking;

pub(crate) fn spawn(command: &mut Command) -> io::Result<(Child, Tracking)> {
    // A new group whose id is the child's pid: every descendant that does not
    // call setsid/setpgid itself is a member.
    command.process_group(0);
    let child = command.spawn()?;
    Ok((child, Tracking))
}

/// SIGKILL the whole group. Only called while the leader is unreaped, so the
/// group id cannot have been recycled.
pub(crate) fn kill_tree(child: &mut Child, _tracking: &Tracking) -> bool {
    let Ok(pid) = i32::try_from(child.id()) else {
        return false;
    };
    // SAFETY: `kill` with a negative pid signals the process group `pid`; it
    // reads no memory. `pid` is a live (unreaped) child we made a group
    // leader, so this cannot reach an unrelated group.
    let result = unsafe { libc::kill(-pid, libc::SIGKILL) };
    result == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// SIGKILL cannot be caught or ignored, so once it was delivered to the group
/// and the leader is reaped, the members are dying (a zombie member awaiting
/// its reaper is not audible, and probing the group would count it).
pub(crate) fn tree_is_gone(_tracking: &Tracking) -> bool {
    true
}

pub(crate) fn tracks_descendants(_tracking: &Tracking) -> bool {
    true
}
