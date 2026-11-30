//! Takes candidates that came to something, and writes them into a project.
//!
//! The other half of `check`: that one says what a candidate would come to,
//! this one lands the ones that are clean. Both go through
//! `concat_autoedit::check`, so the question answered before a write is the
//! same one asked in the preview - a command naming an id the project does
//! not hold is a success that changes nothing, and a proposer that never
//! asks is a proposer that writes that nothing into a project.
//!
//! Only clean candidates are written, each one in full or not at all. A
//! candidate that is inert or refused is reported and skipped; the exit code
//! is a failure when anything was skipped.
//!
//! ```text
//! cargo run -p concat-autoedit --example apply -- <project folder> <candidates.json>
//! ```

use concat_autoedit::{Candidate, Verdict, adopt, check};
use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [project, candidates] = args.as_slice() else {
        eprintln!("usage: apply <project folder> <candidates.json>");
        return ExitCode::FAILURE;
    };
    let project = Path::new(project);

    let text = match std::fs::read_to_string(candidates) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("{candidates}: {error}");
            return ExitCode::FAILURE;
        }
    };
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("{candidates}: {error}");
            return ExitCode::FAILURE;
        }
    };
    let list: Vec<Candidate> = match value {
        serde_json::Value::Array(items) => match serde_json::from_value(serde_json::Value::Array(items)) {
            Ok(list) => list,
            Err(error) => {
                eprintln!("{candidates}: {error}");
                return ExitCode::FAILURE;
            }
        },
        single => match serde_json::from_value(single.clone()) {
            Ok(one) => vec![one],
            Err(error) => {
                eprintln!("{candidates}: {error}");
                return ExitCode::FAILURE;
            }
        },
    };
    if list.is_empty() {
        println!("{candidates} holds no candidates");
        return ExitCode::FAILURE;
    }

    let mut written = 0usize;
    let mut skipped = 0usize;
    for one in &list {
        println!("candidate {} - {}", one.id, one.title);
        match check(project, one) {
            Ok(Verdict::Clean(attempt)) => match attempt.diff.notes.len() {
                0 => {
                    skipped += 1;
                    println!("  skipped: it reports clean but changed nothing to write");
                }
                notes => match adopt(project, one) {
                    Ok(Some(_)) => {
                        written += 1;
                        println!("  written: {notes} change(s)");
                    }
                    Ok(None) => {
                        skipped += 1;
                        println!("  skipped: it no longer applies to the project on disk");
                    }
                    Err(error) => {
                        skipped += 1;
                        println!("  failed: {error}");
                    }
                },
            },
            Ok(Verdict::Inert(attempt)) => {
                skipped += 1;
                let idle: Vec<String> = attempt
                    .applied
                    .iter()
                    .enumerate()
                    .filter(|(_, applied)| !**applied)
                    .map(|(index, _)| index.to_string())
                    .collect();
                println!("  skipped: every command did nothing (at {})", idle.join(", "));
            }
            Ok(Verdict::Rejected(rejection)) => {
                skipped += 1;
                match rejection.command {
                    Some(index) => println!("  skipped: command {index} was refused: {}", rejection.why),
                    None => println!("  skipped: {}", rejection.why),
                }
            }
            Err(error) => {
                skipped += 1;
                println!("  skipped: could not be tried - {error}");
            }
        }
        println!();
    }

    println!("{} candidate(s): {written} written, {skipped} skipped", list.len());
    if skipped > 0 {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
