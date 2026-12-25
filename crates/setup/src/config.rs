//! The env file the local profile runs from (docs/local-profile-quickstart.adoc
//! step 4). `KEY=VALUE` per line, no quoting, `#` comments, UTF-8. The same
//! file is read by `aivtuber-setup start`; because values are unquoted it also
//! works with `docker run --env-file` style tools and is trivial to parse.
//!
//! The file holds two generated secrets (the memory pseudonym key and the
//! control secret); the `hybrid` profile's file also holds the OpenRouter API
//! key. It is never overwritten without `--force`, is created owner-only on
//! Unix, and is never printed.

use crate::voice::TtsVoice;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Where everything lives once provisioned.
#[derive(Debug, Clone)]
pub struct Paths {
    pub llama_server: PathBuf,
    pub llm_gguf: PathBuf,
    /// The vision projector of a multimodal profile.
    pub llm_mmproj: Option<PathBuf>,
    pub vad_model: PathBuf,
    pub stt_model_dir: PathBuf,
    pub tts_model_dir: PathBuf,
    pub tts_sidecar: PathBuf,
    pub speech_sidecar: PathBuf,
    pub stt_worker: PathBuf,
    pub app: PathBuf,
    pub pack_root: PathBuf,
    pub audio_root: PathBuf,
    pub avatar_page_dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct Secrets {
    pub pseudonym_key_hex: String,
    pub control_secret: String,
}

impl Secrets {
    pub fn generate() -> Result<Self, String> {
        let mut key = [0u8; 32];
        let mut secret = [0u8; 16];
        getrandom::fill(&mut key).map_err(|e| format!("no system randomness: {e}"))?;
        getrandom::fill(&mut secret).map_err(|e| format!("no system randomness: {e}"))?;
        Ok(Self {
            pseudonym_key_hex: crate::download::hex(&key),
            // 16 random bytes as 32 hex characters: exactly the 32 the app requires.
            control_secret: crate::download::hex(&secret),
        })
    }
}

/// What `start` uses when an older env file lacks the profile keys.
pub const LLAMA_ALIAS: &str = "gemma-4-e4b-it-qat";
pub const LLAMA_DEFAULT_CONTEXT: u32 = 4096;
/// A cold first start reads and hashes every pinned file from a possibly slow
/// or busy disk (docs/local-profile-quickstart.adoc, "Slow first start"); the
/// app's own default of 60 s then leaves no margin.
pub const TTS_READY_TIMEOUT_MS: u64 = 180_000;
pub const DEFAULT_LLAMA_PORT: u16 = 18080;
pub const TTS_PORT: u16 = 8770;
pub const AVATAR_PORT: u16 = 8765;
/// The local operation panel (#335), next to the avatar page.
pub const PANEL_PORT: u16 = 8766;

fn push(text: &mut String, key: &str, value: &str) {
    text.push_str(key);
    text.push('=');
    text.push_str(value);
    text.push('\n');
}

/// Who runs the language model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LlmMode {
    /// `start` runs the pinned llama-server on loopback.
    Managed,
    /// The operator runs it; the app talks to this loopback URL.
    External(String),
    /// Skipped or not on disk: `start` refuses until this is fixed.
    Missing,
}

/// The profile-dependent part of the env file.
#[derive(Debug, Clone)]
pub struct LlmSetup {
    pub profile: String,
    pub alias: String,
    pub model_version: String,
    pub context: u32,
    pub parallel: Option<u32>,
    pub mode: LlmMode,
}

/// Accepts `http://<loopback>[:port][/path]`; an empty path becomes the
/// `/v1/responses` route the app calls. The app refuses anything that is not
/// loopback; this refuses it earlier, with the way out.
pub fn normalize_llm_endpoint(raw: &str) -> Result<String, String> {
    let url = url::Url::parse(raw).map_err(|e| format!("--llm-endpoint {raw:?}: {e}"))?;
    if url.scheme() != "http" {
        return Err(format!(
            "--llm-endpoint must be an http:// loopback URL, not {}://",
            url.scheme()
        ));
    }
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        None => false,
    };
    if !loopback || !url.username().is_empty() || url.password().is_some() {
        return Err("--llm-endpoint must be a loopback address (127.0.0.1, [::1] or localhost) without credentials; the local profile refuses any other endpoint".to_owned());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("--llm-endpoint must not carry a query or fragment".to_owned());
    }
    let mut url = url;
    if url.path() == "/" || url.path().is_empty() {
        url.set_path("/v1/responses");
    }
    Ok(url.to_string())
}

/// An OpenRouter API key. It is checked to be one line of printable ASCII
/// (it is written as an env-file value, so a newline would inject a variable),
/// is never printed, and its `Debug` is redacted.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiKey(<redacted>)")
    }
}

impl ApiKey {
    pub const MIN_LEN: usize = 8;
    pub const MAX_LEN: usize = 256;

    /// Surrounding whitespace (a pasted newline) is dropped; anything else
    /// outside `!`..`~` is refused. The error never contains the value.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let key = raw.trim();
        if key.is_empty() {
            return Err("the API key is empty".to_owned());
        }
        if !(Self::MIN_LEN..=Self::MAX_LEN).contains(&key.len()) {
            return Err(format!(
                "the API key must be {} to {} characters (it was {})",
                Self::MIN_LEN,
                Self::MAX_LEN,
                key.len()
            ));
        }
        if !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(
                "the API key may contain only printable ASCII characters without spaces or line breaks; was it pasted whole?"
                    .to_owned(),
            );
        }
        Ok(Self(key.to_owned()))
    }

    /// The only way to read the value: for the env file and the key check.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

/// The hybrid profile's Thinking setup (`aivtuber-setup hybrid`).
#[derive(Debug, Clone)]
pub struct HybridSetup {
    /// `None` only for a dry run, which writes nothing.
    pub api_key: Option<ApiKey>,
    /// Validated OpenRouter model ids; the first is the one the app starts on.
    pub models: Vec<String>,
}

/// The voice section. Supertonic is the bundled sidecar the app supervises.
/// speech.cpp (a worker the app starts) conflicts with the sidecar's variables,
/// so those are written commented out, ready to switch back. With chibi (in the
/// app process) they stay set: Supertonic can then be chosen in the operation
/// panel and is not started until it is (docs/local-profile-quickstart.adoc).
fn push_voice(t: &mut String, paths: &Paths, voice: &TtsVoice) {
    let p = |path: &Path| path.display().to_string();
    let replaced = matches!(voice, TtsVoice::SpeechCpp(_));
    match voice {
        TtsVoice::Supertonic => t.push_str("\n# local TTS (supervised child)\n"),
        TtsVoice::SpeechCpp(s) => {
            t.push_str(
                "\n# local TTS: Irodori-TTS through a speech.cpp worker the app supervises\n",
            );
            push(t, "AIVTUBER_TTS_BACKEND", "speech-cpp");
            push(t, "AIVTUBER_SPEECHCPP_PROGRAM", &p(&s.program));
            push(t, "AIVTUBER_SPEECHCPP_MODEL", crate::voice::MODEL);
            match &s.device {
                Some(device) => push(t, "AIVTUBER_SPEECHCPP_DEVICE", device),
                None => t.push_str("# no GPU device was listed: the worker chooses (CPU)\n"),
            }
        }
        TtsVoice::Chibi { model_dir, mecari } => {
            t.push_str("\n# local TTS: chibi-tts inside the app (CPU)\n");
            push(t, "AIVTUBER_TTS_BACKEND", "chibi");
            push(t, "AIVTUBER_CHIBI_MODEL_DIR", &p(model_dir));
            if *mecari {
                push(t, "AIVTUBER_CHIBI_READER", "mecari");
            }
        }
    }
    if matches!(voice, TtsVoice::Chibi { .. }) {
        t.push_str(
            "\n# Supertonic (the bundled voice): choose it in the panel; started only then\n",
        );
    }
    if replaced {
        t.push_str("\n# Supertonic (the bundled voice): to switch back, comment out the lines above\n# and remove the leading `# ` of these\n");
    }
    let mut line = |key: &str, value: &str| {
        if replaced {
            t.push_str("# ");
        }
        push(t, key, value);
    };
    line(
        "AIVTUBER_TTS_ENDPOINT",
        &format!("http://127.0.0.1:{TTS_PORT}/v1/synthesize"),
    );
    line("AIVTUBER_TTS_SIDECAR", &p(&paths.tts_sidecar));
    line("AIVTUBER_TTS_SIDECAR_MODEL_DIR", &p(&paths.tts_model_dir));
    line("AIVTUBER_TTS_SIDECAR_AMPLITUDE_VISEMES", "true");
    line(
        "AIVTUBER_TTS_SIDECAR_READY_TIMEOUT_MS",
        &TTS_READY_TIMEOUT_MS.to_string(),
    );
}

/// The sections every profile shares: pack and audio, the local voice and
/// speech children, the local avatar, the operation panel and the ingress
/// ceiling. Only the Thinking role differs between profiles.
fn push_common(t: &mut String, paths: &Paths, voice: &TtsVoice) {
    let p = |path: &Path| path.display().to_string();
    t.push_str("\n# pack, audio\n");
    push(t, "AIVTUBER_PACK_ROOT", &p(&paths.pack_root));
    push(t, "AIVTUBER_AUDIO_ROOT", &p(&paths.audio_root));
    push_voice(t, paths, voice);
    t.push_str("\n# speech input (supervised children); the app splits ARGS on whitespace\n");
    push(t, "AIVTUBER_SPEECH_SIDECAR", &p(&paths.speech_sidecar));
    push(
        t,
        "AIVTUBER_SPEECH_SIDECAR_ARGS",
        &format!("--model {} --language ja", p(&paths.vad_model)),
    );
    push(t, "AIVTUBER_SPEECH_STT_WORKER", &p(&paths.stt_worker));
    push(t, "AIVTUBER_SPEECH_STT_MODEL_DIR", &p(&paths.stt_model_dir));
    push(t, "AIVTUBER_SPEECH_CONVERSATION", "true");
    push(t, "AIVTUBER_SPEECH_FLOOR", "true");
    push(t, "AIVTUBER_SPEECH_BARGE_IN", "true");
    t.push_str("\n# local avatar\n");
    push(t, "AIVTUBER_AVATAR_OUTPUT", "local");
    push(t, "AIVTUBER_LOCAL_AVATAR_PORT", &AVATAR_PORT.to_string());
    push(
        t,
        "AIVTUBER_LOCAL_AVATAR_PAGE_DIR",
        &p(&paths.avatar_page_dir),
    );
    t.push_str("\n# local operation panel (loopback only; the app prints its URL, the secret is in the fragment)\n");
    push(t, "AIVTUBER_PANEL", "true");
    push(t, "AIVTUBER_PANEL_PORT", &PANEL_PORT.to_string());
    push(t, "AIVTUBER_PANEL_PAGE_DIR", &p(&paths.avatar_page_dir));
    t.push_str("\n# untrusted-input ceiling\n");
    push(t, "AIVTUBER_INGRESS_MAX_TRUST", "untrusted");
    push(
        t,
        "AIVTUBER_INGRESS_SOURCE_CLASSES",
        "public_chat,donation,speech",
    );
}

/// The `hybrid` profile's env file (issue #366): the local stack with the
/// Thinking role on OpenRouter. There is no llama-server, so `start` runs only
/// the app. Holds the API key: owner-only, never printed.
pub fn render_hybrid(
    paths: &Paths,
    secrets: &Secrets,
    key: &ApiKey,
    models: &[String],
    voice: &TtsVoice,
) -> String {
    let p = |path: &Path| path.display().to_string();
    let mut t = String::new();
    t.push_str("# Generated by `aivtuber-setup hybrid` (docs/hybrid-profile-quickstart.adoc).\n");
    t.push_str("# Holds three secrets, including your OpenRouter API key: do not share or commit this file.\n");
    t.push_str("# KEY=VALUE, no quoting. Start the whole profile with `aivtuber-setup start --env-file <this file>`.\n\n");
    t.push_str(
        "# profile and Thinking: the one role that leaves this machine (HTTPS to openrouter.ai)\n",
    );
    push(&mut t, "AIVTUBER_MODE", "hybrid");
    push(&mut t, "AIVTUBER_GENERATIVE_ENABLED", "true");
    push(&mut t, "AIVTUBER_THINKING_PROVIDER", "openrouter");
    push(&mut t, "AIVTUBER_OPENAI_AUTH", "bearer");
    push(&mut t, "AIVTUBER_OPENAI_API_KEY", key.expose());
    push(
        &mut t,
        "AIVTUBER_OPENAI_MODEL",
        models.first().map_or("", String::as_str),
    );
    push(&mut t, "AIVTUBER_OPENAI_BACKEND_NAME", "openrouter");
    if models.len() > 1 {
        // The panel's model switch (#365): `alias:version` entries, split on
        // the last `:`, so the version `openrouter` keeps `vendor/model:variant`
        // aliases intact. Only models named at setup can be switched to.
        let choices: Vec<String> = models.iter().map(|m| format!("{m}:openrouter")).collect();
        push(&mut t, "AIVTUBER_OPENAI_MODEL_CHOICES", &choices.join(","));
    }
    t.push_str("# Optional session spend cap in USD; Thinking stops when OpenRouter-reported cost reaches it.\n");
    t.push_str("# AIVTUBER_THINKING_COST_CAP_USD=1.00\n");
    push(
        &mut t,
        "AIVTUBER_MEMORY_PSEUDONYM_KEY_HEX",
        &secrets.pseudonym_key_hex,
    );
    push(&mut t, "AIVTUBER_CONTROL_SECRET", &secrets.control_secret);
    push_common(&mut t, paths, voice);
    t.push_str("\n# read by `aivtuber-setup start` only; the app ignores these\n");
    t.push_str("# The language model is remote: `start` runs only the app, no llama-server.\n");
    push(&mut t, "AIVTUBER_SETUP_APP", &p(&paths.app));
    push(&mut t, "AIVTUBER_SETUP_LLAMA_MODE", "remote");
    t
}

/// The local profile's env file: llama-server on loopback.
pub fn render(
    paths: &Paths,
    secrets: &Secrets,
    llama_port: u16,
    gpu_layers: u32,
    llm: &LlmSetup,
    voice: &TtsVoice,
) -> String {
    let p = |path: &Path| path.display().to_string();
    let mut t = String::new();
    t.push_str("# Generated by `aivtuber-setup local` (docs/local-profile-quickstart.adoc).\n");
    t.push_str("# Holds two secrets: do not share or commit this file. KEY=VALUE, no quoting.\n");
    t.push_str("# Start the whole profile with `aivtuber-setup start`.\n\n");
    t.push_str("# profile and Thinking (llama-server on loopback)\n");
    push(&mut t, "AIVTUBER_MODE", "local");
    push(&mut t, "AIVTUBER_GENERATIVE_ENABLED", "true");
    push(&mut t, "AIVTUBER_OPENAI_AUTH", "unauthenticated-loopback");
    let endpoint = match &llm.mode {
        LlmMode::External(url) => url.clone(),
        _ => format!("http://127.0.0.1:{llama_port}/v1/responses"),
    };
    push(&mut t, "AIVTUBER_OPENAI_ENDPOINT", &endpoint);
    push(&mut t, "AIVTUBER_OPENAI_MODEL", &llm.alias);
    push(&mut t, "AIVTUBER_OPENAI_MODEL_VERSION", &llm.model_version);
    push(&mut t, "AIVTUBER_OPENAI_BACKEND_NAME", "llama-server");
    push(&mut t, "AIVTUBER_OPENAI_MAX_OUTPUT_TOKENS", "96");
    // Token streaming (#83 S3c) is on where it was measured: the pinned
    // llama-server with the default model. A server you run yourself, or the
    // other model profile, was not measured and keeps whole-reply Thinking.
    let streamed = matches!(llm.mode, LlmMode::Managed) && llm.alias == LLAMA_ALIAS;
    push(
        &mut t,
        "AIVTUBER_THINKING_STREAM",
        if streamed { "on" } else { "off" },
    );
    push(
        &mut t,
        "AIVTUBER_MEMORY_PSEUDONYM_KEY_HEX",
        &secrets.pseudonym_key_hex,
    );
    push(&mut t, "AIVTUBER_CONTROL_SECRET", &secrets.control_secret);
    push_common(&mut t, paths, voice);
    t.push_str("\n# read by `aivtuber-setup start` only; the app ignores these\n");
    push(&mut t, "AIVTUBER_SETUP_APP", &p(&paths.app));
    push(&mut t, "AIVTUBER_SETUP_PROFILE", &llm.profile);
    let (mode, why) = match &llm.mode {
        LlmMode::Managed => ("managed", ""),
        LlmMode::External(_) => (
            "external",
            "# --llm-endpoint: you run the model server; `start` runs only the app.\n",
        ),
        LlmMode::Missing => (
            "missing",
            "# The model or llama-server was skipped or is not on disk, so `start` refuses.\n# Run `aivtuber-setup local` again without --skip, or pass --llm-endpoint <loopback url>.\n",
        ),
    };
    t.push_str(why);
    push(&mut t, "AIVTUBER_SETUP_LLAMA_MODE", mode);
    // Only a managed server has these; otherwise they are written commented out
    // so the file never points at a path that does not exist.
    let managed = llm.mode == LlmMode::Managed;
    let mut line = |key: &str, value: &str| {
        if !managed {
            t.push_str("# ");
        }
        push(&mut t, key, value);
    };
    line("AIVTUBER_SETUP_LLAMA_SERVER", &p(&paths.llama_server));
    line("AIVTUBER_SETUP_LLAMA_GGUF", &p(&paths.llm_gguf));
    if let Some(mmproj) = &paths.llm_mmproj {
        line("AIVTUBER_SETUP_LLAMA_MMPROJ", &p(mmproj));
    }
    line("AIVTUBER_SETUP_LLAMA_PORT", &llama_port.to_string());
    line("AIVTUBER_SETUP_LLAMA_GPU_LAYERS", &gpu_layers.to_string());
    line("AIVTUBER_SETUP_LLAMA_CONTEXT", &llm.context.to_string());
    if let Some(parallel) = llm.parallel {
        line("AIVTUBER_SETUP_LLAMA_PARALLEL", &parallel.to_string());
    }
    line("AIVTUBER_SETUP_LLAMA_ALIAS", &llm.alias);
    t
}

#[derive(Debug, PartialEq, Eq)]
pub enum WriteOutcome {
    Written,
    /// The file existed and `--force` was not given; nothing was touched.
    KeptExisting,
}

/// Creates the env file. An existing file is never replaced unless `force`.
pub fn write_env(path: &Path, content: &str, force: bool) -> Result<WriteOutcome, String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut options = OpenOptions::new();
    options.write(true);
    if force {
        options.create(true).truncate(true);
    } else {
        options.create_new(true); // refuses atomically if it exists
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(mut file) => {
            // `mode` applies only when the file is created: a file that
            // `--force` replaces keeps its old permissions unless set here.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(std::fs::Permissions::from_mode(0o600))
                    .map_err(|e| format!("cannot restrict {}: {e}", path.display()))?;
            }
            file.write_all(content.as_bytes())
                .map_err(|e| e.to_string())?;
            Ok(WriteOutcome::Written)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(WriteOutcome::KeptExisting),
        Err(e) => Err(format!("cannot write {}: {e}", path.display())),
    }
}

/// Parses `KEY=VALUE` lines (comments and blanks skipped; first `=` splits).
pub fn parse_env(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            let k = k.trim();
            (!k.is_empty()).then(|| (k.to_owned(), v.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> Paths {
        let q = |s: &str| PathBuf::from(s);
        Paths {
            llama_server: q("/a/llama-server"),
            llm_gguf: q("/a/m.gguf"),
            llm_mmproj: None,
            vad_model: q("/a/vad.onnx"),
            stt_model_dir: q("/a/k2v2"),
            tts_model_dir: q("/a/tts"),
            tts_sidecar: q("/r/local-tts-sidecar"),
            speech_sidecar: q("/r/speech-vad-sidecar"),
            stt_worker: q("/r/speech-stt-worker"),
            app: q("/r/aivtuber-app"),
            pack_root: q("/r/pack"),
            audio_root: q("/r/pack/audio"),
            avatar_page_dir: q("/r/page"),
        }
    }

    fn scratch(tag: &str) -> crate::test_dir::TestDir {
        crate::test_dir::TestDir::named(&format!("aivtuber-config-{tag}"))
    }

    fn setup(mode: LlmMode) -> LlmSetup {
        LlmSetup {
            profile: "default".into(),
            alias: LLAMA_ALIAS.into(),
            model_version: "UD-Q4_K_XL".into(),
            context: 4096,
            parallel: None,
            mode,
        }
    }

    #[test]
    fn the_rendered_file_has_the_quickstart_keys_and_no_remote_credential() {
        let secrets = Secrets::generate().unwrap();
        assert_eq!(secrets.pseudonym_key_hex.len(), 64);
        assert_eq!(secrets.control_secret.len(), 32);
        let text = render(
            &paths(),
            &secrets,
            18080,
            99,
            &setup(LlmMode::Managed),
            &TtsVoice::Supertonic,
        );
        let map: std::collections::BTreeMap<_, _> = parse_env(&text).into_iter().collect();
        assert_eq!(map["AIVTUBER_MODE"], "local");
        assert_eq!(map["AIVTUBER_OPENAI_AUTH"], "unauthenticated-loopback");
        assert_eq!(
            map["AIVTUBER_OPENAI_ENDPOINT"],
            "http://127.0.0.1:18080/v1/responses"
        );
        assert_eq!(map["AIVTUBER_OPENAI_MODEL"], LLAMA_ALIAS);
        assert_eq!(map["AIVTUBER_THINKING_STREAM"], "on");
        assert_eq!(
            map["AIVTUBER_SPEECH_SIDECAR_ARGS"],
            "--model /a/vad.onnx --language ja"
        );
        assert_eq!(
            map["AIVTUBER_MEMORY_PSEUDONYM_KEY_HEX"],
            secrets.pseudonym_key_hex
        );
        assert_eq!(map["AIVTUBER_PANEL"], "true");
        // #632: without `donation` the app refuses every Super Chat.
        assert_eq!(map["AIVTUBER_INGRESS_MAX_TRUST"], "untrusted");
        assert_eq!(
            map["AIVTUBER_INGRESS_SOURCE_CLASSES"],
            "public_chat,donation,speech"
        );
        assert_eq!(map["AIVTUBER_PANEL_PORT"], PANEL_PORT.to_string());
        assert_eq!(map["AIVTUBER_PANEL_PAGE_DIR"], "/r/page");
        assert!(!map.keys().any(|k| k.starts_with("AIVTUBER_PANEL_BIND")));
        assert_eq!(map["AIVTUBER_SETUP_LLAMA_GPU_LAYERS"], "99");
        assert_eq!(map["AIVTUBER_SETUP_LLAMA_MODE"], "managed");
        assert_eq!(map["AIVTUBER_SETUP_LLAMA_CONTEXT"], "4096");
        assert_eq!(map["AIVTUBER_SETUP_LLAMA_ALIAS"], LLAMA_ALIAS);
        assert_eq!(map["AIVTUBER_TTS_SIDECAR_READY_TIMEOUT_MS"], "180000");
        assert!(!map.contains_key("AIVTUBER_SETUP_LLAMA_PARALLEL"));
        assert!(!map.contains_key("AIVTUBER_SETUP_LLAMA_MMPROJ"));
        assert!(!map.keys().any(|k| k.contains("API_KEY")));
        // Both secrets are distinct per run.
        assert_ne!(
            secrets.control_secret,
            Secrets::generate().unwrap().control_secret
        );
    }

    #[test]
    fn a_vision_profile_writes_its_projector_slots_and_alias() {
        let mut p = paths();
        p.llm_mmproj = Some(PathBuf::from("/a/mmproj.gguf"));
        let mut s = setup(LlmMode::Managed);
        s.alias = "qwen3-vl-4b-instruct".into();
        s.context = 8192;
        s.parallel = Some(2);
        let text = render(
            &p,
            &Secrets::generate().unwrap(),
            18080,
            99,
            &s,
            &TtsVoice::Supertonic,
        );
        let map: std::collections::BTreeMap<_, _> = parse_env(&text).into_iter().collect();
        assert_eq!(map["AIVTUBER_OPENAI_MODEL"], "qwen3-vl-4b-instruct");
        assert_eq!(map["AIVTUBER_SETUP_LLAMA_ALIAS"], "qwen3-vl-4b-instruct");
        assert_eq!(map["AIVTUBER_SETUP_LLAMA_MMPROJ"], "/a/mmproj.gguf");
        assert_eq!(map["AIVTUBER_SETUP_LLAMA_CONTEXT"], "8192");
        assert_eq!(map["AIVTUBER_SETUP_LLAMA_PARALLEL"], "2");
        // Not the measured model: whole-reply Thinking.
        assert_eq!(map["AIVTUBER_THINKING_STREAM"], "off");
    }

    #[test]
    fn a_missing_model_is_commented_out_and_an_external_one_has_its_endpoint() {
        let secrets = Secrets::generate().unwrap();
        let text = render(
            &paths(),
            &secrets,
            18080,
            99,
            &setup(LlmMode::Missing),
            &TtsVoice::Supertonic,
        );
        let map: std::collections::BTreeMap<_, _> = parse_env(&text).into_iter().collect();
        assert_eq!(map["AIVTUBER_SETUP_LLAMA_MODE"], "missing");
        assert!(!map.keys().any(|k| k == "AIVTUBER_SETUP_LLAMA_GGUF"));
        assert!(text.contains("# AIVTUBER_SETUP_LLAMA_GGUF=/a/m.gguf"));
        assert!(text.contains("--llm-endpoint"));

        let url = "http://127.0.0.1:9000/v1/responses".to_owned();
        let text = render(
            &paths(),
            &secrets,
            18080,
            99,
            &setup(LlmMode::External(url.clone())),
            &TtsVoice::Supertonic,
        );
        let map: std::collections::BTreeMap<_, _> = parse_env(&text).into_iter().collect();
        assert_eq!(map["AIVTUBER_SETUP_LLAMA_MODE"], "external");
        assert_eq!(map["AIVTUBER_OPENAI_ENDPOINT"], url);
        assert!(!map.contains_key("AIVTUBER_SETUP_LLAMA_SERVER"));
        // A server you run yourself was not measured, may not stream.
        assert_eq!(map["AIVTUBER_THINKING_STREAM"], "off");
    }

    /// The sidecar lines beside chibi make Supertonic choosable in the panel
    /// (crates/app/src/chibi_bridge.rs tests that the app accepts them).
    #[test]
    fn the_chibi_voice_keeps_the_sidecar_lines_so_the_panel_can_choose_supertonic() {
        let secrets = Secrets::generate().unwrap();
        for mecari in [false, true] {
            let voice = TtsVoice::Chibi {
                model_dir: PathBuf::from("/a/chibi"),
                mecari,
            };
            let hybrid_models = ["a/b".to_owned()];
            let key = ApiKey::parse("sk-or-test-key").unwrap();
            for text in [
                render(
                    &paths(),
                    &secrets,
                    18080,
                    0,
                    &setup(LlmMode::Managed),
                    &voice,
                ),
                render_hybrid(&paths(), &secrets, &key, &hybrid_models, &voice),
            ] {
                let map: std::collections::BTreeMap<String, String> =
                    parse_env(&text).into_iter().collect();
                assert_eq!(map["AIVTUBER_TTS_BACKEND"], "chibi");
                assert_eq!(map["AIVTUBER_CHIBI_MODEL_DIR"], "/a/chibi");
                assert_eq!(
                    map.get("AIVTUBER_CHIBI_READER").map(String::as_str),
                    mecari.then_some("mecari")
                );
                assert_eq!(map["AIVTUBER_TTS_SIDECAR"], "/r/local-tts-sidecar");
                assert_eq!(map["AIVTUBER_TTS_SIDECAR_MODEL_DIR"], "/a/tts");
                assert!(map.contains_key("AIVTUBER_TTS_ENDPOINT"));
                assert!(!map.keys().any(|k| k.starts_with("AIVTUBER_SPEECHCPP")));
                assert!(map.contains_key("AIVTUBER_SPEECH_STT_WORKER"));
            }
        }
    }

    #[test]
    fn the_speech_cpp_voice_replaces_the_sidecar_lines_and_keeps_them_to_switch_back() {
        use crate::voice::SpeechCpp;
        let secrets = Secrets::generate().unwrap();
        let gpu = TtsVoice::SpeechCpp(SpeechCpp {
            program: PathBuf::from("/s/speech"),
            device: Some("Vulkan0".into()),
        });
        let text = render(
            &paths(),
            &secrets,
            18080,
            99,
            &setup(LlmMode::Managed),
            &gpu,
        );
        let map: std::collections::BTreeMap<_, _> = parse_env(&text).into_iter().collect();
        assert_eq!(map["AIVTUBER_TTS_BACKEND"], "speech-cpp");
        assert_eq!(map["AIVTUBER_SPEECHCPP_PROGRAM"], "/s/speech");
        assert_eq!(map["AIVTUBER_SPEECHCPP_MODEL"], "irodori-tts-v5-mf");
        assert_eq!(map["AIVTUBER_SPEECHCPP_DEVICE"], "Vulkan0");
        // The app refuses AIVTUBER_TTS_ENDPOINT / AIVTUBER_TTS_SIDECAR with a backend.
        assert!(
            !map.keys()
                .any(|k| k == "AIVTUBER_TTS_ENDPOINT" || k.starts_with("AIVTUBER_TTS_SIDECAR"))
        );
        assert!(text.contains("# AIVTUBER_TTS_SIDECAR=/r/local-tts-sidecar\n"));
        assert!(text.contains("# AIVTUBER_TTS_SIDECAR_MODEL_DIR=/a/tts\n"));

        let cpu = TtsVoice::SpeechCpp(SpeechCpp {
            program: PathBuf::from("/s/speech"),
            device: None,
        });
        let key = ApiKey::parse("sk-or-test-key").unwrap();
        let text = render_hybrid(&paths(), &secrets, &key, &["a/b".into()], &cpu);
        let map: std::collections::BTreeMap<_, _> = parse_env(&text).into_iter().collect();
        assert_eq!(map["AIVTUBER_TTS_BACKEND"], "speech-cpp");
        assert!(!map.contains_key("AIVTUBER_SPEECHCPP_DEVICE"));
        assert!(!map.contains_key("AIVTUBER_TTS_SIDECAR"));

        // Supertonic stays exactly as before: no backend variable at all.
        let text = render(
            &paths(),
            &secrets,
            18080,
            99,
            &setup(LlmMode::Managed),
            &TtsVoice::Supertonic,
        );
        let map: std::collections::BTreeMap<_, _> = parse_env(&text).into_iter().collect();
        assert!(
            !map.keys()
                .any(|k| k == "AIVTUBER_TTS_BACKEND" || k.starts_with("AIVTUBER_SPEECHCPP"))
        );
        assert_eq!(map["AIVTUBER_TTS_SIDECAR"], "/r/local-tts-sidecar");
        assert_eq!(
            map["AIVTUBER_TTS_ENDPOINT"],
            "http://127.0.0.1:8770/v1/synthesize"
        );
    }

    #[test]
    fn the_llm_endpoint_must_be_loopback_http() {
        assert_eq!(
            normalize_llm_endpoint("http://127.0.0.1:9000").unwrap(),
            "http://127.0.0.1:9000/v1/responses"
        );
        assert_eq!(
            normalize_llm_endpoint("http://localhost:9000/custom").unwrap(),
            "http://localhost:9000/custom"
        );
        assert!(normalize_llm_endpoint("http://[::1]:9000/").is_ok());
        for bad in [
            "https://127.0.0.1:9000",
            "http://example.com/v1/responses",
            "http://192.168.1.5:8080",
            "http://0.0.0.0:8080",
            "http://user:pw@127.0.0.1:9000",
            "http://127.0.0.1:9000/?key=1",
            "not a url",
        ] {
            assert!(normalize_llm_endpoint(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_existing_env_file_is_kept_unless_forced() {
        let dir = scratch("force");
        let path = dir.join("local-profile.env");
        assert_eq!(
            write_env(&path, "A=1\n", false).unwrap(),
            WriteOutcome::Written
        );
        assert_eq!(
            write_env(&path, "A=2\n", false).unwrap(),
            WriteOutcome::KeptExisting
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "A=1\n");
        assert_eq!(
            write_env(&path, "A=3\n", true).unwrap(),
            WriteOutcome::Written
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "A=3\n");
    }

    #[test]
    fn parse_env_skips_comments_and_splits_on_the_first_equals() {
        let parsed = parse_env("# c\n\nA=1\nB=x=y z\n  C = 3 \nnovalue\n");
        assert_eq!(
            parsed,
            vec![
                ("A".into(), "1".into()),
                ("B".into(), "x=y z".into()),
                ("C".into(), " 3".into()),
            ]
        );
    }
}
