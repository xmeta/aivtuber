//! Test double for a launcher-shim audio player (#570). Not for production.
//!
//! `audio-player-double shim <beat-file> [ignored...]` behaves like a
//! Chocolatey or Scoop `ffplay` shim: it starts the "real player"
//! (`leaf`, a copy of itself) as a child and waits for it. Killing only the
//! shim therefore leaves the leaf running, which is the bug.
//!
//! `audio-player-double leaf <beat-file>` appends one byte to the beat file
//! every 20 ms, so a test can tell whether it is alive without OS-specific
//! process queries. It ends by itself after 60 s so a failed test cannot leave
//! a process behind for long.

use std::fs::OpenOptions;
use std::io::Write;
use std::process::Command;
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (Some(mode), Some(beat)) = (args.get(1), args.get(2)) else {
        eprintln!("usage: audio-player-double shim|leaf <beat-file>");
        std::process::exit(2);
    };
    match mode.as_str() {
        "shim" => {
            let exe = std::env::current_exe().expect("current exe");
            let mut leaf = Command::new(exe)
                .args(["leaf", beat])
                .spawn()
                .expect("spawn leaf");
            let _ = leaf.wait();
        }
        "leaf" => {
            let deadline = Instant::now() + Duration::from_secs(60);
            while Instant::now() < deadline {
                if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(beat) {
                    let _ = file.write_all(b".");
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        _ => std::process::exit(2),
    }
}
