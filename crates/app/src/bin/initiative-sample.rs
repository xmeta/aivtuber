//! Dev-only sampler for idle initiative wording (issue #583).
//!
//! Drives the real `InitiativeDirector` (kind choice, topic order, avoid-list)
//! and the real `initiative::build_request` against an OpenAI-compatible
//! Thinking endpoint through the same adapter the app uses, with no TTS,
//! avatar or audio, and writes one JSON line per initiative:
//!
//! ```text
//! initiative-sample --endpoint http://127.0.0.1:8080/v1/chat/completions \
//!     --model <alias> --topics topics.txt --count 55 --out <dir>/sample.jsonl
//! ```
//!
//! Each line is `{"i":0,"kind":"idle_observation","topic":"...","text":"..."}`
//! (`"error"` replaces `"text"` when generation failed). Logical time only:
//! the director is advanced one budget gap per initiative, no sleeping. The
//! output is the model's raw reply, before the runtime's publication gate.
//! Authentication follows the app: `AIVTUBER_OPENAI_AUTH` and
//! `AIVTUBER_OPENAI_API_KEY` (a loopback endpoint needs
//! `AIVTUBER_OPENAI_AUTH=unauthenticated-loopback`). Keep the output file
//! outside the repository.

use aivtuber_adapters::{
    OpenAiResponsesAdapter, OpenAiResponsesConfig, ThinkingAuthentication, ThinkingWire,
};
use aivtuber_app::initiative::{
    Decision, InitiativeConfig, InitiativeDirector, InitiativeInputs, MIN_GAP_MS, build_request,
    mint_event,
};
use aivtuber_domain::{ThinkingEngine, parse_persona, parse_topics};
use clap::Parser;
use std::error::Error;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

/// Hard cap so a typo cannot start an unbounded run.
const MAX_COUNT: usize = 500;

#[derive(Parser)]
#[command(about = "Sample idle initiative replies from an OpenAI-compatible endpoint (#583)")]
struct Args {
    /// Thinking endpoint (chat-completions URL for llama-server).
    #[arg(long)]
    endpoint: String,
    /// Model alias sent to the endpoint.
    #[arg(long)]
    model: String,
    /// Topic list file (one topic per line, same format as the app's).
    #[arg(long)]
    topics: Option<PathBuf>,
    /// Character sheet file, attached as the app does.
    #[arg(long)]
    persona: Option<PathBuf>,
    /// Initiatives to sample (1 to 500).
    #[arg(long, default_value_t = 55)]
    count: usize,
    /// `chat-completions` or `responses`.
    #[arg(long, default_value = "chat-completions")]
    wire: String,
    #[arg(long, default_value_t = 256)]
    max_output_tokens: u64,
    #[arg(long, default_value_t = 30_000)]
    timeout_ms: u64,
    /// JSONL output file; keep it outside the repository.
    #[arg(long)]
    out: PathBuf,
}

fn main() {
    if let Err(error) = run(Args::parse()) {
        eprintln!("initiative-sample: {error}");
        std::process::exit(1);
    }
}

fn run(args: Args) -> Result<(), Box<dyn Error>> {
    if args.count == 0 || args.count > MAX_COUNT {
        return Err(format!("--count must be 1 to {MAX_COUNT}").into());
    }
    let wire =
        ThinkingWire::parse(&args.wire).ok_or("--wire must be chat-completions or responses")?;
    let config = OpenAiResponsesConfig {
        endpoint: args.endpoint,
        model_alias: args.model,
        max_output_tokens: args.max_output_tokens,
        timeout: Duration::from_millis(args.timeout_ms),
        wire,
        ..OpenAiResponsesConfig::default()
    };
    let auth = ThinkingAuthentication::from_policy(
        std::env::var("AIVTUBER_OPENAI_AUTH").ok().as_deref(),
        std::env::var("AIVTUBER_OPENAI_API_KEY").ok(),
    )?;
    let engine = OpenAiResponsesAdapter::with_authentication(config, auth)?;

    let topics = match &args.topics {
        Some(path) => {
            parse_topics(&fs::read(path)?).map_err(|error| format!("topics: {error:?}"))?
        }
        None => parse_topics(b"").map_err(|error| format!("topics: {error:?}"))?,
    };
    let persona = match &args.persona {
        Some(path) => {
            parse_persona(&fs::read(path)?).map_err(|error| format!("persona: {error:?}"))?
        }
        None => None,
    };

    let mut director = InitiativeDirector::new(InitiativeConfig::default(), 0);
    director.set_topics(topics.entries());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()?;
    let mut out = fs::File::create(&args.out)?;
    let mut now_ms = InitiativeConfig::default().idle_ms;
    for i in 0..args.count {
        let inputs = InitiativeInputs {
            now_ms,
            viewer_connected: true,
            ..InitiativeInputs::default()
        };
        let Decision::Fire {
            event_id,
            kind,
            topic,
        } = director.evaluate(&inputs)
        else {
            return Err(format!("the director did not fire at initiative {i}").into());
        };
        let event = mint_event(&event_id, kind, now_ms, i as u64 + 1);
        let recent: Vec<String> = director.recent_texts().map(str::to_owned).collect();
        let openers: Vec<String> = director.recent_openers().map(str::to_owned).collect();
        let topic_text = topic.as_ref().map(|pick| pick.text.as_str());
        let mut request = build_request(&event, kind, topic_text, &recent, &openers)?;
        if let Some(persona) = &persona {
            request
                .curated_context
                .insert(0, persona.to_thinking_content());
            request.validate()?;
        }
        let result = runtime.block_on(engine.generate(&request));
        let mut line = serde_json::json!({
            "i": i,
            "kind": kind.name(),
            "topic": topic_text,
        });
        match result {
            Ok(reply) => {
                director.completed(now_ms, Some(&reply.text));
                line["text"] = reply.text.into();
            }
            Err(error) => {
                director.failed(now_ms);
                line["error"] = error.to_string().into();
            }
        }
        writeln!(out, "{line}")?;
        now_ms += MIN_GAP_MS;
    }
    Ok(())
}
