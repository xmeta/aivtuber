//! The speech.cpp worker gets none of the app's `AIVTUBER_*` configuration
//! or credentials (the OpenRouter, Aivis and YouTube keys included). A file
//! of its own: it sets process environment variables, which must not race the
//! other tests' child spawns.

use aivtuber_adapters::speech_tts::speech_cpp::{SpeechCppConfig, SpeechCppSynthesizer};
use aivtuber_adapters::speech_tts::{GenerationSettings, SynthError, Synthesizer, VoiceConfig};
use std::time::{Duration, Instant};

const DOUBLE: &str = env!("CARGO_BIN_EXE_speech-cpp-worker-double");

#[test]
fn the_worker_does_not_inherit_aivtuber_variables() {
    // SAFETY: the only test in this binary, before any thread is started.
    unsafe {
        std::env::set_var("AIVTUBER_CONTROL_SECRET", "do-not-leak");
        std::env::set_var("OPENROUTER_API_KEY", "do-not-leak");
    }
    let dir = std::env::temp_dir().join(format!("aivtuber-speech-cpp-env-{}", std::process::id()));
    let mut config = SpeechCppConfig::new(DOUBLE);
    config.anchor_dir = dir.join("anchor");
    config.device = Some("secrets".to_owned());
    config.startup_timeout = Duration::from_secs(5);
    let synth = SpeechCppSynthesizer::new(&config).unwrap();
    synth.warm_up().expect("warm up");
    let settings = GenerationSettings::for_text("やあ", VoiceConfig::default());
    let error = synth
        .synthesize("やあ", &settings, Instant::now() + Duration::from_secs(5))
        .unwrap_err();
    assert_eq!(
        error,
        SynthError::Engine("speech-cpp: the worker answered env_clean".to_owned())
    );
    let _ = std::fs::remove_dir_all(&dir);
}
