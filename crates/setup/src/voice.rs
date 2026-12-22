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
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The `--voice` choice on the command line and in the guide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VoiceChoice {
    #[default]
    Supertonic,
    SpeechCpp,
    /// chibi-tts in the app process (#615), CPU only.
    Chibi,
}

impl VoiceChoice {
    /// The `--voice` value.
    pub const fn flag(self) -> &'static str {
        match self {
            Self::Supertonic => "supertonic",
            Self::SpeechCpp => "speech-cpp",
            Self::Chibi => "chibi",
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
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Probe {
    /// Installed and a GPU device is listed: the recommended case.
    Gpu(SpeechCpp),
    /// Installed, but only the CPU is listed: works, slower than real time.
    CpuOnly(SpeechCpp),
    /// A `speech` program is there but `speech devices` failed or timed out.
    Failed(PathBuf),
    /// No `speech` program.
    #[default]
    Missing,
}

impl Probe {
    pub fn speech_cpp(&self) -> Option<&SpeechCpp> {
        match self {
            Self::Gpu(s) | Self::CpuOnly(s) => Some(s),
            Self::Failed(_) | Self::Missing => None,
        }
    }
}

/// The voice the env file is written with.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TtsVoice {
    #[default]
    Supertonic,
    SpeechCpp(SpeechCpp),
    Chibi {
        /// The directory `local` puts the pinned files in.
        model_dir: PathBuf,
        /// Read with Mecari instead of chibi-yomi.
        mecari: bool,
    },
}

/// The model the app's speech-cpp backend uses by default.
pub const MODEL: &str = "irodori-tts-v5-mf";

/// How long `speech devices` may take.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// What `speech devices` may print that is read; the rest is ignored.
const MAX_OUTPUT: u64 = 64 * 1024;

/// Credentials and settings a third-party program has no use for, as for the
/// app's own speech.cpp worker: every `AIVTUBER_*` variable and these.
const STRIPPED_VARS: [&str; 3] = ["OPENROUTER_API_KEY", "AIVIS_API", "YOUTUBE_API_KEY"];

/// How to install speech.cpp and fetch the model, for the person to run.
pub fn install_hint() -> String {
    let install = if cfg!(windows) {
        "irm https://raw.githubusercontent.com/nyosegawa/speech.cpp/main/install.ps1 | iex"
    } else {
        "curl -fsSL https://raw.githubusercontent.com/nyosegawa/speech.cpp/main/install.sh | sh"
    };
    format!(
        "install speech.cpp with its own installer (it checks the archive's SHA-256 and adds `speech` to PATH): `{install}`, open a new terminal and run `speech pull {MODEL}` (about 1.65 GB). Then add the speech.cpp lines to your env file by hand (docs/local-profile-quickstart.adoc, speech.cpp section), or run this command again with --voice speech-cpp; for an existing env file that also needs --force, which writes new secrets and drops your own edits"
    )
}

/// The `speech` programs to try, in order: the one on `PATH`, then the one in
/// the installer's own folder (`%LOCALAPPDATA%\Programs\speech.cpp\current` on
/// Windows, `~/.local/bin` elsewhere), for a terminal opened before the
/// installer ran or a `PATH` entry that does not work.
pub fn find_programs(
    path_var: Option<std::ffi::OsString>,
    install_dir: Option<PathBuf>,
    is_file: &dyn Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let mut found = Vec::new();
    if let Some(on_path) = crate::prereq::find_on_path("speech", path_var) {
        // `PATHEXT` spells the suffix `.EXE`; the env file gets the real name.
        let plain = on_path.with_file_name(crate::local::exe("speech"));
        let selected = if is_file(&plain) { plain } else { on_path };
        // PATH can contain relative directories (including "."). Record an
        // absolute path so `start` works from a different working directory.
        // If the current directory is unavailable, skip this candidate.
        if let Ok(absolute) = std::path::absolute(selected) {
            found.push(absolute);
        }
    }
    if let Some(dir) = install_dir {
        let candidate = dir.join(crate::local::exe("speech"));
        // The installer directory can also be relative (e.g. in tests).
        if is_file(&candidate)
            && let Ok(absolute) = std::path::absolute(candidate)
            && !found.contains(&absolute)
        {
            found.push(absolute);
        }
    }
    found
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

/// The GPU device of `speech devices` output, whose lines are
/// `NAME  KIND  DESCRIPTION` (for example `Vulkan0  gpu  NVIDIA ...`): the
/// first `gpu` (discrete) row, else the first `igpu` (integrated) one.
pub fn gpu_device(devices: &str) -> Option<String> {
    let first_of = |wanted: &str| {
        devices.lines().find_map(|line| {
            let mut words = line.split_whitespace();
            let name = words.next()?;
            let kind = words.next()?;
            let plain = name.chars().all(|c| c.is_ascii_alphanumeric());
            (kind.eq_ignore_ascii_case(wanted) && plain).then(|| name.to_owned())
        })
    };
    first_of("gpu").or_else(|| first_of("igpu"))
}

/// Runs `speech devices` (it loads no model and fetches nothing) and sorts the
/// machine into a [`Probe`]. A program that fails or takes longer than
/// `timeout` is [`Probe::Failed`].
pub fn probe_program(program: &Path, timeout: Duration) -> Probe {
    let Some(output) = run_with_timeout(program, &["devices"], timeout) else {
        return Probe::Failed(program.to_path_buf());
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

/// [`find_programs`] then [`probe_program`] on each until one answers.
pub fn probe() -> Probe {
    probe_first(
        &find_programs(None, default_install_dir(), &|p| p.is_file()),
        PROBE_TIMEOUT,
    )
}

fn probe_first(programs: &[PathBuf], timeout: Duration) -> Probe {
    let mut first_failure = None;
    for program in programs {
        match probe_program(program, timeout) {
            Probe::Failed(path) => {
                first_failure.get_or_insert(path);
            }
            answered => return answered,
        }
    }
    first_failure.map_or(Probe::Missing, Probe::Failed)
}

/// Stdout of a successful run, at most [`MAX_OUTPUT`] bytes; `None` on
/// failure or after `timeout` in all (the child is killed; a grandchild that
/// keeps the pipe open is not waited for).
fn run_with_timeout(program: &Path, args: &[&str], timeout: Duration) -> Option<String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    scrub_env(&mut command, std::env::vars_os().map(|(key, _)| key));
    let mut child = command.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut text = Vec::new();
        let mut limited = stdout.take(MAX_OUTPUT);
        let _ = limited.read_to_end(&mut text);
        // Past the cap the rest is drained, so the child never blocks on a
        // full pipe; it is still bounded by the deadline.
        let _ = std::io::copy(&mut limited.into_inner(), &mut std::io::sink());
        let _ = sender.send(text);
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
    let text = receiver
        .recv_timeout(timeout.saturating_sub(started.elapsed()))
        .ok()?;
    status
        .success()
        .then(|| String::from_utf8_lossy(&text).into_owned())
}

/// Removes every `AIVTUBER_*` variable of `present` and [`STRIPPED_VARS`]
/// from what `command` inherits.
fn scrub_env(command: &mut Command, present: impl Iterator<Item = std::ffi::OsString>) {
    for key in present {
        if key.to_string_lossy().starts_with("AIVTUBER_") {
            command.env_remove(key);
        }
    }
    for key in STRIPPED_VARS {
        command.env_remove(key);
    }
}

/// Decides the voice for `--voice`. Supertonic needs nothing. speech.cpp is
/// written when the program answered, also on a CPU (it was asked for by
/// name, so the warning says it is slower than real time); otherwise
/// Supertonic is kept and the warning says why and what to do.
/// chibi needs files, not a probe: [`crate::local`] builds its voice itself.
pub fn resolve(choice: VoiceChoice, probe: &Probe) -> (TtsVoice, Option<String>) {
    let keep = |why: String| (TtsVoice::Supertonic, Some(why));
    match (choice, probe) {
        (VoiceChoice::Supertonic | VoiceChoice::Chibi, _) => (TtsVoice::Supertonic, None),
        (VoiceChoice::SpeechCpp, Probe::Gpu(s) | Probe::CpuOnly(s))
            if s.program.to_string_lossy().contains(['\n', '\r']) =>
        {
            keep(format!(
                "--voice speech-cpp: the path of speech.cpp ({:?}) contains a line break and cannot be written to the env file, so it keeps the Supertonic voice; reinstall speech.cpp in a plain folder",
                s.program
            ))
        }
        (VoiceChoice::SpeechCpp, Probe::Gpu(s)) => (TtsVoice::SpeechCpp(s.clone()), None),
        (VoiceChoice::SpeechCpp, Probe::CpuOnly(s)) => (
            TtsVoice::SpeechCpp(s.clone()),
            Some(format!(
                "speech.cpp at {} lists no GPU device: Irodori-TTS on the CPU speaks a long reply more slowly than real time; consider --voice supertonic",
                s.program.display()
            )),
        ),
        (VoiceChoice::SpeechCpp, Probe::Failed(program)) => keep(format!(
            "--voice speech-cpp: {} did not answer `speech devices` within {} s, so the env file keeps the Supertonic voice; run `speech devices` yourself to see why, or reinstall: {}",
            program.display(),
            PROBE_TIMEOUT.as_secs(),
            install_hint()
        )),
        (VoiceChoice::SpeechCpp, Probe::Missing) => keep(format!(
            "--voice speech-cpp: no `speech` program was found, so the env file keeps the Supertonic voice; {}",
            install_hint()
        )),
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
    fn a_discrete_gpu_is_preferred_over_an_integrated_one() {
        let devices = "Vulkan0 igpu Intel UHD\nVulkan1 gpu NVIDIA RTX\nCPU cpu x\n";
        assert_eq!(gpu_device(devices).as_deref(), Some("Vulkan1"));
        assert_eq!(
            gpu_device("Vulkan0 igpu Intel UHD\nCPU cpu x\n").as_deref(),
            Some("Vulkan0")
        );
    }

    #[test]
    fn path_comes_first_and_the_installer_folder_is_the_fallback() {
        let empty = std::env::join_paths(Vec::<PathBuf>::new()).unwrap();
        let dir = PathBuf::from("inst");
        let expected = dir.join(crate::local::exe("speech"));
        let found = find_programs(Some(empty.clone()), Some(dir.clone()), &|p| p == expected);
        assert_eq!(found, vec![std::path::absolute(&expected).unwrap()]);
        assert!(find_programs(Some(empty.clone()), Some(dir), &|_| false).is_empty());
        assert!(find_programs(Some(empty), None, &|_| true).is_empty());

        // Both: PATH first, the installer's copy second.
        let on_path = crate::test_dir::TestDir::named("aivtuber-voice-path");
        let name = crate::local::exe("speech");
        std::fs::write(on_path.join(&name), b"x").unwrap();
        let path_var = std::env::join_paths([on_path.join("")]).unwrap();
        let found = find_programs(Some(path_var), Some(PathBuf::from("inst")), &|p| {
            p.is_file() || p == Path::new("inst").join(&name)
        });
        assert_eq!(found.len(), 2);
        assert_eq!(
            found[1],
            std::path::absolute(Path::new("inst").join(&name)).unwrap()
        );
        assert!(found.iter().all(|path| path.is_absolute()));
    }

    #[test]
    fn a_relative_path_entry_resolves_to_an_absolute_program() {
        let cwd = std::env::current_dir().unwrap();
        let dir = crate::test_dir::TestDir::create(cwd.join(format!(
            "aivtuber-voice-relative-path-{}",
            std::process::id()
        )));
        let name = crate::local::exe("speech");
        std::fs::write(dir.join(&name), b"x").unwrap();
        let relative = dir.strip_prefix(&cwd).expect("test dir under current dir");
        let path_var = std::env::join_paths([relative]).unwrap();
        let found = find_programs(Some(path_var), None, &|path| path.is_file());
        assert_eq!(found.len(), 1);
        assert!(found[0].is_absolute());
        assert_eq!(found[0], std::path::absolute(dir.join(name)).unwrap());
    }

    #[test]
    fn a_program_that_does_not_run_has_failed_and_none_at_all_is_missing() {
        let program = Path::new("no-such-speech-program");
        let probe = probe_program(program, Duration::from_secs(2));
        assert_eq!(probe, Probe::Failed(program.to_path_buf()));
        assert_eq!(probe_first(&[], Duration::from_secs(1)), Probe::Missing);
        let (voice, warning) = resolve(VoiceChoice::SpeechCpp, &probe);
        assert_eq!(voice, TtsVoice::Supertonic);
        let warning = warning.unwrap();
        assert!(warning.contains("did not answer") && !warning.contains("was found"));
    }

    #[test]
    fn a_path_with_a_line_break_is_never_written() {
        let s = SpeechCpp {
            program: PathBuf::from("/odd\nAIVTUBER_X=1/speech"),
            device: Some("Vulkan0".into()),
        };
        let (voice, warning) = resolve(VoiceChoice::SpeechCpp, &Probe::Gpu(s));
        assert_eq!(voice, TtsVoice::Supertonic);
        assert!(warning.unwrap().contains("line break"));
    }

    #[test]
    fn the_hint_leads_with_the_manual_edit_and_says_what_force_costs() {
        let hint = install_hint();
        let by_hand = hint.find("by hand").unwrap();
        let force = hint.find("--force").unwrap();
        assert!(by_hand < force);
        assert!(hint.contains("new secrets") && hint.contains("drops your own edits"));
    }

    #[test]
    fn the_probe_passes_on_no_setting_or_key_of_the_app() {
        let mut command = Command::new("speech");
        scrub_env(
            &mut command,
            ["AIVTUBER_CONTROL_SECRET", "PATH", "AIVTUBER_OPENAI_API_KEY"]
                .into_iter()
                .map(std::ffi::OsString::from),
        );
        let removed: Vec<String> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(key, _)| key.to_string_lossy().into_owned())
            .collect();
        for key in [
            "AIVTUBER_CONTROL_SECRET",
            "AIVTUBER_OPENAI_API_KEY",
            "OPENROUTER_API_KEY",
            "AIVIS_API",
            "YOUTUBE_API_KEY",
        ] {
            assert!(removed.iter().any(|r| r.eq_ignore_ascii_case(key)), "{key}");
        }
        assert!(!removed.iter().any(|r| r.eq_ignore_ascii_case("PATH")));
    }

    #[cfg(unix)]
    mod scripts {
        use super::super::*;
        use std::os::unix::fs::PermissionsExt;

        fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
            let path = dir.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        }

        #[test]
        fn a_hang_a_failure_and_a_flood_are_all_bounded() {
            let dir = crate::test_dir::TestDir::named("aivtuber-voice-scripts");
            let short = Duration::from_secs(2);

            let hang = script(&dir, "hang", "sleep 30");
            let started = Instant::now();
            assert_eq!(probe_program(&hang, short), Probe::Failed(hang.clone()));
            assert!(started.elapsed() < Duration::from_secs(10));

            // A grandchild that keeps stdout open after the program exits.
            let held = script(&dir, "held", "sleep 30 &\necho 'Vulkan0 gpu X'");
            let started = Instant::now();
            assert_eq!(probe_program(&held, short), Probe::Failed(held.clone()));
            assert!(started.elapsed() < Duration::from_secs(10));

            let fail = script(&dir, "fail", "echo 'Vulkan0 gpu X'; exit 1");
            assert_eq!(probe_program(&fail, short), Probe::Failed(fail.clone()));

            // 1 MiB of output: read up to the cap, the rest drained, no hang.
            let flood = script(
                &dir,
                "flood",
                "echo 'Vulkan0 gpu X'; head -c 1048576 /dev/zero | tr '\\0' 'a'; echo",
            );
            let probe = probe_program(&flood, Duration::from_secs(10));
            assert!(matches!(probe, Probe::Gpu(ref s) if s.device.as_deref() == Some("Vulkan0")));

            // A failing program on PATH falls back to the next one.
            let ok = script(&dir, "ok", "echo 'Vulkan0 gpu X'");
            assert!(matches!(
                probe_first(&[fail.clone(), ok], short),
                Probe::Gpu(_)
            ));
        }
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
