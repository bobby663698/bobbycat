// SPDX-License-Identifier: AGPL-3.0-or-later

use concat_project::model::{AppliedFilter, Clip, Timeline};

const CONTROLS: [(&str, &str, [f64; 3]); 4] = [
    ("concat.denoise", "strength", [20.0, 35.0, 45.0]),
    ("concat.equalizer", "gain", [0.0, 1.5, 2.0]),
    ("concat.compressor", "ratio", [1.5, 2.5, 3.0]),
    ("concat.loudness", "target", [-23.0; 3]),
];

fn enabled_processor(link: &AppliedFilter) -> bool {
    link.enabled && CONTROLS.iter().any(|(id, _, _)| link.id == *id)
}

pub(super) fn active(chain: &[AppliedFilter]) -> bool {
    chain.iter().any(enabled_processor)
}

pub(super) fn muted(timeline: &Timeline, clip: &Clip) -> bool {
    clip.muted == Some(true) || timeline.track(&clip.track_id).is_none_or(|track| track.muted)
}

pub(super) fn bypass(chain: &mut [AppliedFilter]) -> bool {
    let mut changed = false;
    for link in chain {
        if enabled_processor(link) {
            link.enabled = false;
            changed = true;
        }
    }
    changed
}

pub(super) fn append(chain: &mut Vec<AppliedFilter>, index: i32) -> bool {
    if !(0..3).contains(&index) {
        return false;
    }
    // A first application fills gaps around manual processing. When switching
    // profiles, move the stock knobs but leave custom values and keys alone.
    let complete = CONTROLS
        .iter()
        .all(|(id, _, _)| chain.iter().any(|link| link.id == *id));
    let resume = complete && !active(chain);
    let mut changed = false;
    for (id, parameter, values) in CONTROLS {
        let value = values[index as usize];
        if let Some(link) = chain.iter_mut().find(|link| link.id == id) {
            if resume {
                link.enabled = true;
                changed = true;
            }
            if complete
                && !link.is_keyed(parameter)
                && let Some(current) = link.params.get_mut(parameter)
                && values.contains(current)
                && *current != value
            {
                *current = value;
                changed = true;
            }
        } else {
            let mut link = AppliedFilter::new(id);
            link.params.insert(parameter.into(), value);
            chain.push(link);
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audition_checks_clip_and_track_mutes_and_ignores_unrelated_effects() {
        use concat_project::model::{ClipKind, Track};

        let mut timeline = Timeline::default();
        timeline.tracks.push(Track {
            id: "voice".into(),
            ..Track::default()
        });
        let mut clip = Clip::blank("c", "voice", ClipKind::Audio, "voice", 0.0, 3.0);
        assert!(!muted(&timeline, &clip));
        clip.muted = Some(true);
        assert!(muted(&timeline, &clip));
        clip.muted = Some(false);
        timeline.tracks[0].muted = true;
        assert!(muted(&timeline, &clip));

        clip.filters.push(AppliedFilter::new("concat.echo"));
        assert!(!active(&clip.filters));
        assert!(append(&mut clip.filters, 1));
        assert!(active(&clip.filters));
        assert!(bypass(&mut clip.filters));
        assert!(!active(&clip.filters));
        assert!(clip.filters[0].enabled);
        assert!(append(&mut clip.filters, 1));
        assert!(active(&clip.filters));
    }

    #[test]
    fn model_history_restores_the_chain_in_one_step_and_parameters_are_editable() {
        use concat_project::commands::ClipPatch;
        use concat_project::{Command, Editor};

        let mut editor = Editor::new();
        let id = editor
            .apply(Command::AddLayerClip {
                track_id: None,
                start: 0.0,
                duration: Some(2.0),
                effect_id: "concat.compressor".into(),
                name: "Existing processing".into(),
                sound: true,
            })
            .unwrap()
            .created_id
            .unwrap();
        let before = editor.project().clone();
        let mut chain = before.active().clip(&id).unwrap().filters.clone();
        assert!(append(&mut chain, 2));
        let apply = |editor: &mut Editor, filters| {
            editor
                .apply(Command::UpdateClip {
                    clip_id: id.clone(),
                    patch: ClipPatch {
                        filters: Some(filters),
                        ..Default::default()
                    },
                })
                .unwrap();
        };
        apply(&mut editor, chain.clone());
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
        assert!(editor.redo());
        chain
            .iter_mut()
            .find(|link| link.id == "concat.loudness")
            .unwrap()
            .params
            .insert("target".into(), -20.0);
        apply(&mut editor, chain);
        let clip = editor.project().active().clip(&id).unwrap();
        assert_eq!(
            clip.filters
                .iter()
                .find(|link| link.id == "concat.loudness")
                .unwrap()
                .params["target"],
            -20.0
        );
    }

    #[test]
    fn switching_and_bypassing_preserve_manual_edits_and_other_effects() {
        let mut chain = vec![AppliedFilter::new("concat.echo")];
        assert!(append(&mut chain, 0));
        chain[2].params.insert("gain".into(), 0.75);
        assert!(append(&mut chain, 2));
        assert_eq!(chain.len(), 5);
        assert_eq!(chain[1].params["strength"], 45.0);
        assert_eq!(chain[2].params["gain"], 0.75);
        assert_eq!(chain[3].params["ratio"], 3.0);
        assert_eq!(chain[4].params["target"], -23.0);
        let processed = chain.clone();
        assert!(bypass(&mut chain));
        assert!(chain[0].enabled);
        assert!(chain[1..].iter().all(|link| !link.enabled));
        assert!(!bypass(&mut chain));
        assert!(append(&mut chain, 2));
        assert_eq!(chain, processed);
    }

    #[test]
    fn profiles_share_loudness_target_and_differ_in_processing() {
        let chains: Vec<_> = (0..3)
            .map(|index| {
                let mut chain = Vec::new();
                assert!(append(&mut chain, index));
                assert_eq!(chain[3].params["target"], -23.0);
                assert!(chain.iter().all(|link| link.enabled));
                chain
            })
            .collect();
        assert_ne!(chains[0], chains[1]);
        assert_ne!(chains[1], chains[2]);
    }

    #[test]
    fn keeps_existing_parameters_and_bypass_and_does_not_stack_duplicates() {
        let mut compressor = AppliedFilter::new("concat.compressor");
        compressor.params.insert("ratio".into(), 7.0);
        compressor.enabled = false;
        let mut chain = vec![compressor.clone()];
        assert!(append(&mut chain, 1));
        assert_eq!(chain[0], compressor);
        assert_eq!(chain.len(), 4);
        assert!(!append(&mut chain, 1));
        assert!(!append(&mut chain, 3));
    }
}
