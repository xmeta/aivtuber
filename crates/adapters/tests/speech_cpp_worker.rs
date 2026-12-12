//! The speech.cpp backend against `speech-cpp-worker-double` (no model, no
//! speech.cpp install): start-up, the anchor voice, the fixed request members,
//! deadlines and cancel, protocol violations and restarts.

use aivtuber_adapters::speech_tts::speech_cpp::{
    ANCHOR_TEXT, SpeechCppConfig, SpeechCppSynthesizer,
};
use aivtuber_adapters::speech_tts::{GenerationSettings, SynthError, Synthesizer, VoiceConfig};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const DOUBLE: &str = env!("CARGO_BIN_EXE_speech-cpp-worker-double");

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "aivtuber-speech-cpp-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("scratch");
    dir
}

fn synth(mode: &str, dir: &Path) -> SpeechCppSynthesizer {
    let mut config = SpeechCppConfig::new(DOUBLE);
    config.anchor_dir = dir.join("anchor");
    config.seed = 4242;
    config.startup_timeout = Duration::from_secs(5);
    if mode != "normal" {
        config.device = Some(mode.to_owned());
    }
    SpeechCppSynthesizer::new(&config).expect("synthesizer")
}

fn say(synth: &SpeechCppSynthesizer, text: &str, within: Duration) -> Result<usize, SynthError> {
    let settings = GenerationSettings::for_text(text, VoiceConfig::default());
    synth
        .synthesize(text, &settings, Instant::now() + within)
        .map(|pcm| {
            assert_eq!(pcm.sample_rate, 48_000);
            pcm.samples.len()
        })
}

/// A reply once a background warm-up that may still hold the worker is done.
fn say_when_ready(synth: &SpeechCppSynthesizer, text: &str) -> Result<usize, SynthError> {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let result = say(synth, text, Duration::from_secs(3));
        let loading = matches!(&result, Err(SynthError::Engine(m)) if m.contains("still loading"));
        if !loading || Instant::now() >= until {
            return result;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn requests(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(dir.join("anchor").join("requests.jsonl"))
        .expect("request log")
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("JSON line"))
        .collect()
}

#[test]
fn speaks_through_a_self_made_anchor_with_a_fixed_member_set() {
    let dir = scratch("normal");
    let synth = synth("normal", &dir);
    assert_eq!(synth.warm_up().expect("warm up"), 48_000);
    assert!(synth.anchor_path().is_file(), "the anchor clip is kept");
    // 10 ms of audio per character in the double.
    assert_eq!(
        say(&synth, "こんにちは", Duration::from_secs(5)),
        Ok(5 * 480)
    );
    assert_eq!(say(&synth, "またね", Duration::from_secs(5)), Ok(3 * 480));

    let lines = requests(&dir);
    let kinds: Vec<&str> = lines.iter().map(|l| l["type"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        ["synthesize", "add_voice", "synthesize", "synthesize"]
    );
    // The anchor: the fixed sentence, voice none, the configured seed.
    assert_eq!(lines[0]["text"], ANCHOR_TEXT);
    assert_eq!(lines[0]["voice"], "none");
    assert_eq!(lines[0]["seed"], 4242);
    // The only voice ever added is the anchor this backend wrote.
    assert_eq!(lines[1]["name"], synth.anchor_id());
    assert_eq!(
        PathBuf::from(lines[1]["path"].as_str().unwrap()),
        synth.anchor_path()
    );
    for reply in &lines[2..] {
        let keys: Vec<&str> = reply
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let mut keys = keys;
        keys.sort_unstable();
        assert_eq!(keys, ["id", "seed", "text", "type", "voice"]);
        assert_eq!(reply["voice"], synth.anchor_id());
        assert_eq!(reply["seed"], 4242);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_cached_anchor_is_reused_by_a_new_worker() {
    let dir = scratch("cached");
    synth("normal", &dir).warm_up().expect("first");
    let before = std::fs::read(synth("normal", &dir).anchor_path()).unwrap();
    std::fs::remove_file(dir.join("anchor").join("requests.jsonl")).unwrap();
    let second = synth("normal", &dir);
    second.warm_up().expect("second");
    let kinds: Vec<String> = requests(&dir)
        .iter()
        .map(|l| l["type"].as_str().unwrap().to_owned())
        .collect();
    // No anchor synthesis this time: the clip on disk keeps the speaker.
    assert_eq!(kinds, ["add_voice"]);
    assert_eq!(std::fs::read(second.anchor_path()).unwrap(), before);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn start_up_failures_are_engine_errors_without_text() {
    let dir = scratch("startup");
    for mode in ["fatal", "never-ready", "old-protocol"] {
        let error = synth(mode, &dir).warm_up().expect_err(mode);
        let SynthError::Engine(message) = error else {
            panic!("{mode}: {error:?}");
        };
        assert!(message.starts_with("speech-cpp:"), "{mode}: {message}");
    }
    let mut missing = SpeechCppConfig::new(dir.join("no-such-speech"));
    missing.anchor_dir = dir.join("anchor");
    let missing = SpeechCppSynthesizer::new(&missing).unwrap();
    assert!(matches!(missing.warm_up(), Err(SynthError::Engine(m)) if m.contains("cannot start")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_deadline_cancels_the_request_and_the_worker_stays_usable() {
    let dir = scratch("slow");
    let synth = synth("slow", &dir);
    synth.warm_up().expect("warm up");
    let started = Instant::now();
    assert_eq!(
        say(&synth, "ゆっくり", Duration::from_millis(200)),
        Err(SynthError::DeadlineExceeded)
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    let kinds: Vec<String> = requests(&dir)
        .iter()
        .map(|l| l["type"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(kinds.last().map(String::as_str), Some("cancel"));
    // The same worker answers the next request (it takes the double 5 s).
    assert!(say(&synth, "つぎ", Duration::from_secs(8)).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_slow_cancel_is_drained_by_the_next_request() {
    let dir = scratch("deaf");
    let synth = synth("deaf", &dir);
    synth.warm_up().expect("warm up");
    let started = Instant::now();
    assert_eq!(
        say(&synth, "ゆっくり", Duration::from_millis(100)),
        Err(SynthError::DeadlineExceeded)
    );
    // Bounded by the cancel grace, not by the double's 5 s.
    assert!(started.elapsed() < Duration::from_secs(6));
    // The worker is kept: the next request waits for the cancelled one to
    // end (the double ends it after 5 s) and is then answered.
    assert!(say(&synth, "つぎ", Duration::from_secs(10)).is_ok());
    let kinds: Vec<String> = requests(&dir)
        .iter()
        .map(|l| l["type"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        kinds.iter().filter(|k| *k == "add_voice").count(),
        1,
        "{kinds:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_worker_that_never_ends_a_cancelled_request_is_replaced() {
    let dir = scratch("hang");
    let synth = synth("hang", &dir);
    synth.warm_up().expect("warm up");
    assert_eq!(
        say(&synth, "ゆっくり", Duration::from_millis(100)),
        Err(SynthError::DeadlineExceeded)
    );
    // The next request finds the old one still running past its own
    // deadline: the worker is marked broken.
    assert_eq!(
        say(&synth, "まだ", Duration::from_millis(300)),
        Err(SynthError::DeadlineExceeded)
    );
    std::fs::remove_file(dir.join("anchor").join("requests.jsonl")).unwrap();
    // The reply after that does not wait for a new worker: it starts one in
    // the background and fails at once.
    let started = Instant::now();
    assert!(matches!(
        say(&synth, "あ", Duration::from_secs(5)),
        Err(SynthError::Engine(m)) if m.contains("still loading")
    ));
    assert!(started.elapsed() < Duration::from_secs(1));
    // Once it is ready, the new worker adds the cached anchor (no new anchor
    // synthesis).
    synth.warm_up().expect("new worker");
    let first = &requests(&dir)[0];
    assert_eq!(first["type"], "add_voice");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn protocol_violations_and_exits_fail_one_reply_then_restart() {
    for mode in ["garbage", "crash"] {
        let dir = scratch(mode);
        let synth = synth(mode, &dir);
        synth.warm_up().expect("warm up");
        let error = say(&synth, "こんにちは", Duration::from_secs(3)).expect_err(mode);
        assert!(
            matches!(&error, SynthError::Engine(m) if m.starts_with("speech-cpp:") && !m.contains("こんにちは")),
            "{mode}: {error:?}"
        );
        // The next reply fails fast while a fresh worker starts in the
        // background; once it is ready, `crash` answers (it fails only from
        // its second synthesis, and the cached anchor needs none).
        assert!(matches!(
            say(&synth, "やあ", Duration::from_secs(3)),
            Err(SynthError::Engine(m)) if m.contains("still loading")
        ));
        synth.warm_up().expect("restarted");
        if mode == "crash" {
            let next = say_when_ready(&synth, "やあ");
            assert!(next.is_ok(), "{next:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn a_worker_error_names_its_code_never_its_message() {
    let dir = scratch("error");
    let synth = synth("error", &dir);
    synth.warm_up().expect("warm up");
    let error = say(&synth, "ながいテキスト", Duration::from_secs(3)).unwrap_err();
    assert_eq!(
        error,
        SynthError::Engine("speech-cpp: the worker answered out_of_range".to_owned())
    );
    // An error does not break the worker.
    let again = say(&synth, "もう一度", Duration::from_secs(3)).unwrap_err();
    assert!(matches!(again, SynthError::Engine(m) if m.contains("out_of_range")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_reply_never_waits_for_a_model_load() {
    let dir = scratch("busy");
    let synth = synth("normal", &dir);
    // No worker yet: the reply starts one in the background and fails at once.
    let started = Instant::now();
    assert!(matches!(
        say(&synth, "はやく", Duration::from_secs(5)),
        Err(SynthError::Engine(m)) if m.contains("still loading")
    ));
    assert!(started.elapsed() < Duration::from_secs(1));
    // A later warm-up waits for the background one and finds it ready.
    synth.warm_up().expect("ready");
    assert!(say_when_ready(&synth, "はやく").is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}
