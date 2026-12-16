//! Takes candidates that came to something, and writes them into a project.
//!
//! The other half of `check`: that one says what a candidate would come to,
//! this one lands the ones that are clean. Both go through
//! `concat_autoedit::check`, so the question answered before a write is the
//! same one asked in the preview - a command naming an id the project does
//! not hold is a success that changes nothing, and a proposer that never
//! asks is a proposer that writes that nothing into a project.
//!
//! Only clean candidates are written. A candidate that is inert or refused is
//! reported and skipped; the exit code is a failure when anything was skipped.
//!
//! # Ids that do not exist yet
//!
//! `addMedia` mints an "m" id and `addClip` mints a "c" id, and neither takes
//! one from the caller. So "import this file, then cut a clip from it" cannot
//! be one batch: the second command would name a media id nobody knows, and a
//! command naming an unknown id succeeds and changes nothing.
//!
//! A candidate says what it means with a placeholder instead:
//!
//! ```json
//! [
//!   {"op": "addMedia", "item": { ... }, "as": "sticker"},
//!   {"op": "addClip", "mediaId": "@sticker", "trackId": "@emptyTrack", "start": 0},
//!   {"op": "setClipTransform", "clipId": "@created", "scale": 0.22}
//! ]
//! ```
//!
//! | Placeholder | Stands for |
//! |---|---|
//! | `@name` | the id minted by the command that carried `"as": "name"` |
//! | `@created` | the id minted by the command just before |
//! | `@emptyTrack` | the first lane with nothing on it, from the bottom |
//! | `@overlayTrack` | the same, from the top - for a sticker or a title |
//! | `@firstMedia` | the first media item in the bin |
//! | `@firstClip` | the first clip on the first timeline |
//!
//! A candidate that uses one is landed one command at a time: the project is
//! read back after each write and the next placeholder filled from what
//! actually appeared. A candidate that uses none is landed in one batch, as
//! before - the slower path is only taken when the document asks for it.
//!
//! A stepped candidate that fails part way stops there. What was already
//! written stays: each step is its own undo entry, so it can be taken back.
//!
//! ```text
//! cargo run -p concat-autoedit --example apply -- <project folder> <candidates.json>
//! ```

use concat_autoedit::{Candidate, Verdict, adopt, check};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;

/// The document a save would write, which is also what a read-back reads.
const MANIFEST: &str = "concat.json";

/// What the project holds right now: the ids a placeholder can be filled
/// from, and the first lane with room.
struct Snapshot {
    media: Vec<String>,
    clips: Vec<String>,
    /// The first lane with room, counted from the bottom: a picture belongs
    /// under everything that is drawn over it.
    empty_track: Option<String>,
    /// The first lane with room, counted from the top: a sticker or a title
    /// belongs over the picture, and a lane under it would be hidden.
    overlay_track: Option<String>,
}

fn snapshot(project: &Path) -> Option<Snapshot> {
    let text = std::fs::read_to_string(project.join(MANIFEST)).ok()?;
    let doc: Value = serde_json::from_str(&text).ok()?;
    let media = doc
        .get("media")?
        .as_array()?
        .iter()
        .filter_map(|one| one.get("id")?.as_str().map(str::to_owned))
        .collect();
    let timeline = doc.get("timelines")?.as_array()?.first()?;
    let clips: Vec<String> = timeline
        .get("clips")?
        .as_array()?
        .iter()
        .filter_map(|one| one.get("id")?.as_str().map(str::to_owned))
        .collect();
    // Lanes are searched from the top down: a sticker or a title belongs
    // above the picture, and the lane under it would be hidden by the video.
    let taken: Vec<&str> = timeline
        .get("clips")?
        .as_array()?
        .iter()
        .filter_map(|one| one.get("trackId")?.as_str())
        .collect();
    let lanes: Vec<&str> = timeline
        .get("tracks")?
        .as_array()?
        .iter()
        .filter_map(|one| one.get("id")?.as_str())
        .collect();
    let empty_track = lanes
        .iter()
        .find(|id| !taken.contains(*id))
        .map(|id| (*id).to_owned());
    let overlay_track = lanes
        .iter()
        .rev()
        .find(|id| !taken.contains(*id))
        .map(|id| (*id).to_owned());
    Some(Snapshot {
        media,
        clips,
        empty_track,
        overlay_track,
    })
}

/// Whether this value still carries a placeholder to fill.
fn wants_steps(value: &Value) -> bool {
    match value {
        Value::String(text) => text.starts_with('@'),
        Value::Array(items) => items.iter().any(wants_steps),
        Value::Object(map) => map.values().any(wants_steps),
        _ => false,
    }
}

/// Fills every placeholder in `value` it can, leaving the ones it cannot.
fn fill(value: &mut Value, vars: &BTreeMap<String, String>, snap: &Snapshot) {
    match value {
        Value::String(text) => {
            let Some(name) = text.strip_prefix('@') else {
                return;
            };
            let filled = match name {
                "emptyTrack" => snap.empty_track.clone(),
                "overlayTrack" => snap.overlay_track.clone(),
                "firstMedia" => snap.media.first().cloned(),
                "firstClip" => snap.clips.first().cloned(),
                other => vars.get(other).cloned(),
            };
            if let Some(id) = filled {
                *text = id;
            }
        }
        Value::Array(items) => {
            for one in items.iter_mut() {
                fill(one, vars, snap);
            }
        }
        Value::Object(map) => {
            for one in map.values_mut() {
                fill(one, vars, snap);
            }
        }
        _ => {}
    }
}

/// Lands one candidate in a single batch.
fn land_whole(project: &Path, one: &Candidate) -> Result<usize, String> {
    match check(project, one) {
        Ok(Verdict::Clean(attempt)) => {
            let notes = attempt.diff.notes.len();
            if notes == 0 {
                return Err("it reports clean but changed nothing to write".to_owned());
            }
            adopt(project, one)
                .map_err(|error| error.to_string())?
                .map(|_| notes)
                .ok_or_else(|| "it no longer applies to the project on disk".to_owned())
        }
        Ok(Verdict::Inert(attempt)) => {
            let idle: Vec<String> = attempt
                .applied
                .iter()
                .enumerate()
                .filter(|(_, applied)| !**applied)
                .map(|(index, _)| index.to_string())
                .collect();
            Err(format!(
                "every command did nothing (at {})",
                idle.join(", ")
            ))
        }
        Ok(Verdict::Rejected(rejection)) => Err(match rejection.command {
            Some(index) => format!("command {index} was refused: {}", rejection.why),
            None => rejection.why,
        }),
        Err(error) => Err(format!("could not be tried - {error}")),
    }
}

/// Lands one candidate a command at a time, filling placeholders from what the
/// project actually gained after each write.
fn land_in_steps(project: &Path, one: &Candidate, commands: &[Value]) -> Result<usize, String> {
    let mut vars: BTreeMap<String, String> = BTreeMap::new();
    let mut written = 0usize;

    for (index, command) in commands.iter().enumerate() {
        let mut command = command.clone();
        let before = snapshot(project).ok_or("the project could not be read")?;
        fill(&mut command, &vars, &before);
        if wants_steps(&command) {
            return Err(format!(
                "step {} still names an id nothing has minted: {command}",
                index + 1
            ));
        }
        let name = command.get("as").and_then(Value::as_str).map(str::to_owned);
        let step = Candidate {
            id: format!("{}-{}", one.id, index + 1),
            title: one.title.clone(),
            rationale: String::new(),
            commands: vec![serde_json::from_value(command).map_err(|error| error.to_string())?],
            audio_assets: Vec::new(),
            score: None,
        };

        match check(project, &step) {
            Ok(Verdict::Clean(attempt)) if !attempt.diff.notes.is_empty() => {
                adopt(project, &step).map_err(|error| error.to_string())?;
                written += attempt.diff.notes.len();
                let after =
                    snapshot(project).ok_or("the project could not be read after a step")?;
                let created = after
                    .clips
                    .iter()
                    .find(|id| !before.clips.contains(id))
                    .or_else(|| after.media.iter().find(|id| !before.media.contains(id)))
                    .cloned();
                match created {
                    Some(id) => {
                        println!("  step {}: wrote {id}", index + 1);
                        vars.insert("created".to_owned(), id.clone());
                        if let Some(name) = name {
                            vars.insert(name, id);
                        }
                    }
                    None => println!("  step {}: wrote, nothing new to name", index + 1),
                }
            }
            Ok(Verdict::Clean(_)) => {
                return Err(format!("step {} changed nothing to write", index + 1));
            }
            Ok(Verdict::Inert(_)) => {
                return Err(format!("step {} changed nothing", index + 1));
            }
            Ok(Verdict::Rejected(rejection)) => {
                return Err(format!("step {} was refused: {}", index + 1, rejection.why));
            }
            Err(error) => {
                return Err(format!("step {} could not be tried - {error}", index + 1));
            }
        }
    }
    Ok(written)
}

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
    let value: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("{candidates}: {error}");
            return ExitCode::FAILURE;
        }
    };
    // The raw values are kept beside the parsed candidates: `"as"` is not a
    // field of `Command`, so a trip through the typed form would drop it, and
    // it is the only place a name for a minted id is written.
    let (list, raws): (Vec<Candidate>, Vec<Value>) = match value {
        Value::Array(items) => match serde_json::from_value(Value::Array(items.clone())) {
            Ok(list) => (list, items),
            Err(error) => {
                eprintln!("{candidates}: {error}");
                return ExitCode::FAILURE;
            }
        },
        single => match serde_json::from_value(single.clone()) {
            Ok(one) => (vec![one], vec![single]),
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
    for (index, one) in list.iter().enumerate() {
        println!("candidate {} - {}", one.id, one.title);
        let commands: Vec<Value> = raws
            .get(index)
            .and_then(|raw| raw.get("commands"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let stepped = commands.iter().any(wants_steps);
        let outcome = if stepped {
            land_in_steps(project, one, &commands)
        } else {
            land_whole(project, one)
        };
        match outcome {
            Ok(notes) => {
                written += 1;
                println!("  written: {notes} change(s)");
            }
            Err(why) => {
                skipped += 1;
                println!("  skipped: {why}");
            }
        }
        println!();
    }

    println!(
        "{} candidate(s): {written} written, {skipped} skipped",
        list.len()
    );
    if skipped > 0 {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
