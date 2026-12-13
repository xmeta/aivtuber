//! Which voice the env file selects: the bundled Supertonic sidecar (the
//! default) or Irodori-TTS through a speech.cpp worker the app supervises
//! (`AIVTUBER_TTS_BACKEND=speech-cpp`, #601). Setup never installs speech.cpp:
//! it finds a `speech` program the person installed with speech.cpp's own
//! installer, asks it which devices it sees, and otherwise says how to install
//! it and keeps Supertonic.
//!
//! speech.cpp is recommended only with a GPU: on a CPU the measured real-time
//! factor of Irodori-TTS v5 was about 1.7 for a long reply (slower than the
//! speech itself), while the GPU took about 0.06.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The `--voice` choice on the command line and in the guide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VoiceChoice {
    #[default]
    Supertonic,
    SpeechCpp,
}

impl VoiceChoice {
    /// The `--voice` value.
    pub const fn flag(self) -> &'static str {
        match self {
            Self::Supertonic => "supertonic",
            Self::SpeechCpp => "speech-cpp",
        }
    }
}

/// A `speech` program that answered `speech devices`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeechCpp {
    pub program: PathBuf,
    /// The first GPU device it listed (such as `Vulkan0`); `None`: CPU only,
    /// and the worker chooses.
    pub device: Option<String>,
}

/// What this machine offers for the speech.cpp voice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// Installed and a GPU device is listed: the recommended case.
    Gpu(SpeechCpp),
    /// Installed, but only the CPU is listed: works, slower than real time.
    CpuOnly(SpeechCpp),
    /// No `speech` program, or it did not answer.
    Missing,
}

impl Probe {
    pub fn speech_cpp(&self) -> Option<&SpeechCpp> {
        match self {
            Self::Gpu(s) | Self::CpuOnly(s) => Some(s),
            Self::Missing => None,
        }
    }
}

/// The voice the env file is written with.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TtsVoice {
    #[default]
    Supertonic,
    SpeechCpp(SpeechCpp),
}

/// The model the app's speech-cpp backend uses by default.
pub const MODEL: &str = "irodori-tts-v5-mf";

/// How to install speech.cpp and fetch the model, for the person to run.
pub fn install_hint() -> String {
    let install = if cfg!(windows) {
        "irm https://raw.githubusercontent.com/nyosegawa/speech.cpp/main/install.ps1 | iex"
    } else {
        "curl -fsSL https://raw.githubusercontent.com/nyosegawa/speech.cpp/main/install.sh | sh"
    };
    format!(
        "install speech.cpp with its own installer (it checks the archive's SHA-256 and adds `speech` to PATH): `{install}`, open a new terminal, run `speech pull {MODEL}` (about 1.65 GB), then run this command again with --voice speech-cpp (add --force to rewrite an existing env file)"
    )
}

/// Where speech.cpp's installer puts the program: `PATH` first, then the
/// installer's own folder (`%LOCALAPPDATA%\Programs\speech.cpp\current` on
/// Windows, `~/.local/bin` elsewhere), for a terminal opened before it ran.
pub fn find_program(
    path_var: Option<std::ffi::OsString>,
    install_dir: Option<PathBuf>,
    is_file: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if let Some(found) = crate::prereq::find_on_path("speech", path_var) {
        // `PATHEXT` spells the suffix `.EXE`; the env file gets the real name.
        let plain = found.with_file_name(crate::local::exe("speech"));
        return Some(if is_file(&plain) { plain } else { found });
    }
    let candidate = install_dir?.join(crate::local::exe("speech"));
    is_file(&candidate).then_some(candidate)
}

/// The folder speech.cpp's installer writes to on this platform.
pub fn default_install_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(|d| {
            Path::new(&d)
                .join("Programs")
                .join("speech.cpp")
                .join("current")
        })
    } else {
        std::env::var_os("HOME").map(|h| Path::new(&h).join(".local").join("bin"))
    }
}

/// The first GPU device of `speech devices` output, whose lines are
/// `NAME  KIND  DESCRIPTION` (for example `Vulkan0  gpu  NVIDIA ...`).
pub fn gpu_device(devices: &str) -> Option<String> {
    devices.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        let name = words.next()?;
        let kind = words.next()?;
        let plain = name.chars().all(|c| c.is_ascii_alphanumeric());
        (kind.eq_ignore_ascii_case("gpu") && plain).then(|| name.to_owned())
    })
}

/// Runs `speech devices` (it loads no model and fetches nothing) and sorts the
/// machine into a [`Probe`]. A program that fails or takes longer than
/// `timeout` counts as missing.
pub fn probe_program(program: &Path, timeout: Duration) -> Probe {
    let Some(output) = run_with_timeout(program, &["devices"], timeout) else {
        return Probe::Missing;
    };
    let speech = SpeechCpp {
        program: program.to_path_buf(),
        device: gpu_device(&output),
    };
    if speech.device.is_some() {
        Probe::Gpu(speech)
    } else {
        Probe::CpuOnly(speech)
    }
}

/// [`find_program`] then [`probe_program`] on this machine.
pub fn probe() -> Probe {
    match find_program(None, default_install_dir(), &|p| p.is_file()) {
        Some(program) => probe_program(&program, Duration::from_secs(20)),
        None => Probe::Missing,
    }
}

/// Stdout of a successful run, at most 64 KiB; `None` on failure or timeout
/// (the child is killed).
fn run_with_timeout(program: &Path, args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = (&mut stdout).take(64 * 1024).read_to_end(&mut text);
        text
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let text = reader.join().ok()?;
    status
        .success()
        .then(|| String::from_utf8_lossy(&text).into_owned())
}

/// Decides the voice for `--voice`. Supertonic needs nothing. speech.cpp is
/// written when the program answered, also on a CPU (it was asked for by
/// name, so the warning says it is slower than real time); when it is
/// missing, Supertonic is kept and the warning says how to install it.
pub fn resolve(choice: VoiceChoice, probe: &Probe) -> (TtsVoice, Option<String>) {
    match (choice, probe) {
        (VoiceChoice::Supertonic, _) => (TtsVoice::Supertonic, None),
        (VoiceChoice::SpeechCpp, Probe::Gpu(s)) => (TtsVoice::SpeechCpp(s.clone()), None),
        (VoiceChoice::SpeechCpp, Probe::CpuOnly(s)) => (
            TtsVoice::SpeechCpp(s.clone()),
            Some(format!(
                "speech.cpp at {} lists no GPU device: Irodori-TTS on the CPU speaks a long reply more slowly than real time; consider --voice supertonic",
                s.program.display()
            )),
        ),
        (VoiceChoice::SpeechCpp, Probe::Missing) => (
            TtsVoice::Supertonic,
            Some(format!(
                "--voice speech-cpp: no `speech` program was found, so the env file keeps the Supertonic voice; {}",
                install_hint()
            )),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEVICES: &str = "Vulkan0    gpu   NVIDIA GeForce RTX 2070 SUPER, 8.6 GB, 7.8 GB free\nCPU        cpu   AMD Ryzen 7 3700X 8-Core Processor             , 34.3 GB, 3.4 GB free\n";

    #[test]
    fn the_first_gpu_device_is_chosen_and_a_cpu_only_list_has_none() {
        assert_eq!(gpu_device(DEVICES).as_deref(), Some("Vulkan0"));
        assert_eq!(gpu_device("CPU  cpu  Some CPU, 16 GB\n"), None);
        assert_eq!(gpu_device(""), None);
        assert_eq!(
            gpu_device("CPU cpu x\nMetal0 gpu Apple M5\n").as_deref(),
            Some("Metal0")
        );
        // A name that is not a plain device name is never written to the env file.
        assert_eq!(gpu_device("Vulkan0=x gpu y\n"), None);
    }

    #[test]
    fn the_installer_folder_is_used_when_path_has_no_speech() {
        let empty = std::env::join_paths(Vec::<PathBuf>::new()).unwrap();
        let dir = PathBuf::from("inst");
        let expected = dir.join(crate::local::exe("speech"));
        let found = find_program(Some(empty.clone()), Some(dir.clone()), &|p| p == expected);
        assert_eq!(found, Some(expected));
        assert_eq!(
            find_program(Some(empty.clone()), Some(dir), &|_| false),
            None
        );
        assert_eq!(find_program(Some(empty), None, &|_| true), None);
    }

    #[test]
    fn a_program_that_does_not_run_is_missing() {
        let probe = probe_program(Path::new("no-such-speech-program"), Duration::from_secs(2));
        assert_eq!(probe, Probe::Missing);
    }

    #[test]
    fn missing_speech_keeps_supertonic_and_says_how_to_install() {
        let (voice, warning) = resolve(VoiceChoice::SpeechCpp, &Probe::Missing);
        assert_eq!(voice, TtsVoice::Supertonic);
        let warning = warning.unwrap();
        assert!(warning.contains("install.") && warning.contains("speech pull irodori-tts-v5-mf"));
    }

    #[test]
    fn a_gpu_writes_speech_cpp_quietly_and_a_cpu_only_one_warns() {
        let s = SpeechCpp {
            program: PathBuf::from("speech"),
            device: Some("Vulkan0".into()),
        };
        assert_eq!(
            resolve(VoiceChoice::SpeechCpp, &Probe::Gpu(s.clone())),
            (TtsVoice::SpeechCpp(s.clone()), None)
        );
        let cpu = SpeechCpp { device: None, ..s };
        let (voice, warning) = resolve(VoiceChoice::SpeechCpp, &Probe::CpuOnly(cpu.clone()));
        assert_eq!(voice, TtsVoice::SpeechCpp(cpu));
        assert!(warning.unwrap().contains("slowly than real time"));
        assert_eq!(
            resolve(VoiceChoice::Supertonic, &Probe::Missing),
            (TtsVoice::Supertonic, None)
        );
    }
}
