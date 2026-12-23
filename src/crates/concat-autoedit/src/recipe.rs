//! House styles: the shape of a cut, written down once and reused.
//!
//! A brief says what this one cut is for. A recipe says how every cut in this
//! house is made - how long a shot runs, which transitions are allowed, where
//! subtitles sit, how far colour may go. They answer different questions and
//! are kept apart for that reason: "make it 60 seconds" is a request, "shots
//! run two and a half to four seconds" is a standing rule.
//!
//! Recipes are data, not code. Three ship with the editor as placeholders;
//! a house that wants its own writes a JSON file with the same keys.
//!
//! Nothing here reads the disk. [`Recipe::from_json`] takes the text and
//! [`BUILTIN`] holds the three that ship, so a caller that wants files owns
//! the reading and the recipe stays testable without one.

use serde::{Deserialize, Serialize};

/// How long a shot may run, in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Span {
    pub min: f64,
    pub max: f64,
}

/// How transitions are chosen.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Transitions {
    /// What joins two shots of the same scene.
    #[serde(default)]
    pub default: String,
    /// What joins two different scenes, when the recipe names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_scene_change: Option<String>,
    /// Named effects this house does not use.
    #[serde(default)]
    pub avoid: Vec<String>,
}

/// Where subtitles sit and how they are cut into lines.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Subtitles {
    /// Height as a fraction of the frame, the same unit the editor's text
    /// styles use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_size: Option<f64>,
    /// Characters per line before wrapping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_chars_per_line: Option<u32>,
}

/// How far colour may be pushed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Colour {
    /// The look, in the recipe author's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// `0.0` untouched, `1.0` as far as the preset goes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strength: Option<f64>,
}

impl Transitions {
    /// Resolve one house-style phrase into the `(transitionId, duration)` that
    /// `addTransitionClip` expects. `None` means a hard cut, or a phrase this
    /// build cannot map - never guess a package from unknown words.
    pub fn resolve(text: &str) -> Option<(String, f64)> {
        let lower = text.to_ascii_lowercase();
        let id = if lower.contains("dissolve") || lower.contains("fade") {
            "concat.dissolve"
        } else if lower.contains("push") || lower.contains("pull") {
            "concat.push"
        } else if lower.contains("slide") {
            "concat.slide"
        } else if lower.contains("wipe") {
            "concat.linear-wipe"
        } else if lower.contains("blur") {
            "concat.blur-dissolve"
        } else if lower.contains("zoom") {
            "concat.zoom-transition"
        } else if lower.contains("spin") || lower.contains("rotate") {
            "concat.spin"
        } else if lower.contains("glitch") {
            "concat.glitch-transition"
        } else {
            return None;
        };
        let duration = seconds_in(&lower).unwrap_or(0.3).clamp(0.1, 3.0);
        Some((id.to_owned(), duration))
    }
}

/// First explicit seconds figure in a phrase ("a 0.3 s dissolve",
/// "0.5-second push"), or the first bare number when no unit is written.
fn seconds_in(lower: &str) -> Option<f64> {
    let bytes = lower.as_bytes();
    let mut i = 0;
    let mut bare = None;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() || bytes[i] == b'.' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            if let Ok(value) = lower[start..i].parse::<f64>() {
                if lower[i..].trim_start().starts_with('s') {
                    return Some(value);
                }
                bare.get_or_insert(value);
            }
        } else {
            i += 1;
        }
    }
    bare
}

/// One house style.
///
/// Every field is optional except the name: a recipe that only says "shots
/// run two to four seconds" is a real recipe, and the rest of the cut falls
/// back to what the brief asked for.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Recipe {
    /// Stable key, used to pick this recipe.
    pub name: String,
    /// What a person sees in a menu.
    #[serde(default)]
    pub title: String,
    /// The feel, in a sentence.
    #[serde(default)]
    pub tone: String,
    /// A standing answer to "how long should this be", when the brief is
    /// silent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_seconds: Option<f64>,
    /// How long one shot may run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shot: Option<Span>,
    #[serde(default)]
    pub transitions: Transitions,
    #[serde(default)]
    pub subtitles: Subtitles,
    #[serde(default)]
    pub colour: Colour,
    /// What the house does about music.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub music: Option<String>,
    /// Things this house does not do, in its own words.
    #[serde(default)]
    pub avoid: Vec<String>,
}

/// The three that ship, as the JSON they are.
pub const BUILTIN: [&str; 3] = [
    include_str!("../recipes/clean-expert.json"),
    include_str!("../recipes/cinematic-vlog.json"),
    include_str!("../recipes/energetic-vlog.json"),
];

impl Recipe {
    /// Reads one recipe from JSON.
    pub fn from_json(text: &str) -> Result<Recipe, serde_json::Error> {
        serde_json::from_str(text)
    }

    /// The three that ship, in menu order.
    ///
    /// A built-in that does not parse is a build-time mistake, not a runtime
    /// one: the text is compiled in, so the parse either succeeds or the
    /// tests fail before anything ships.
    pub fn builtin() -> Vec<Recipe> {
        BUILTIN
            .iter()
            .filter_map(|text| Recipe::from_json(text).ok())
            .collect()
    }

    /// This recipe as the lines a model reads.
    ///
    /// Written as constraints rather than as advice, and only the parts the
    /// recipe actually states: an empty field is left out instead of being
    /// filled with a default no one chose.
    pub fn render(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        let title = if self.title.is_empty() {
            self.name.as_str()
        } else {
            self.title.as_str()
        };
        if !self.tone.is_empty() {
            lines.push(format!("The house style is \"{title}\": {}.", self.tone));
        } else {
            lines.push(format!("The house style is \"{title}\"."));
        }
        if let Some(seconds) = self.target_seconds {
            lines.push(format!(
                "Unless the request says otherwise, aim for about {seconds} seconds."
            ));
        }
        if let Some(shot) = self.shot {
            lines.push(format!(
                "One shot runs between {} and {} seconds.",
                trim(shot.min),
                trim(shot.max)
            ));
        }
        if !self.transitions.default.is_empty() {
            let mut line = format!("Join shots with {}.", self.transitions.default);
            if let Some(change) = &self.transitions.on_scene_change {
                line.push_str(&format!(" Use {change} when the scene changes."));
            }
            lines.push(line);
        }
        if !self.transitions.avoid.is_empty() {
            lines.push(format!("Do not use {}.", self.transitions.avoid.join(", ")));
        }
        if let Some(size) = self.subtitles.font_size {
            lines.push(format!(
                "Subtitles are set at {} of the frame height.",
                trim(size)
            ));
        }
        if let Some(chars) = self.subtitles.max_chars_per_line {
            lines.push(format!("A subtitle line holds at most {chars} characters."));
        }
        if let Some(preset) = &self.colour.preset {
            match self.colour.strength {
                Some(strength) => lines.push(format!(
                    "Colour stays {preset}, no further than {}.",
                    trim(strength)
                )),
                None => lines.push(format!("Colour stays {preset}.")),
            }
        }
        if let Some(music) = &self.music {
            lines.push(format!("Music: {music}."));
        }
        for rule in &self.avoid {
            lines.push(format!("Never {rule}."));
        }
        lines.join("\n")
    }
}

/// A number without a trailing `.0`, so a rendered line reads "2.5" not
/// "2.5000000000000004" and "3" not "3.0".
fn trim(value: f64) -> String {
    let text = format!("{value:.2}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    text.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_three_that_ship_all_parse() {
        let all = Recipe::builtin();
        assert_eq!(all.len(), 3, "one did not parse");
        let names: Vec<&str> = all.iter().map(|one| one.name.as_str()).collect();
        assert!(names.contains(&"clean-expert"));
        assert!(names.contains(&"cinematic-vlog"));
        assert!(names.contains(&"energetic-vlog"));
    }

    #[test]
    fn a_recipe_renders_only_what_it_states() {
        let bare = Recipe {
            name: "bare".into(),
            ..Recipe::default()
        };
        let text = bare.render();
        assert_eq!(text, "The house style is \"bare\".");
        assert!(!text.contains("Shot"), "nothing said about shots");
        assert!(!text.contains("Music"), "nothing said about music");
    }

    #[test]
    fn a_full_recipe_renders_every_constraint() {
        let one = Recipe::from_json(
            r#"{
              "name": "x", "title": "Tight", "tone": "brisk",
              "target_seconds": 60, "shot": {"min": 1.5, "max": 3.0},
              "transitions": {"default": "cuts", "on_scene_change": "a 0.3 s dissolve",
                              "avoid": ["glitch", "zoom-blur"]},
              "subtitles": {"font_size": 0.062, "max_chars_per_line": 12},
              "colour": {"preset": "neutral", "strength": 0.2},
              "music": "only when licensed",
              "avoid": ["repeat a shot to fill time"]
            }"#,
        )
        .expect("parses");

        let text = one.render();
        for expected in [
            "\"Tight\": brisk",
            "about 60 seconds",
            "between 1.5 and 3 seconds",
            "Join shots with cuts",
            "a 0.3 s dissolve when the scene changes",
            "Do not use glitch, zoom-blur",
            "0.06 of the frame height",
            "at most 12 characters",
            "Colour stays neutral, no further than 0.2",
            "Music: only when licensed",
            "Never repeat a shot to fill time",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        }
    }

    #[test]
    fn a_number_does_not_render_as_a_float_artefact() {
        assert_eq!(trim(2.5), "2.5");
        assert_eq!(trim(3.0), "3");
        assert_eq!(trim(0.0625), "0.06");
    }

    #[test]
    fn builtin_scene_changes_resolve_to_transition_commands() {
        let expected = [
            ("clean-expert", "concat.dissolve", 0.3),
            ("cinematic-vlog", "concat.dissolve", 0.6),
            ("energetic-vlog", "concat.dissolve", 0.2),
        ];
        for (name, id, duration) in expected {
            let recipe = Recipe::builtin()
                .into_iter()
                .find(|one| one.name == name)
                .expect("builtin recipe");
            assert_eq!(Transitions::resolve(&recipe.transitions.default), None);
            let change = recipe.transitions.on_scene_change.as_deref().unwrap();
            assert_eq!(
                Transitions::resolve(change),
                Some((id.to_owned(), duration)),
                "recipe {name} phrase {change:?}"
            );
        }
    }

    #[test]
    fn transition_phrases_map_to_packages_and_clamp_duration() {
        assert_eq!(
            Transitions::resolve("a 0.5-second push"),
            Some(("concat.push".into(), 0.5))
        );
        assert_eq!(
            Transitions::resolve("0.02s glitch"),
            Some(("concat.glitch-transition".into(), 0.1))
        );
        assert_eq!(
            Transitions::resolve("9 s wipe"),
            Some(("concat.linear-wipe".into(), 3.0))
        );
        assert_eq!(Transitions::resolve("cuts"), None);
        assert_eq!(Transitions::resolve("a mysterious whatever"), None);
    }
}
