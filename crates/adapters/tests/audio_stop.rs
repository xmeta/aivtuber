//! Issue #81 S2: `AudioPlayer::stop` on the process backend, with a real child
//! process and no audio device (the "player" is a script that sleeps).

use aivtuber_adapters::{
    AudioPlayRequest, AudioPlayer, AudioStopOutcome, MAX_QUEUED_PLAYS, ProcessAudioConfig,
    ProcessAudioPlayer, QUEUED_PLAY_MAX_WAIT,
};
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn player(name: &str, body_unix: &str, body_windows: &str) -> ProcessAudioPlayer {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("audio-stop-{name}"));
    fs::create_dir_all(&root).expect("root");
    fs::write(root.join("clip.opus"), b"not audio").expect("clip");
    // Unix runs the script through `sh` instead of exec'ing it: exec'ing a file
    // another test thread just wrote races a fork that inherited its write fd
    // and fails with ETXTBSY (#548).
    let (program, args) = if cfg!(windows) {
        let path = root.join("player.cmd");
        fs::write(&path, body_windows).expect("script");
        (
            path.to_string_lossy().into_owned(),
            vec!["{audio}".to_owned()],
        )
    } else {
        let path = root.join("player.sh");
        fs::write(&path, body_unix).expect("script");
        (
            "/bin/sh".to_owned(),
            vec![path.to_string_lossy().into_owned(), "{audio}".to_owned()],
        )
    };
    ProcessAudioPlayer::new(ProcessAudioConfig {
        root,
        program,
        args,
    })
    .expect("player")
}

fn request() -> AudioPlayRequest {
    AudioPlayRequest {
        id: None,
        audio_ref: "audio://clip.opus".to_owned(),
        speed_factor: 1.0,
        continuation: false,
    }
}

fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

/// An external player cannot be faded from outside: stop kills it, says so,
/// and returns at once (the child is reaped off-thread).
#[test]
fn stop_ends_a_running_player_process_and_reports_a_hard_stop() {
    let player = player(
        "running",
        "#!/bin/sh\nsleep 30\n",
        "@ping -n 30 127.0.0.1 >nul\r\n",
    );
    player.play(&request()).expect("play");
    assert_eq!(player.tracked_processes(), 1);

    let started = Instant::now();
    let outcome = AudioPlayer::stop(&player, 120).expect("stop");
    let took = started.elapsed();
    eprintln!("process_audio_stop: call_micros={}", took.as_micros());
    assert_eq!(outcome, AudioStopOutcome::HardStopped);
    assert!(took < Duration::from_millis(150), "{took:?}");
    assert_eq!(player.tracked_processes(), 0);
    assert_eq!(
        AudioPlayer::stop(&player, 120).expect("again"),
        AudioStopOutcome::NothingPlaying
    );
}

/// A launcher-shim player (#570): `audio-player-double shim` starts the real
/// player (`leaf`) as a child and waits for it, like a Chocolatey `ffplay.exe`.
/// The leaf appends to `<clip>.beat`, so liveness is observable on any OS.
fn shim_player(name: &str) -> (ProcessAudioPlayer, PathBuf) {
    shim_player_with_clip_ms(name, None)
}

/// As [`shim_player`], but every clip lasts `clip_ms` and then ends by itself.
fn shim_player_with_clip_ms(name: &str, clip_ms: Option<u64>) -> (ProcessAudioPlayer, PathBuf) {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("audio-tree-{name}"));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("root");
    for clip in ["a.opus", "b.opus"] {
        fs::write(root.join(clip), b"not audio").expect("clip");
    }
    let player = ProcessAudioPlayer::new(ProcessAudioConfig {
        root: root.clone(),
        program: env!("CARGO_BIN_EXE_audio-player-double").to_owned(),
        args: ["shim".to_owned(), "{audio}.beat".to_owned()]
            .into_iter()
            .chain(clip_ms.map(|ms| ms.to_string()))
            .collect(),
    })
    .expect("player");
    (player, root)
}

fn play(player: &ProcessAudioPlayer, clip: &str) {
    player
        .play(&AudioPlayRequest {
            id: None,
            audio_ref: format!("audio://{clip}"),
            speed_factor: 1.0,
            continuation: false,
        })
        .expect("play");
}

fn beats(root: &std::path::Path, clip: &str) -> u64 {
    fs::metadata(root.join(format!("{clip}.beat"))).map_or(0, |meta| meta.len())
}

/// The leaf (the real player behind the shim) is producing beats.
fn sounding(root: &std::path::Path, clip: &str) -> bool {
    let before = beats(root, clip);
    wait_until(Duration::from_secs(10), || beats(root, clip) > before)
}

/// No beat arrives any more: the leaf is dead. Checked right after `stop`
/// returned, so a leaf that was only killed asynchronously would fail it.
fn silent(root: &std::path::Path, clip: &str) -> bool {
    let at_stop = beats(root, clip);
    std::thread::sleep(Duration::from_millis(250));
    beats(root, clip) == at_stop
}

/// Stop, mute and barge-in all reach the player through `stop`; the fade
/// only differs. Each must end the shim's child too, and say so.
#[test]
fn stop_and_barge_in_end_the_whole_player_tree_behind_a_shim() {
    for (fade_ms, label) in [(0_u32, "stop"), (120, "barge_in")] {
        let (player, root) = shim_player(label);
        play(&player, "a.opus");
        assert!(sounding(&root, "a.opus"), "{label}: the leaf plays");
        let outcome = AudioPlayer::stop(&player, fade_ms).expect("stop");
        assert_eq!(outcome, AudioStopOutcome::HardStopped, "{label}");
        assert!(silent(&root, "a.opus"), "{label}: the shim's child is dead");
        assert_eq!(player.tracked_processes(), 0, "{label}");
    }
}

/// The overlap regression: after a stop the next phrase must not sound on
/// top of the previous one, so at most one player tree is alive.
#[test]
fn a_stop_then_the_next_phrase_leaves_one_live_player_tree() {
    let (player, root) = shim_player("overlap");
    play(&player, "a.opus");
    assert!(sounding(&root, "a.opus"));
    assert_eq!(
        AudioPlayer::stop(&player, 0).expect("stop"),
        AudioStopOutcome::HardStopped
    );
    play(&player, "b.opus");
    assert!(sounding(&root, "b.opus"), "the next phrase plays");
    assert!(silent(&root, "a.opus"), "the first tree stays dead");
    assert_eq!(player.tracked_processes(), 1);
    assert_eq!(
        AudioPlayer::stop(&player, 0).expect("stop"),
        AudioStopOutcome::HardStopped
    );
    assert!(silent(&root, "b.opus"));
}

fn continuation(player: &ProcessAudioPlayer, clip: &str, id: u64) {
    player
        .play(&AudioPlayRequest {
            id: Some(id),
            audio_ref: format!("audio://{clip}"),
            speed_factor: 1.0,
            continuation: true,
        })
        .expect("play");
}

/// The #575 regression, as seen live: phrase 1 is handed over while phrase 0's
/// tree is still alive (the scheduler's logical start precedes the real end by
/// the player's start-up and device tail). It must wait, never sound on top.
#[test]
fn a_phrase_handed_over_during_the_previous_tree_waits_for_it() {
    let (player, root) = shim_player_with_clip_ms("serialize", Some(500));
    play(&player, "a.opus");
    assert!(sounding(&root, "a.opus"));
    continuation(&player, "b.opus", 2);
    assert_eq!(player.queued_plays(), 1, "the second phrase waits");
    let mut max_trees = 0;
    let finished = wait_until(Duration::from_secs(10), || {
        max_trees = max_trees.max(player.tracked_processes());
        beats(&root, "b.opus") > 0 && player.tracked_processes() == 0
    });
    assert!(finished, "the queued phrase plays and ends");
    assert_eq!(max_trees, 1, "never two trees at once");
    // The first clip is over before the second one beats at all.
    let a_final = beats(&root, "a.opus");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(beats(&root, "a.opus"), a_final);
    assert_eq!(player.queued_plays(), 0);
    let stats = player.queue_stats();
    assert_eq!(
        (stats.queued, stats.dropped_stale, stats.dropped_overflow),
        (1, 0, 0)
    );
}

/// Stop, mute and barge-in reach the player through `stop`: it ends the tree
/// in flight and discards what waits, so nothing starts afterwards.
#[test]
fn stop_discards_phrases_waiting_behind_the_tree() {
    let (player, root) = shim_player("stop-queue");
    play(&player, "a.opus");
    assert!(sounding(&root, "a.opus"));
    continuation(&player, "b.opus", 2);
    assert_eq!(player.queued_plays(), 1);
    assert_eq!(
        AudioPlayer::stop(&player, 0).expect("stop"),
        AudioStopOutcome::HardStopped
    );
    assert_eq!(player.queued_plays(), 0);
    assert!(silent(&root, "a.opus"));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        beats(&root, "b.opus"),
        0,
        "the discarded phrase never plays"
    );
    assert_eq!(player.tracked_processes(), 0);
}

/// A recalled (cancelled) phrase is removed from the queue.
#[test]
fn a_cancelled_queued_phrase_is_removed() {
    let (player, root) = shim_player("cancel-queue");
    play(&player, "a.opus");
    assert!(sounding(&root, "a.opus"));
    continuation(&player, "b.opus", 7);
    assert!(player.cancel_queued(7));
    assert!(!player.cancel_queued(7));
    assert_eq!(player.queued_plays(), 0);
    AudioPlayer::stop(&player, 0).expect("stop");
}

/// Bounded: a stalled player cannot pile up phrases.
#[test]
fn the_wait_queue_is_bounded_and_counts_overflow() {
    let (player, _root) = shim_player("overflow");
    play(&player, "a.opus");
    for id in 0..(MAX_QUEUED_PLAYS as u64 + 2) {
        continuation(&player, "b.opus", id);
    }
    assert_eq!(player.queued_plays(), MAX_QUEUED_PLAYS);
    assert_eq!(player.queue_stats().dropped_overflow, 2);
    AudioPlayer::stop(&player, 0).expect("stop");
}

/// No backlog burst: a phrase that waited past the bound is dropped and
/// counted, never played late.
#[test]
fn a_stale_queued_phrase_is_dropped_not_played_late() {
    let clip_ms = QUEUED_PLAY_MAX_WAIT.as_millis() as u64 + 800;
    let (player, root) = shim_player_with_clip_ms("stale", Some(clip_ms));
    play(&player, "a.opus");
    assert!(sounding(&root, "a.opus"));
    continuation(&player, "b.opus", 2);
    assert!(wait_until(Duration::from_secs(15), || {
        player.queue_stats().dropped_stale == 1 && player.tracked_processes() == 0
    }));
    assert_eq!(player.queue_stats().dropped_stale, 1);
    assert_eq!(beats(&root, "b.opus"), 0, "the stale phrase stayed silent");
    assert_eq!(player.queued_plays(), 0);
}

/// Manual check against the real `ffplay` on PATH (a Chocolatey or Scoop
/// shim on some Windows hosts, #570). Opt-in: needs ffplay, plays 10 s of
/// silence (no audible sound), and counts `ffplay.exe` processes with
/// `tasklist`. `cargo test -p aivtuber-adapters --test audio_stop -- --ignored real_ffplay`
#[cfg(windows)]
#[test]
#[ignore = "needs ffplay on PATH"]
fn real_ffplay_is_gone_after_stop_even_behind_a_shim() {
    fn ffplay_processes() -> usize {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", "IMAGENAME eq ffplay.exe", "/NH"])
            .output()
            .expect("tasklist");
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|line| line.to_ascii_lowercase().contains("ffplay.exe"))
            .count()
    }
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("audio-stop-real-ffplay");
    fs::create_dir_all(&root).expect("root");
    let data_bytes = 48_000_u32 * 2 * 10;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&48_000_u32.to_le_bytes());
    wav.extend_from_slice(&96_000_u32.to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    wav.extend(std::iter::repeat_n(0_u8, data_bytes as usize));
    fs::write(root.join("silence.wav"), wav).expect("wav");
    let player = ProcessAudioPlayer::new(ProcessAudioConfig {
        root,
        ..ProcessAudioConfig::default()
    })
    .expect("player");
    let baseline = ffplay_processes();
    play(&player, "silence.wav");
    assert!(
        wait_until(Duration::from_secs(10), || ffplay_processes() > baseline),
        "ffplay started"
    );
    std::thread::sleep(Duration::from_millis(1500));
    eprintln!(
        "real_ffplay: processes while playing = {} (baseline {baseline})",
        ffplay_processes()
    );
    let outcome = AudioPlayer::stop(&player, 0).expect("stop");
    assert_eq!(outcome, AudioStopOutcome::HardStopped);
    assert!(
        wait_until(Duration::from_secs(2), || ffplay_processes() == baseline),
        "no ffplay process of ours remains (outcome {outcome:?})"
    );
}

/// A player that already finished is not stopped and not reported as stopped,
/// and finished processes do not pile up in the tracking list.
#[test]
fn a_finished_player_is_forgotten_and_stop_says_nothing_was_playing() {
    let player = player("finished", "#!/bin/sh\nexit 0\n", "@exit /b 0\r\n");
    for _ in 0..3 {
        player.play(&request()).expect("play");
    }
    assert!(
        wait_until(Duration::from_secs(10), || player.tracked_processes() == 0),
        "finished processes are reaped"
    );
    assert_eq!(
        player.stop(0).expect("stop"),
        AudioStopOutcome::NothingPlaying
    );
}

/// A backend with no stop says so instead of pretending.
#[test]
fn the_default_stop_is_unsupported() {
    struct NoStop;
    impl AudioPlayer for NoStop {
        fn play(&self, _request: &AudioPlayRequest) -> Result<(), aivtuber_domain::EngineError> {
            Ok(())
        }
    }
    assert_eq!(
        NoStop.stop(100).expect("stop"),
        AudioStopOutcome::Unsupported
    );
}

/// Native backend fade (Windows, `native-audio-spike`): needs a real output
/// device, so it is opt-in (`--ignored`). Plays 2 s of silent PCM.
#[cfg(feature = "native-audio-spike")]
#[test]
#[ignore = "needs a default audio output device"]
fn the_native_backend_fades_and_returns_at_once() {
    use aivtuber_adapters::RodioAudioPlayer;
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("audio-stop-native");
    fs::create_dir_all(&root).expect("root");
    let data_bytes = 48_000_u32 * 2 * 2;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&48_000_u32.to_le_bytes());
    wav.extend_from_slice(&96_000_u32.to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    wav.extend(std::iter::repeat_n(0_u8, data_bytes as usize));
    fs::write(root.join("silence.wav"), wav).expect("wav");
    let player = RodioAudioPlayer::new(&root).expect("device");
    let play = || {
        player
            .play(&AudioPlayRequest {
                id: None,
                audio_ref: "audio://silence.wav".to_owned(),
                speed_factor: 1.0,
                continuation: false,
            })
            .expect("play")
    };
    play();
    let started = Instant::now();
    let outcome = AudioPlayer::stop(&player, 120).expect("stop");
    eprintln!(
        "native_audio_stop: call_micros={}",
        started.elapsed().as_micros()
    );
    assert_eq!(outcome, AudioStopOutcome::Faded { fade_ms: 120 });
    assert_eq!(
        AudioPlayer::stop(&player, 120).expect("again"),
        AudioStopOutcome::NothingPlaying
    );
    // Over-long fades are bounded, zero is a hard stop.
    play();
    assert_eq!(
        AudioPlayer::stop(&player, 9_999).expect("clamped"),
        AudioStopOutcome::Faded { fade_ms: 150 }
    );
    play();
    assert_eq!(
        AudioPlayer::stop(&player, 0).expect("hard"),
        AudioStopOutcome::HardStopped
    );
}
