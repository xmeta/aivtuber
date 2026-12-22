//! The first-run guide (issue #564): `aivtuber-setup` with no arguments, run
//! from a terminal, asks which profile to set up and for a confirmation, then
//! runs the very same `local` or `hybrid` command a person would type.
//!
//! The guide decides nothing about provisioning. It only maps answers to a
//! [`Profile`]; the caller runs the existing subcommand with its existing
//! defaults, so explicit commands, `--help` and non-terminal use are untouched.
//! The one option it adds is `--voice`: speech.cpp's Irodori-TTS voice (and,
//! in the same prompt, chibi-tts) is
//! offered (and recommended) only when speech.cpp is installed and lists a GPU.
//! All terminal I/O sits behind [`Prompter`], so the decisions (selection,
//! refusal, cancellation) are tested without a terminal. The real prompter
//! wraps `cliclack` (reuse decision of #564: wrap, setup crate only).

use crate::voice::{Probe, VoiceChoice};
use std::io;

/// Exit code of a prompt cancelled with Esc or Ctrl+C (128 + SIGINT).
pub const EXIT_CANCELLED: i32 = 130;

/// The profile the person picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Local,
    OpenRouter,
}

impl Profile {
    /// The existing subcommand this choice runs, with all of its defaults.
    pub const fn subcommand(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::OpenRouter => "hybrid",
        }
    }
}

/// Esc or Ctrl+C at a prompt. Nothing has been provisioned when this is raised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

/// What the guide ended with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Proceed(Profile, VoiceChoice),
    Declined,
    /// The OpenRouter profile was picked but its env file is already there:
    /// `hybrid` never overwrites it without `--force`, so asking for a
    /// confirmation (and then a key) would only end in an error.
    AlreadySetUp(Profile),
}

/// Which default env files already sit beside this program: the same paths
/// `local`, `hybrid` and `start` use when `--env-file` is not given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Existing {
    pub local: bool,
    pub hybrid: bool,
}

impl Existing {
    const fn has(self, profile: Profile) -> bool {
        match profile {
            Profile::Local => self.local,
            Profile::OpenRouter => self.hybrid,
        }
    }

    const fn other(self, profile: Profile) -> bool {
        match profile {
            Profile::Local => self.hybrid,
            Profile::OpenRouter => self.local,
        }
    }
}

/// Terminal interaction, kept narrow so tests can script it.
pub trait Prompter {
    fn select_profile(&mut self) -> Result<Profile, Cancelled>;
    /// `default` answer is always No; see [`decide`].
    fn confirm(&mut self, profile: Profile, key_in_environment: bool) -> Result<bool, Cancelled>;
    fn note(&mut self, text: &str);
    /// speech.cpp sees the GPU `device`: which voice? Recommended: speech.cpp.
    fn select_voice(&mut self, device: &str) -> Result<VoiceChoice, Cancelled>;
}

/// Whether the no-argument run is a guided one: nothing on the command line
/// and stdin, stdout and stderr all attached to a terminal.
pub const fn should_guide(
    argument_count: usize,
    stdin_tty: bool,
    stdout_tty: bool,
    stderr_tty: bool,
) -> bool {
    argument_count <= 1 && stdin_tty && stdout_tty && stderr_tty
}

/// Introduction shown before the selector (Japanese first, English beside it).
pub const INTRO: &str = "aivtuber 初回セットアップ / first-run setup";

/// What each profile does, shown with the selector. The OpenRouter text names
/// the billing and the egress (docs/security-threat-model.adoc section 10.1).
pub const fn explanation(profile: Profile) -> &'static str {
    match profile {
        Profile::Local => {
            "ローカル: 言語モデルもこのPCで動かします。モデル等を数GBダウンロードします（合計は `aivtuber-setup local --dry-run` で確認できます）。配信コメントは外部に送られません。\n\
             Local: the language model runs on this PC. Several GB of models are downloaded (see `aivtuber-setup local --dry-run`); chat stays on this machine."
        }
        Profile::OpenRouter => {
            "OpenRouter: 応答の生成だけをクラウド(openrouter.ai)で行います。モデルのダウンロードは不要ですが、チャットの文章と応答生成に必要な文脈が openrouter.ai に送られ、あなたのOpenRouterアカウントに従量課金されます。APIキーが必要です。\n\
             OpenRouter: only reply generation runs in the cloud. Chat text and the context a reply needs are sent to openrouter.ai and billed to your OpenRouter account. An API key is required."
        }
    }
}

/// The confirmation question. The key line says where the key will come from
/// without ever showing it.
pub fn confirm_text(profile: Profile, key_in_environment: bool) -> String {
    match profile {
        Profile::Local => {
            "ローカル構成をセットアップします（ダウンロードと設定ファイルの作成）。実行しますか？ / Set up the local profile now (downloads and writes the env file)?"
                .to_owned()
        }
        Profile::OpenRouter => {
            let key = if key_in_environment {
                "APIキーは環境変数 OPENROUTER_API_KEY から読みます。/ The key is read from OPENROUTER_API_KEY."
            } else {
                "APIキーは次の画面で、入力を隠して尋ねます。/ You are asked for the key next, with the input hidden."
            };
            format!(
                "OpenRouter構成をセットアップします（チャットがopenrouter.aiへ送られ、課金されます）。{key} 実行しますか？ / Set up the OpenRouter profile now (chat is sent to openrouter.ai and billed)? {key}"
            )
        }
    }
}

/// Shown before the selector when an env file already exists: the person who
/// runs the program again most likely wants to start it, not set it up.
pub const ALREADY_SET_UP: &str = "セットアップ済みの構成があります。起動は `aivtuber-setup start` です。/ A profile is already set up; start it with `aivtuber-setup start`.";

/// Shown before the selector instead of [`ALREADY_SET_UP`] when both env
/// files exist: `start` then refuses to guess (`start::default_env_file`).
pub const BOTH_SET_UP: &str = "ローカルとOpenRouterの両方の構成ファイルがあります。起動は `aivtuber-setup start --env-file <ファイル>` でどちらかを指定してください。/ Both the local and the OpenRouter env files exist; start one with `aivtuber-setup start --env-file <file>`.";

/// Shown when OpenRouter is picked and `hybrid-profile.env` exists.
pub const HYBRID_EXISTS: &str = "OpenRouter構成はセットアップ済みです（hybrid-profile.env があります）。起動は `aivtuber-setup start`、作り直すときは `aivtuber-setup hybrid --force` です（新しい秘密値とAPIキーで書き直します）。/ The OpenRouter profile is already set up (hybrid-profile.env exists). Start it with `aivtuber-setup start`; to recreate it, run `aivtuber-setup hybrid --force` (new secrets and a new key).";

/// Shown when Local is picked and `local-profile.env` exists.
pub const LOCAL_EXISTS: &str = "ローカル構成はセットアップ済みです。もう一度実行すると、ダウンロード済みのファイルを確認し、足りないものだけ取得します。local-profile.env はそのまま残します。/ The local profile is already set up. Running it again verifies what is on disk, fetches only what is missing and keeps local-profile.env.";

/// Shown when the other profile's env file exists: `start` refuses to guess
/// between two env files (`start::default_env_file`).
pub const BOTH_PROFILES: &str = "もう一方の構成ファイルもあるため、起動時は `aivtuber-setup start --env-file <ファイル>` でどちらかを指定してください。/ The other profile's env file exists too, so `start` will need `--env-file <file>` to say which one to start.";

/// Shown when speech.cpp is installed but lists no GPU: Supertonic is kept.
pub const SPEECH_CPU_ONLY: &str = "speech.cpp はありますが GPU が見つからないため、声は標準の Supertonic にします（CPU では Irodori-TTS の長い返事が話す速さに追いつきません）。/ speech.cpp is installed but lists no GPU, so the voice stays Supertonic (on a CPU, Irodori-TTS speaks a long reply more slowly than real time).";

/// Shown when speech.cpp is not installed.
pub const SPEECH_MISSING: &str = "声は標準の Supertonic です。GPU のある PC では speech.cpp を入れると Irodori-TTS の声も選べます（docs/local-profile-quickstart.adoc の speech.cpp の節）。/ The voice is the bundled Supertonic. On a PC with a GPU, installing speech.cpp offers the Irodori-TTS voice too (speech.cpp section of docs/local-profile-quickstart.adoc).";

/// Shown while `speech devices` runs (up to a few seconds).
pub const SPEECH_CHECKING: &str = "speech.cpp（Irodori-TTS の声）が使えるか確認しています… / Checking whether speech.cpp (the Irodori-TTS voice) can be used...";

/// Shown when a `speech` program is there but does not answer.
pub const SPEECH_FAILED: &str = "speech.cpp が応答しなかったため、声は標準の Supertonic にします（`speech devices` を実行して原因を確認できます）。/ speech.cpp did not answer, so the voice stays Supertonic (run `speech devices` to see why).";

/// The speech.cpp check, run at most once and only when its answer is used
/// (`speech devices` can take seconds); its result goes on to provisioning,
/// so `local`/`hybrid` do not run it again.
pub struct SpeechCheck<'a> {
    check: Box<dyn FnMut() -> Probe + 'a>,
    result: Option<Probe>,
}

impl<'a> SpeechCheck<'a> {
    pub fn new(check: impl FnMut() -> Probe + 'a) -> Self {
        Self {
            check: Box::new(check),
            result: None,
        }
    }

    /// A check whose answer is known (tests).
    pub fn fixed(probe: Probe) -> Self {
        Self::new(move || probe.clone())
    }

    fn get(&mut self, p: &mut dyn Prompter) -> &Probe {
        if self.result.is_none() {
            p.note(SPEECH_CHECKING);
            self.result = Some((self.check)());
        }
        self.result.get_or_insert(Probe::Missing)
    }

    /// The answer, when it was asked for.
    pub fn into_result(self) -> Option<Probe> {
        self.result
    }
}

/// Ask, then decide. Refusal returns [`Outcome::Declined`] and nothing else is
/// asked; cancellation at any prompt returns [`Cancelled`]. Picking OpenRouter
/// when its env file exists returns [`Outcome::AlreadySetUp`] without a
/// confirmation, so no key is asked for that would be thrown away.
pub fn decide(
    p: &mut dyn Prompter,
    key_in_environment: bool,
    existing: Existing,
    speech: &mut SpeechCheck,
) -> Result<Outcome, Cancelled> {
    p.note(INTRO);
    if existing.local && existing.hybrid {
        p.note(BOTH_SET_UP);
    } else if existing.local || existing.hybrid {
        p.note(ALREADY_SET_UP);
    }
    let profile = p.select_profile()?;
    if existing.has(profile) {
        match profile {
            Profile::OpenRouter => {
                p.note(HYBRID_EXISTS);
                if existing.other(profile) {
                    p.note(BOTH_PROFILES);
                }
                return Ok(Outcome::AlreadySetUp(profile));
            }
            Profile::Local => p.note(LOCAL_EXISTS),
        }
    }
    if existing.other(profile) {
        p.note(BOTH_PROFILES);
    }
    // An existing env file is kept, so a voice asked for now would not be
    // written: nothing is asked, and speech.cpp is not even checked, then.
    let voice = if existing.has(profile) {
        VoiceChoice::Supertonic
    } else {
        match speech.get(p).clone() {
            Probe::Gpu(s) => p.select_voice(s.device.as_deref().unwrap_or("GPU"))?,
            Probe::CpuOnly(_) => {
                p.note(SPEECH_CPU_ONLY);
                VoiceChoice::Supertonic
            }
            Probe::Failed(_) => {
                p.note(SPEECH_FAILED);
                VoiceChoice::Supertonic
            }
            Probe::Missing => {
                p.note(SPEECH_MISSING);
                VoiceChoice::Supertonic
            }
        }
    };
    if p.confirm(profile, key_in_environment)? {
        Ok(Outcome::Proceed(profile, voice))
    } else {
        Ok(Outcome::Declined)
    }
}

/// Run the guide and, only on a confirmed choice, `provision`. Returns the
/// process exit code: 0 on refusal or an OpenRouter profile that is already
/// set up (nothing provisioned), 130 on cancellation
/// (nothing provisioned), otherwise whatever `provision` returns.
/// `provision` gets the speech.cpp check's answer when it was made.
pub fn run(
    p: &mut dyn Prompter,
    key_in_environment: bool,
    existing: Existing,
    mut speech: SpeechCheck,
    provision: impl FnOnce(Profile, VoiceChoice, Option<Probe>) -> i32,
) -> i32 {
    match decide(p, key_in_environment, existing, &mut speech) {
        Ok(Outcome::Proceed(profile, voice)) => provision(profile, voice, speech.into_result()),
        Ok(Outcome::AlreadySetUp(_)) => 0,
        Ok(Outcome::Declined) => {
            p.note("セットアップを実行せずに終了しました。/ Nothing was set up.");
            0
        }
        Err(Cancelled) => {
            p.note("中止しました。何も変更していません。/ Cancelled; nothing was changed.");
            EXIT_CANCELLED
        }
    }
}

/// The key prompt: masked, validated by the same rules as the environment
/// variable. The validator's message never contains the value.
pub fn prompt_key() -> Result<String, KeyPromptError> {
    cliclack::password("OpenRouter APIキー / OpenRouter API key (入力は表示されません)")
        .mask('*')
        .validate(|value: &String| {
            crate::config::ApiKey::parse(value)
                .map(|_| ())
                .map_err(|e| e.to_string())
        })
        .interact()
        .map_err(KeyPromptError::from_io)
}

/// Why the masked prompt returned no key.
#[derive(Debug, PartialEq, Eq)]
pub enum KeyPromptError {
    Cancelled,
    Failed(String),
}

impl KeyPromptError {
    fn from_io(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::Interrupted {
            Self::Cancelled
        } else {
            Self::Failed(format!("cannot read the key: {e}"))
        }
    }
}

/// The real terminal, through cliclack (it draws on stderr).
pub struct TerminalPrompter;

/// Any prompt error leaves without an answer, so nothing is provisioned. Esc
/// and Ctrl+C arrive as `Interrupted`; a terminal that fails mid-prompt is
/// treated the same way, because provisioning without an answer is never right.
fn lift<T>(r: io::Result<T>) -> Result<T, Cancelled> {
    r.map_err(|_| Cancelled)
}

impl Prompter for TerminalPrompter {
    fn select_profile(&mut self) -> Result<Profile, Cancelled> {
        let _ = cliclack::note(
            "プロファイル / Profiles",
            format!(
                "{}\n\n{}",
                explanation(Profile::Local),
                explanation(Profile::OpenRouter)
            ),
        );
        lift(
            cliclack::select("どちらをセットアップしますか？ / Which profile?")
                .initial_value(Profile::Local)
                .item(
                    Profile::Local,
                    "ローカル / Local (推奨 / default)",
                    "モデルをこのPCで実行",
                )
                .item(
                    Profile::OpenRouter,
                    "OpenRouter",
                    "クラウドで応答生成・課金あり",
                )
                .interact(),
        )
    }

    fn confirm(&mut self, profile: Profile, key_in_environment: bool) -> Result<bool, Cancelled> {
        lift(
            cliclack::confirm(confirm_text(profile, key_in_environment))
                .initial_value(false)
                .interact(),
        )
    }

    fn note(&mut self, text: &str) {
        let _ = cliclack::log::remark(text);
    }

    fn select_voice(&mut self, device: &str) -> Result<VoiceChoice, Cancelled> {
        lift(
            cliclack::select(format!(
                "声を選んでください / Which voice? (speech.cpp が GPU {device} を使えます / speech.cpp can use the GPU {device})"
            ))
            .initial_value(VoiceChoice::SpeechCpp)
            .item(
                VoiceChoice::SpeechCpp,
                "Irodori-TTS (speech.cpp) (推奨 / recommended)",
                "GPU で高速・自然な日本語",
            )
            .item(
                VoiceChoice::Supertonic,
                "Supertonic (標準 / bundled)",
                "追加のインストール不要",
            )
            .item(
                VoiceChoice::Chibi,
                "chibi-tts (CPU、軽量 / light)",
                "非力な CPU 向け。約 16 MB を追加で取得",
            )
            .interact(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Script {
        profile: Result<Profile, Cancelled>,
        confirm: Result<bool, Cancelled>,
        voice: Result<VoiceChoice, Cancelled>,
        asked_voice: Vec<String>,
        asked_confirm: Vec<(Profile, bool)>,
        notes: Vec<String>,
    }

    impl Script {
        fn new(profile: Result<Profile, Cancelled>, confirm: Result<bool, Cancelled>) -> Self {
            Self {
                profile,
                confirm,
                voice: Ok(VoiceChoice::SpeechCpp),
                asked_voice: Vec::new(),
                asked_confirm: Vec::new(),
                notes: Vec::new(),
            }
        }
    }

    impl Prompter for Script {
        fn select_profile(&mut self) -> Result<Profile, Cancelled> {
            self.profile
        }
        fn confirm(&mut self, profile: Profile, env: bool) -> Result<bool, Cancelled> {
            self.asked_confirm.push((profile, env));
            self.confirm
        }
        fn note(&mut self, text: &str) {
            self.notes.push(text.to_owned());
        }
        fn select_voice(&mut self, device: &str) -> Result<VoiceChoice, Cancelled> {
            self.asked_voice.push(device.to_owned());
            self.voice
        }
    }

    #[test]
    fn only_a_bare_run_with_three_terminals_is_guided() {
        assert!(should_guide(1, true, true, true));
        assert!(should_guide(0, true, true, true));
        assert!(!should_guide(2, true, true, true), "explicit arguments");
        assert!(!should_guide(1, false, true, true), "piped stdin");
        assert!(!should_guide(1, true, false, true), "redirected stdout");
        assert!(!should_guide(1, true, true, false), "redirected stderr");
    }

    #[test]
    fn each_choice_maps_to_the_existing_subcommand() {
        assert_eq!(Profile::Local.subcommand(), "local");
        assert_eq!(Profile::OpenRouter.subcommand(), "hybrid");
        for (pick, expected) in [(Profile::Local, "local"), (Profile::OpenRouter, "hybrid")] {
            let mut p = Script::new(Ok(pick), Ok(true));
            let mut ran = Vec::new();
            let code = run(
                &mut p,
                false,
                Existing::default(),
                SpeechCheck::fixed(Probe::Missing),
                |profile, _, _| {
                    ran.push(profile.subcommand());
                    0
                },
            );
            assert_eq!((code, ran), (0, vec![expected]));
        }
    }

    #[test]
    fn refusal_exits_zero_and_provisions_nothing() {
        let mut p = Script::new(Ok(Profile::OpenRouter), Ok(false));
        let mut calls = 0;
        let code = run(
            &mut p,
            false,
            Existing::default(),
            SpeechCheck::fixed(Probe::Missing),
            |_, _, _| {
                calls += 1;
                0
            },
        );
        assert_eq!((code, calls), (0, 0));
    }

    #[test]
    fn cancelling_either_prompt_exits_130_and_provisions_nothing() {
        for mut p in [
            Script::new(Err(Cancelled), Ok(true)),
            Script::new(Ok(Profile::Local), Err(Cancelled)),
        ] {
            let mut calls = 0;
            let code = run(
                &mut p,
                false,
                Existing::default(),
                SpeechCheck::fixed(Probe::Missing),
                |_, _, _| {
                    calls += 1;
                    0
                },
            );
            assert_eq!((code, calls), (EXIT_CANCELLED, 0));
        }
        assert_eq!(EXIT_CANCELLED, 130);
        // Cancelling the selector asks no confirmation.
        let mut p = Script::new(Err(Cancelled), Ok(true));
        let _ = run(
            &mut p,
            false,
            Existing::default(),
            SpeechCheck::fixed(Probe::Missing),
            |_, _, _| 0,
        );
        assert!(p.asked_confirm.is_empty());
    }

    #[test]
    fn a_failing_provision_keeps_its_exit_code() {
        let mut p = Script::new(Ok(Profile::Local), Ok(true));
        assert_eq!(
            run(
                &mut p,
                false,
                Existing::default(),
                SpeechCheck::fixed(Probe::Missing),
                |_, _, _| 1
            ),
            1
        );
    }

    #[test]
    fn the_confirmation_is_asked_for_the_chosen_profile_and_key_source() {
        let mut p = Script::new(Ok(Profile::OpenRouter), Ok(true));
        let _ = decide(
            &mut p,
            true,
            Existing::default(),
            &mut SpeechCheck::fixed(Probe::Missing),
        );
        assert_eq!(p.asked_confirm, vec![(Profile::OpenRouter, true)]);
    }

    #[test]
    fn the_texts_explain_download_billing_egress_and_the_key_source_without_a_secret() {
        let local = explanation(Profile::Local);
        assert!(local.contains("GB") && local.contains("--dry-run"));
        let cloud = explanation(Profile::OpenRouter);
        assert!(
            cloud.contains("openrouter.ai") && cloud.contains("課金") && cloud.contains("billed")
        );
        for env in [true, false] {
            let text = confirm_text(Profile::OpenRouter, env);
            assert!(text.contains("openrouter.ai"), "{text}");
            assert!(!text.contains("sk-or"), "{text}");
            assert_eq!(
                text.contains("OPENROUTER_API_KEY から読みます"),
                env,
                "{text}"
            );
        }
        for text in [
            INTRO,
            explanation(Profile::Local),
            explanation(Profile::OpenRouter),
            &confirm_text(Profile::Local, false),
        ] {
            assert!(
                text.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c)),
                "Japanese first: {text}"
            );
        }
    }

    #[test]
    fn an_existing_openrouter_profile_asks_nothing_more_and_provisions_nothing() {
        let existing = Existing {
            local: false,
            hybrid: true,
        };
        let mut p = Script::new(Ok(Profile::OpenRouter), Ok(true));
        let mut calls = 0;
        let code = run(
            &mut p,
            false,
            existing,
            SpeechCheck::fixed(Probe::Missing),
            |_, _, _| {
                calls += 1;
                0
            },
        );
        assert_eq!((code, calls), (0, 0));
        assert!(
            p.asked_confirm.is_empty(),
            "no confirmation, so no key prompt"
        );
        assert_eq!(p.notes[1], ALREADY_SET_UP);
        assert!(p.notes.iter().any(|n| n == HYBRID_EXISTS));
        assert!(HYBRID_EXISTS.contains("aivtuber-setup start"));
        assert!(HYBRID_EXISTS.contains("hybrid --force"));
    }

    #[test]
    fn an_existing_local_profile_is_verified_again_after_confirmation() {
        let existing = Existing {
            local: true,
            hybrid: false,
        };
        let mut p = Script::new(Ok(Profile::Local), Ok(true));
        let mut ran = Vec::new();
        let code = run(
            &mut p,
            false,
            existing,
            SpeechCheck::fixed(Probe::Missing),
            |profile, _, _| {
                ran.push(profile);
                0
            },
        );
        assert_eq!((code, ran), (0, vec![Profile::Local]));
        assert_eq!(p.asked_confirm, vec![(Profile::Local, false)]);
        assert!(p.notes.iter().any(|n| n == LOCAL_EXISTS));
        assert!(!p.notes.iter().any(|n| n == BOTH_PROFILES));
    }

    #[test]
    fn setting_up_the_other_profile_warns_that_start_needs_env_file() {
        for (pick, existing) in [
            (
                Profile::Local,
                Existing {
                    local: false,
                    hybrid: true,
                },
            ),
            (
                Profile::OpenRouter,
                Existing {
                    local: true,
                    hybrid: false,
                },
            ),
        ] {
            let mut p = Script::new(Ok(pick), Ok(true));
            assert_eq!(
                decide(
                    &mut p,
                    false,
                    existing,
                    &mut SpeechCheck::fixed(Probe::Missing)
                ),
                Ok(Outcome::Proceed(pick, VoiceChoice::Supertonic))
            );
            assert!(p.notes.iter().any(|n| n == BOTH_PROFILES), "{pick:?}");
            assert_eq!(p.asked_confirm, vec![(pick, false)]);
        }
    }

    #[test]
    fn both_env_files_say_start_needs_env_file_on_every_path() {
        let both = Existing {
            local: true,
            hybrid: true,
        };
        for pick in [Profile::Local, Profile::OpenRouter] {
            let mut p = Script::new(Ok(pick), Ok(false));
            let _ = decide(&mut p, false, both, &mut SpeechCheck::fixed(Probe::Missing));
            assert_eq!(p.notes[1], BOTH_SET_UP, "{pick:?}");
            assert!(!p.notes.iter().any(|n| n == ALREADY_SET_UP), "{pick:?}");
            assert!(p.notes.iter().any(|n| n == BOTH_PROFILES), "{pick:?}");
        }
        assert!(BOTH_SET_UP.contains("--env-file"));
    }

    #[test]
    fn a_fresh_install_shows_no_already_set_up_notes() {
        let mut p = Script::new(Ok(Profile::Local), Ok(false));
        let _ = decide(
            &mut p,
            false,
            Existing::default(),
            &mut SpeechCheck::fixed(Probe::Missing),
        );
        assert_eq!(
            p.notes,
            vec![
                INTRO.to_owned(),
                SPEECH_CHECKING.to_owned(),
                SPEECH_MISSING.to_owned()
            ]
        );
    }

    #[test]
    fn the_existing_profile_notes_are_japanese_first() {
        for text in [
            ALREADY_SET_UP,
            BOTH_SET_UP,
            HYBRID_EXISTS,
            LOCAL_EXISTS,
            BOTH_PROFILES,
            SPEECH_CPU_ONLY,
            SPEECH_MISSING,
            SPEECH_CHECKING,
            SPEECH_FAILED,
        ] {
            let first = text.split(" / ").next().unwrap_or_default();
            assert!(
                first
                    .chars()
                    .any(|c| ('\u{3040}'..='\u{30ff}').contains(&c)),
                "Japanese first: {text}"
            );
        }
    }

    #[test]
    fn io_errors_map_to_cancel_only_for_interrupt() {
        assert_eq!(
            KeyPromptError::from_io(io::ErrorKind::Interrupted.into()),
            KeyPromptError::Cancelled
        );
        assert!(matches!(
            KeyPromptError::from_io(io::ErrorKind::BrokenPipe.into()),
            KeyPromptError::Failed(_)
        ));
    }

    fn speech(device: Option<&str>) -> crate::voice::SpeechCpp {
        crate::voice::SpeechCpp {
            program: std::path::PathBuf::from("speech"),
            device: device.map(str::to_owned),
        }
    }

    #[test]
    fn a_gpu_speech_cpp_is_offered_and_the_choice_reaches_provision() {
        let gpu = Probe::Gpu(speech(Some("Vulkan0")));
        for pick in [VoiceChoice::SpeechCpp, VoiceChoice::Supertonic] {
            let mut p = Script::new(Ok(Profile::Local), Ok(true));
            p.voice = Ok(pick);
            let mut ran = Vec::new();
            let code = run(
                &mut p,
                false,
                Existing::default(),
                SpeechCheck::fixed(gpu.clone()),
                |profile, voice, _| {
                    ran.push((profile, voice));
                    0
                },
            );
            assert_eq!((code, ran), (0, vec![(Profile::Local, pick)]));
            assert_eq!(p.asked_voice, vec!["Vulkan0".to_owned()]);
        }
    }

    #[test]
    fn without_a_gpu_or_speech_cpp_no_voice_is_asked_and_supertonic_stays() {
        for (probe, note) in [
            (Probe::CpuOnly(speech(None)), SPEECH_CPU_ONLY),
            (Probe::Missing, SPEECH_MISSING),
            (Probe::Failed("speech".into()), SPEECH_FAILED),
        ] {
            let mut p = Script::new(Ok(Profile::OpenRouter), Ok(true));
            assert_eq!(
                decide(
                    &mut p,
                    false,
                    Existing::default(),
                    &mut SpeechCheck::fixed(probe)
                ),
                Ok(Outcome::Proceed(
                    Profile::OpenRouter,
                    VoiceChoice::Supertonic
                ))
            );
            assert!(p.asked_voice.is_empty());
            assert!(p.notes.iter().any(|n| n == note));
        }
    }

    #[test]
    fn an_existing_env_file_is_kept_so_no_voice_is_asked() {
        let existing = Existing {
            local: true,
            hybrid: false,
        };
        let mut p = Script::new(Ok(Profile::Local), Ok(true));
        let outcome = decide(
            &mut p,
            false,
            existing,
            &mut SpeechCheck::new(|| panic!("an existing env file needs no check")),
        );
        assert_eq!(
            outcome,
            Ok(Outcome::Proceed(Profile::Local, VoiceChoice::Supertonic))
        );
        assert!(p.asked_voice.is_empty());
    }

    #[test]
    fn cancelling_the_voice_prompt_exits_130_and_asks_no_confirmation() {
        let mut p = Script::new(Ok(Profile::Local), Ok(true));
        p.voice = Err(Cancelled);
        let code = run(
            &mut p,
            false,
            Existing::default(),
            SpeechCheck::fixed(Probe::Gpu(speech(Some("Vulkan0")))),
            |_, _, _| 0,
        );
        assert_eq!(code, EXIT_CANCELLED);
        assert!(p.asked_confirm.is_empty());
    }

    #[test]
    fn speech_cpp_is_checked_once_and_its_answer_reaches_provision() {
        let mut calls = 0;
        let mut p = Script::new(Ok(Profile::Local), Ok(true));
        let mut handed = None;
        let code = run(
            &mut p,
            false,
            Existing::default(),
            SpeechCheck::new(|| {
                calls += 1;
                Probe::Gpu(speech(Some("Vulkan0")))
            }),
            |_, voice, probe| {
                handed = Some((voice, probe));
                0
            },
        );
        assert_eq!(code, 0);
        assert_eq!(calls, 1);
        assert_eq!(
            handed,
            Some((
                VoiceChoice::SpeechCpp,
                Some(Probe::Gpu(speech(Some("Vulkan0"))))
            ))
        );
        assert!(p.notes.iter().any(|n| n == SPEECH_CHECKING));
        // The OpenRouter profile already set up asks nothing and checks nothing.
        let mut p = Script::new(Ok(Profile::OpenRouter), Ok(true));
        let existing = Existing {
            local: false,
            hybrid: true,
        };
        let check = SpeechCheck::new(|| panic!("not needed"));
        assert_eq!(run(&mut p, false, existing, check, |_, _, _| 1), 0);
    }
}
