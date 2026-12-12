//! The first-run guide (issue #564): `aivtuber-setup` with no arguments, run
//! from a terminal, asks which profile to set up and for a confirmation, then
//! runs the very same `local` or `hybrid` command a person would type.
//!
//! The guide decides nothing about provisioning. It only maps answers to a
//! [`Profile`]; the caller runs the existing subcommand with its existing
//! defaults, so explicit commands, `--help` and non-terminal use are untouched.
//! All terminal I/O sits behind [`Prompter`], so the decisions (selection,
//! refusal, cancellation) are tested without a terminal. The real prompter
//! wraps `cliclack` (reuse decision of #564: wrap, setup crate only).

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
    Proceed(Profile),
    Declined,
}

/// Terminal interaction, kept narrow so tests can script it.
pub trait Prompter {
    fn select_profile(&mut self) -> Result<Profile, Cancelled>;
    /// `default` answer is always No; see [`decide`].
    fn confirm(&mut self, profile: Profile, key_in_environment: bool) -> Result<bool, Cancelled>;
    fn note(&mut self, text: &str);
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

/// Ask, then decide. Refusal returns [`Outcome::Declined`] and nothing else is
/// asked; cancellation at any prompt returns [`Cancelled`].
pub fn decide(p: &mut dyn Prompter, key_in_environment: bool) -> Result<Outcome, Cancelled> {
    p.note(INTRO);
    let profile = p.select_profile()?;
    if p.confirm(profile, key_in_environment)? {
        Ok(Outcome::Proceed(profile))
    } else {
        Ok(Outcome::Declined)
    }
}

/// Run the guide and, only on a confirmed choice, `provision`. Returns the
/// process exit code: 0 on refusal (nothing provisioned), 130 on cancellation
/// (nothing provisioned), otherwise whatever `provision` returns.
pub fn run(
    p: &mut dyn Prompter,
    key_in_environment: bool,
    provision: impl FnOnce(Profile) -> i32,
) -> i32 {
    match decide(p, key_in_environment) {
        Ok(Outcome::Proceed(profile)) => provision(profile),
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
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Script {
        profile: Result<Profile, Cancelled>,
        confirm: Result<bool, Cancelled>,
        asked_confirm: Vec<(Profile, bool)>,
        notes: Vec<String>,
    }

    impl Script {
        fn new(profile: Result<Profile, Cancelled>, confirm: Result<bool, Cancelled>) -> Self {
            Self {
                profile,
                confirm,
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
            let code = run(&mut p, false, |profile| {
                ran.push(profile.subcommand());
                0
            });
            assert_eq!((code, ran), (0, vec![expected]));
        }
    }

    #[test]
    fn refusal_exits_zero_and_provisions_nothing() {
        let mut p = Script::new(Ok(Profile::OpenRouter), Ok(false));
        let mut calls = 0;
        let code = run(&mut p, false, |_| {
            calls += 1;
            0
        });
        assert_eq!((code, calls), (0, 0));
    }

    #[test]
    fn cancelling_either_prompt_exits_130_and_provisions_nothing() {
        for mut p in [
            Script::new(Err(Cancelled), Ok(true)),
            Script::new(Ok(Profile::Local), Err(Cancelled)),
        ] {
            let mut calls = 0;
            let code = run(&mut p, false, |_| {
                calls += 1;
                0
            });
            assert_eq!((code, calls), (EXIT_CANCELLED, 0));
        }
        assert_eq!(EXIT_CANCELLED, 130);
        // Cancelling the selector asks no confirmation.
        let mut p = Script::new(Err(Cancelled), Ok(true));
        let _ = run(&mut p, false, |_| 0);
        assert!(p.asked_confirm.is_empty());
    }

    #[test]
    fn a_failing_provision_keeps_its_exit_code() {
        let mut p = Script::new(Ok(Profile::Local), Ok(true));
        assert_eq!(run(&mut p, false, |_| 1), 1);
    }

    #[test]
    fn the_confirmation_is_asked_for_the_chosen_profile_and_key_source() {
        let mut p = Script::new(Ok(Profile::OpenRouter), Ok(true));
        let _ = decide(&mut p, true);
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
}
