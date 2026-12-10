// SPDX-License-Identifier: AGPL-3.0-or-later

use concat_project::model::AppliedFilter;

pub(super) fn append(chain: &mut Vec<AppliedFilter>, index: i32) -> bool {
    let (strength, gain, ratio) = match index {
        0 => (20.0, 0.0, 1.5),
        1 => (35.0, 1.5, 2.5),
        2 => (45.0, 2.0, 3.0),
        _ => return false,
    };
    let before = chain.len();
    for (id, parameter, value) in [
        ("concat.denoise", "strength", strength),
        ("concat.equalizer", "gain", gain),
        ("concat.compressor", "ratio", ratio),
        ("concat.loudness", "target", -23.0),
    ] {
        if !chain.iter().any(|link| link.id == id) {
            let mut link = AppliedFilter::new(id);
            link.params.insert(parameter.into(), value);
            chain.push(link);
        }
    }
    chain.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;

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
