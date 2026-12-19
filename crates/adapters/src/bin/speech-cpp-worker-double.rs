//! Test double for speech.cpp's `speech worker MODEL` (JSON Lines, protocol 4).
//! It speaks a quiet tone (10 ms of 48 kHz audio per character, in two
//! chunks) and must never be used as a voice; it exists so the speech.cpp
//! backend's supervision and protocol handling can be tested with no model.
//!
//! Called as the backend calls the real program: `worker MODEL [--device D]
//! [--threads N]`. The behaviour is chosen by `--device`, which the backend
//! passes through unchanged:
//! * absent or `normal` serve.
//! * `fatal`            answer `fatal` and exit 1.
//! * `never-ready`      print nothing and wait.
//! * `old-protocol`     announce protocol 3.
//! * `slow`             take 5 s per synthesis, ended early by `cancel`.
//! * `deaf`             like `slow`, but ignore `cancel` (it still ends after 5 s).
//! * `hang`             never answer a synthesis but the anchor, and ignore `cancel`.
//! * `secrets`          answer every synthesis with an error whose code says
//!   whether any `AIVTUBER_*` variable or API key reached the worker.
//! * `garbage`          answer a synthesis with a line that is not JSON.
//! * `crash`            exit 3 on the second synthesis (the anchor is the first).
//! * `error`            answer every synthesis but the anchor with an error.
//!
//! Every line received is appended to `requests.jsonl` beside the first
//! `add_voice` path, so a test can check what the backend sent.

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const RATE: u32 = 48_000;

/// Running slow syntheses by id, with the flag a `cancel` sets.
type Cancels = Arc<Mutex<Vec<(String, Arc<AtomicBool>)>>>;

fn emit(out: &Mutex<std::io::Stdout>, value: &serde_json::Value) {
    let mut out = out.lock().expect("stdout");
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

fn tone(chars: usize) -> Vec<u8> {
    let count = chars.max(1) * (RATE as usize / 100);
    let mut bytes = Vec::with_capacity(count * 2);
    for i in 0..count {
        let value = (0.2 * (i as f32 * 0.05).sin() * 32767.0) as i16;
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn main() {
    use base64::Engine as _;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args
        .iter()
        .position(|a| a == "--device")
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_else(|| "normal".to_owned());
    if args.first().map(String::as_str) != Some("worker") || args.len() < 2 {
        eprintln!("speech-cpp-worker-double: expected `worker MODEL`");
        std::process::exit(2);
    }
    let out = Arc::new(Mutex::new(std::io::stdout()));
    eprintln!("speech-cpp-worker-double: loading {} ({mode})", args[1]);
    match mode.as_str() {
        "fatal" => {
            emit(
                &out,
                &serde_json::json!({"type":"fatal","error":{"code":"model_file","option":null,"message":"no such model"}}),
            );
            std::process::exit(1);
        }
        "never-ready" => loop {
            std::thread::sleep(Duration::from_secs(60));
        },
        _ => {}
    }
    let protocol = if mode == "old-protocol" { 3 } else { 4 };
    emit(
        &out,
        &serde_json::json!({"type":"ready","protocol":protocol,"version":"0.0.0-double","defaults":{},
            "model":{"name":"double","task":"synthesis","sample_rate":RATE,"voices":[]}}),
    );
    let mut log: Option<PathBuf> = None;
    let mut pending: Vec<String> = Vec::new();
    let mut syntheses = 0_u32;
    let cancels: Cancels = Arc::default();
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { return };
        match &log {
            Some(path) => {
                if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(path) {
                    let _ = writeln!(file, "{line}");
                }
            }
            None => pending.push(line.clone()),
        }
        let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
            emit(
                &out,
                &serde_json::json!({"type":"error","error":{"code":"invalid_argument","option":null,"message":"not JSON"}}),
            );
            continue;
        };
        let id = request["id"].as_str().unwrap_or("").to_owned();
        match request["type"].as_str().unwrap_or("") {
            "add_voice" => {
                let path = PathBuf::from(request["path"].as_str().unwrap_or(""));
                let valid = std::fs::read(&path)
                    .map(|bytes| bytes.starts_with(b"RIFF"))
                    .unwrap_or(false);
                if log.is_none()
                    && let Some(dir) = path.parent()
                {
                    let file = dir.join("requests.jsonl");
                    let _ = std::fs::write(&file, pending.join("\n") + "\n");
                    log = Some(file);
                }
                if valid {
                    emit(&out, &serde_json::json!({"type":"end","id":id}));
                } else {
                    emit(
                        &out,
                        &serde_json::json!({"type":"error","id":id,"error":{"code":"io","option":"path","message":"cannot read"}}),
                    );
                }
            }
            "cancel" => {
                let list = cancels.lock().expect("cancels");
                if let Some((_, flag)) = list.iter().find(|(c, _)| *c == id) {
                    flag.store(true, Ordering::SeqCst);
                }
            }
            "synthesize" => {
                syntheses += 1;
                let chars = request["text"].as_str().unwrap_or("").chars().count();
                let anchor = request["voice"] == "none";
                if mode == "crash" && syntheses >= 2 {
                    std::process::exit(3);
                }
                if mode == "garbage" && !anchor {
                    let mut o = out.lock().expect("stdout");
                    let _ = writeln!(o, "loading weights 42%");
                    let _ = o.flush();
                    continue;
                }
                if mode == "hang" && !anchor {
                    continue;
                }
                if mode == "secrets" && !anchor {
                    let leaked = std::env::vars().any(|(k, _)| {
                        k.starts_with("AIVTUBER_")
                            || matches!(
                                k.as_str(),
                                "OPENROUTER_API_KEY" | "AIVIS_API" | "YOUTUBE_API_KEY"
                            )
                    });
                    let code = if leaked { "env_leaked" } else { "env_clean" };
                    emit(
                        &out,
                        &serde_json::json!({"type":"error","id":id,"error":{"code":code,"option":null,"message":""}}),
                    );
                    continue;
                }
                if mode == "error" && !anchor {
                    emit(
                        &out,
                        &serde_json::json!({"type":"error","id":id,"error":{"code":"out_of_range","option":"text","message":"テキストが長すぎます"}}),
                    );
                    continue;
                }
                let slow = (mode == "slow" || mode == "deaf") && !anchor;
                let flag = Arc::new(AtomicBool::new(false));
                if slow && mode == "slow" {
                    cancels
                        .lock()
                        .expect("cancels")
                        .push((id.clone(), flag.clone()));
                }
                let out = out.clone();
                let seed = request["seed"].clone();
                // Answered on a thread so `cancel` lines are read meanwhile.
                std::thread::spawn(move || {
                    if slow {
                        let until = Instant::now() + Duration::from_secs(5);
                        while Instant::now() < until {
                            if flag.load(Ordering::SeqCst) {
                                emit(&out, &serde_json::json!({"type":"cancelled","id":id}));
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }
                    let pcm = tone(chars);
                    let half = (pcm.len() / 4) * 2;
                    let engine = base64::engine::general_purpose::STANDARD;
                    for (seq, part) in [&pcm[..half], &pcm[half..]].into_iter().enumerate() {
                        emit(
                            &out,
                            &serde_json::json!({"type":"chunk","id":id,"seq":seq,"pcm":engine.encode(part)}),
                        );
                    }
                    emit(
                        &out,
                        &serde_json::json!({"type":"end","id":id,"seed":seed,"samples":pcm.len()/2,"stop":"complete"}),
                    );
                });
            }
            _ => emit(
                &out,
                &serde_json::json!({"type":"error","id":id,"error":{"code":"unsupported","option":"type","message":"unsupported"}}),
            ),
        }
    }
}
