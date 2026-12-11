//! Offline recall-probe check for ADR-0030 (#80 S3). Dev tooling, not shipped.
//!
//! ```text
//! node scripts/watchable-hour-feed.mjs --manifest probe > feed.json
//! recall-probe-sample --feed feed.json \
//!     --probes examples/recall-probes/watchable-hour-chat-v1.json \
//!     --out <path outside the repository>.jsonl \
//!     [--performer-turns turns.jsonl | --regenerate] [--generate] \
//!     [--persona-file persona.md] [--llama-url URL] [--model NAME] \
//!     [--wire responses|chat-completions] [--max-output-tokens N] [--timeout-ms N]
//! ```
//!
//! Layer (a) always runs and needs no model: per probe, is the labelled
//! referent in the `recent_turns` item that the real request builder would
//! send? `--generate` adds layer (b): the request goes to an OpenAI-compatible
//! endpoint (default: the local llama-server) and the reply is recorded.
//! `--regenerate` produces the preceding performer turns with that model in
//! feed order; `--performer-turns` replays recorded ones (JSON lines of
//! `{at_ms, kind, text}`, from a local session record, never committed).
//!
//! Authentication follows the app: `AIVTUBER_OPENAI_AUTH=unauthenticated-loopback`
//! for a local server, or `AIVTUBER_OPENAI_API_KEY`. Output is one JSON line per
//! probe, written outside any git checkout; replies are never committed.

#![forbid(unsafe_code)]

use aivtuber_adapters::{
    OpenAiResponsesAdapter, OpenAiResponsesConfig, ThinkingAuthentication, ThinkingWire,
};
use aivtuber_app::persona::{self, PersonaLoad};
use aivtuber_app::recall_probe::{
    Feed, ProbeManifest, ProbeRun, ReplySource, parse_performer_turns, run, summarize,
};
use aivtuber_domain::ThinkingRequest;
use std::error::Error;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:18080/v1/responses";
const DEFAULT_MODEL: &str = "gemma-4-e4b-it-qat";
/// The local profile's reply budget.
const DEFAULT_MAX_OUTPUT_TOKENS: u64 = 96;
const MAX_INPUT_BYTES: u64 = 512 * 1024;

#[derive(Default)]
struct Args {
    feed: Option<PathBuf>,
    probes: Option<PathBuf>,
    out: Option<PathBuf>,
    performer_turns: Option<PathBuf>,
    persona_file: Option<PathBuf>,
    generate: bool,
    regenerate: bool,
    endpoint: Option<String>,
    model: Option<String>,
    wire: Option<String>,
    max_output_tokens: Option<u64>,
    timeout_ms: Option<u64>,
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<Args, Box<dyn Error>> {
    let mut parsed = Args::default();
    let mut args = args;
    while let Some(flag) = args.next() {
        let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} needs a value"));
        match flag.as_str() {
            "--feed" => parsed.feed = Some(value("--feed")?.into()),
            "--probes" => parsed.probes = Some(value("--probes")?.into()),
            "--out" => parsed.out = Some(value("--out")?.into()),
            "--performer-turns" => {
                parsed.performer_turns = Some(value("--performer-turns")?.into())
            }
            "--persona-file" => parsed.persona_file = Some(value("--persona-file")?.into()),
            "--generate" => parsed.generate = true,
            "--regenerate" => parsed.regenerate = true,
            "--llama-url" => parsed.endpoint = Some(value("--llama-url")?),
            "--model" => parsed.model = Some(value("--model")?),
            "--wire" => parsed.wire = Some(value("--wire")?),
            "--max-output-tokens" => {
                parsed.max_output_tokens = Some(value("--max-output-tokens")?.parse()?)
            }
            "--timeout-ms" => parsed.timeout_ms = Some(value("--timeout-ms")?.parse()?),
            other => return Err(format!("unknown argument {other:?}").into()),
        }
    }
    if parsed.regenerate && parsed.performer_turns.is_some() {
        return Err("--regenerate and --performer-turns are alternatives".into());
    }
    if parsed.regenerate && !parsed.generate {
        return Err("--regenerate needs --generate".into());
    }
    Ok(parsed)
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(|error| format!("{}: {error}", path.display()))?
        .take(MAX_INPUT_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_INPUT_BYTES {
        return Err(format!("{} is larger than {MAX_INPUT_BYTES} bytes", path.display()).into());
    }
    Ok(bytes)
}

/// Replies and rendered context are model output and viewer-adjacent text:
/// they must not land in a checkout where they could be committed.
fn refuse_inside_repository(out: &Path) -> Result<(), Box<dyn Error>> {
    let absolute = std::path::absolute(out)?;
    for ancestor in absolute.ancestors().skip(1) {
        if ancestor.join(".git").exists() {
            return Err(format!(
                "{} is inside a git checkout ({}); write the output elsewhere",
                out.display(),
                ancestor.display()
            )
            .into());
        }
    }
    Ok(())
}

struct Endpoint(OpenAiResponsesAdapter);

impl ReplySource for Endpoint {
    fn reply(&mut self, request: &ThinkingRequest) -> Result<String, String> {
        self.0
            .generate_sync(request)
            .map(|reply| reply.text)
            .map_err(|error| error.to_string())
    }
}

fn adapter(args: &Args) -> Result<OpenAiResponsesAdapter, Box<dyn Error>> {
    let mut config = OpenAiResponsesConfig {
        endpoint: args
            .endpoint
            .clone()
            .unwrap_or_else(|| DEFAULT_ENDPOINT.to_owned()),
        model_alias: args
            .model
            .clone()
            .unwrap_or_else(|| DEFAULT_MODEL.to_owned()),
        max_output_tokens: args.max_output_tokens.unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS),
        ..OpenAiResponsesConfig::default()
    };
    if let Some(ms) = args.timeout_ms {
        config.timeout = Duration::from_millis(ms);
    }
    if let Some(wire) = &args.wire {
        config.wire = ThinkingWire::parse(wire).ok_or_else(|| {
            format!("--wire must be responses or chat-completions (got {wire:?})")
        })?;
    }
    let authentication = ThinkingAuthentication::from_policy(
        std::env::var("AIVTUBER_OPENAI_AUTH").ok().as_deref(),
        std::env::var("AIVTUBER_OPENAI_API_KEY").ok(),
    )?;
    Ok(OpenAiResponsesAdapter::with_authentication(
        config,
        authentication,
    )?)
}

fn real_main() -> Result<(), Box<dyn Error>> {
    let args = parse_args(std::env::args().skip(1))?;
    let (Some(feed), Some(probes), Some(out)) = (&args.feed, &args.probes, &args.out) else {
        return Err("--feed, --probes and --out are required (see the module docs)".into());
    };
    refuse_inside_repository(out)?;
    let feed = Feed::parse(&read_bounded(feed)?)?;
    let manifest = ProbeManifest::parse(&read_bounded(probes)?)?;
    let turns = match &args.performer_turns {
        Some(path) => parse_performer_turns(&read_bounded(path)?)?,
        None => Vec::new(),
    };
    let persona = match &args.persona_file {
        Some(path) => match persona::load_persona_file(path) {
            PersonaLoad::Loaded(sheet) => Some(sheet),
            _ => return Err(format!("{}: not a usable persona sheet", path.display()).into()),
        },
        None => None,
    };
    let mut endpoint = if args.generate {
        Some(Endpoint(adapter(&args)?))
    } else {
        None
    };
    eprintln!("probe status: {}", manifest.status);
    let records = run(ProbeRun {
        feed: &feed,
        manifest: &manifest,
        turns: &turns,
        persona: persona.as_ref(),
        source: endpoint
            .as_mut()
            .map(|source| source as &mut dyn ReplySource),
        regenerate: args.regenerate,
    })?;
    let mut file = fs::File::create(out)?;
    for record in &records {
        writeln!(file, "{}", serde_json::to_string(record)?)?;
    }
    eprintln!("{}", summarize(&records));
    let failed = records
        .iter()
        .filter(|record| record.error.is_some())
        .count();
    eprintln!(
        "{} probes written to {} ({} with errors)",
        records.len(),
        out.display(),
        failed
    );
    Ok(())
}

fn main() -> ExitCode {
    match real_main() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("recall-probe-sample: {error}");
            ExitCode::FAILURE
        }
    }
}
