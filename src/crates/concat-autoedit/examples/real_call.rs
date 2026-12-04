// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! One real model call through whatever OpenAI-compatible gateway the host
//! configures, with the three 5.3 artifacts written to disk.
//!
//! The engine already speaks the OpenAI shape to every gateway that copies
//! it - DeepSeek, Moonshot, Qwen, SiliconFlow, Ollama, LM Studio, and most
//! company relays. Only `base`, `model` and the key change; none of that is
//! hard-coded here. The key is read from the environment and never written.
//!
//! ```text
//! set AGENT_BASE=https://your-relay.example.com/v1
//! set AGENT_MODEL=your-model
//! set AGENT_KEY_ENV=OPENAI_API_KEY
//! set OPENAI_API_KEY=sk-...
//! cargo run -p concat-autoedit --example real_call -- <output folder>
//! ```
//!
//! What lands in <output folder>:
//!   call-prompt.txt    the exact text sent (director::prompt output)
//!   call-reply.txt     the raw reply, verbatim, SSE deltas reassembled
//!   candidates.json    director::parse of that reply
//!   verdict.txt        check + adopt result on a scratch copy
//!   call-meta.json     base/model/key-env name/lengths - never the key itself

use concat_agent::{Endpoint, Message, chat};
use concat_autoedit::director::{self, Brief, ParseError};
use concat_autoedit::preview::Attempt;
use concat_autoedit::{Verdict, adopt, check};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

const MANIFEST: &str = include_str!("../../concat-project/tests/fixtures/minimal-project.json");

fn main() {
    let out = match std::env::args().nth(1) {
        Some(p) => PathBuf::from(p),
        None => {
            eprintln!("usage: real_call <output folder>");
            std::process::exit(2);
        }
    };
    if let Err(e) = std::fs::create_dir_all(&out) {
        eprintln!("mkdir: {e}");
        std::process::exit(1);
    }

    let base = std::env::var("AGENT_BASE").unwrap_or_else(|_| {
        eprintln!("AGENT_BASE is not set - point it at the gateway's /v1");
        std::process::exit(2);
    });
    let model = std::env::var("AGENT_MODEL").unwrap_or_else(|_| {
        eprintln!("AGENT_MODEL is not set");
        std::process::exit(2);
    });
    let key_env = std::env::var("AGENT_KEY_ENV").unwrap_or_else(|_| "OPENAI_API_KEY".into());

    let mut endpoint = Endpoint::openai("");
    endpoint.name = "relay".into();
    endpoint.base = base.trim_end_matches('/').to_owned();
    endpoint.model = model.clone();
    endpoint.key_env = Some(key_env.clone());
    endpoint.key = std::env::var(&key_env).unwrap_or_default();
    endpoint.flavour = concat_agent::Flavour::OpenAi;

    // A real project document, with real ids (c1/c2/c3, m1/m2). A model that
    // invents an id names something this document does not hold - check()
    // catches that as an inert command rather than an Err.
    let work = std::env::temp_dir().join(format!("real-call-{}", std::process::id()));
    if let Err(e) = std::fs::create_dir_all(&work) {
        eprintln!("scratch: {e}");
        std::process::exit(1);
    }
    let project_file = work.join("concat.json");
    if let Err(e) = std::fs::write(&project_file, MANIFEST) {
        eprintln!("write project: {e}");
        std::process::exit(1);
    }
    let timeline = match concat_autoedit::timeline_of(&work) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("timeline: {e}");
            std::process::exit(1);
        }
    };

    // Brief can be overridden from the environment so one build can exercise
    // a real gateway against different goals without recompiling. Defaults to
    // the original 15s teaser brief when unset.
    let goal = std::env::var("AGENT_GOAL").unwrap_or_else(|_| {
        "Open on the strongest frame and cut to a 15 second teaser.".to_owned()
    });
    let target_seconds = Some(
        std::env::var("AGENT_TARGET_SECONDS")
            .ok()
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(15.0),
    );
    let brief = Brief {
        goal,
        target_seconds,
        ..Brief::default()
    };
    let prompt_text = director::prompt(&brief, &timeline);
    write(&out.join("call-prompt.txt"), &prompt_text);

    // The raw reply is collected delta by delta, exactly as it arrived.
    let mut raw = String::new();
    let messages = vec![Message::user(prompt_text.clone())];
    let call = chat(&endpoint, &messages, &mut |delta: &str| raw.push_str(delta));
    write(&out.join("call-reply.txt"), &raw);

    let reply = match call {
        Ok(r) => r,
        Err(e) => {
            // Still write a meta file so a failed transport is auditable.
            meta(&out, &endpoint, &key_env, "transport error", &e.to_string());
            eprintln!("call failed: {e}");
            std::process::exit(1);
        }
    };

    let candidates = match director::parse(&reply) {
        Ok(c) => c,
        Err(ParseError::Blocked(why)) => {
            // A model honestly reporting missing material is a valid answer.
            meta(&out, &endpoint, &key_env, "BLOCKED", &why);
            println!("BLOCKED: {why}");
            return;
        }
        Err(e) => {
            meta(&out, &endpoint, &key_env, "parse error", &e.to_string());
            eprintln!("parse failed: {e}");
            std::process::exit(1);
        }
    };
    let json = serde_json::to_string_pretty(&candidates).unwrap_or_default();
    write(&out.join("candidates.json"), &json);

    // Check + adopt on a scratch copy: no candidate is judged by "no error".
    let mut verdict = String::new();
    let mut clean = 0usize;
    let mut problem = 0usize;
    for c in &candidates {
        let _ = writeln!(verdict, "candidate {} - {}", c.id, c.title);
        match check(&work, c) {
            Ok(Verdict::Clean(attempt)) => {
                clean += 1;
                describe(&mut verdict, &attempt, "clean");
                match adopt(&work, c) {
                    Ok(Some(diff)) => {
                        let _ = writeln!(verdict, "  adopted: {}", diff.changed);
                    }
                    Ok(None) => {
                        let _ = writeln!(verdict, "  adopt: no clean candidate to write");
                    }
                    Err(e) => {
                        problem += 1;
                        let _ = writeln!(verdict, "  adopt failed: {e}");
                    }
                }
            }
            Ok(Verdict::Inert(attempt)) => {
                problem += 1;
                describe(&mut verdict, &attempt, "inert - every command did nothing");
            }
            Ok(Verdict::Rejected(r)) => {
                problem += 1;
                let _ = writeln!(
                    verdict,
                    "  rejected at {:?}: {}",
                    r.command, r.why
                );
            }
            Err(e) => {
                problem += 1;
                let _ = writeln!(verdict, "  could not be tried: {e}");
            }
        }
    }
    let _ = writeln!(verdict, "{clean} clean, {problem} with a problem");
    write(&out.join("verdict.txt"), &verdict);

    meta(
        &out,
        &endpoint,
        &key_env,
        "ok",
        &format!("{} candidates", candidates.len()),
    );
    println!("{} candidates: {clean} clean, {problem} with a problem", candidates.len());
}

fn describe(into: &mut String, a: &Attempt, label: &str) {
    let idle = a.applied.iter().filter(|x| !**x).count();
    let _ = writeln!(
        into,
        "  {label}: {} commands, {} changed, {} inert",
        a.applied.len(),
        a.applied.len() - idle,
        idle
    );
    for n in a.diff.notes.iter().take(8) {
        let _ = writeln!(into, "    {n}");
    }
}

fn write(path: &Path, text: &str) {
    if let Err(e) = std::fs::write(path, text) {
        eprintln!("write {}: {e}", path.display());
    }
}

fn meta(out: &Path, endpoint: &Endpoint, key_env: &str, status: &str, detail: &str) {
    let key = endpoint.resolve_key();
    let v = serde_json::json!({
        "base": endpoint.base,
        "model": endpoint.model,
        "flavour": format!("{:?}", endpoint.flavour),
        "key_env": key_env,
        "key_len": key.len(),
        "key_tail": if key.len() >= 4 { &key[key.len()-4..] } else { "" },
        "status": status,
        "detail": detail,
    });
    write(
        &out.join("call-meta.json"),
        &serde_json::to_string_pretty(&v).unwrap_or_default(),
    );
}
