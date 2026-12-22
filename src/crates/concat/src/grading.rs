// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! The colour wheels and curves, as the document holds them.
//!
//! A wheel is three numbers of its link's knobs - its puck, `<key>.x` and
//! `<key>.y` in the unit disc, and its master, `<key>.m` - keyed together as
//! one knob. A curve is its points, `<key>.<n>.x` and `<key>.<n>.y` in the
//! unit square, numbered from 0 with no gaps; a curve with none stored is
//! the line from black to white. What the shader makes of them is
//! concat-effects' `grade_wheels` and `grade_curves`; here is only how the
//! inspector reads and edits them.

use std::collections::BTreeMap;

use concat_effects::manifest::MAX_CURVE_POINTS;
use concat_effects::shader::{curve_points, curve_value, monotone_slopes};

/// The document keys a wheel is kept under: its puck across and up, and
/// its master.
pub fn wheel_keys(key: &str) -> [String; 3] {
    [format!("{key}.x"), format!("{key}.y"), format!("{key}.m")]
}

/// The points a curve holds, each with the number it is stored under, in
/// that order; none when the curve is the straight line.
pub fn stored_points(params: &BTreeMap<String, f64>, key: &str) -> Vec<(usize, f64, f64)> {
    (0..MAX_CURVE_POINTS)
        .filter_map(|n| {
            let x = params.get(&format!("{key}.{n}.x"))?;
            let y = params.get(&format!("{key}.{n}.y"))?;
            Some((n, *x, *y))
        })
        .collect()
}

/// The curve drawn in a unit box, y downwards: SVG path commands through
/// 65 steps of what the shader works out, the line from black to white for
/// a curve with no points.
pub fn curve_path(params: &BTreeMap<String, f64>, key: &str) -> String {
    let points = curve_points(params, key);
    let slopes = monotone_slopes(&points);
    let mut path = String::new();
    for step in 0..=64 {
        let x = f64::from(step) / 64.0;
        let y = 1.0 - curve_value(&points, &slopes, x).clamp(0.0, 1.0);
        let verb = if step == 0 { 'M' } else { 'L' };
        path.push_str(&format!("{verb} {x:.4} {y:.4} "));
    }
    path.trim_end().to_owned()
}

/// Puts point `point` of the curve at `(x, y)`, held to the unit square,
/// or a new point there when `point` is negative. A curve that is still the
/// straight line gets its two ends first, so the new point bends it rather
/// than making the whole curve; a curve with every point it may have takes
/// no more. Returns the number the point is stored under.
pub fn set_curve_point(
    params: &mut BTreeMap<String, f64>,
    key: &str,
    point: i32,
    x: f64,
    y: f64,
) -> Option<usize> {
    let (x, y) = (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
    let index = match usize::try_from(point) {
        Ok(index) if index < MAX_CURVE_POINTS => index,
        Ok(_) => return None,
        Err(_) => {
            let mut stored = stored_points(params, key);
            if stored.len() < 2 {
                clear_curve(params, key);
                for (n, (px, py)) in [(0.0, 0.0), (1.0, 1.0)].into_iter().enumerate() {
                    params.insert(format!("{key}.{n}.x"), px);
                    params.insert(format!("{key}.{n}.y"), py);
                }
                stored = stored_points(params, key);
            }
            (0..MAX_CURVE_POINTS).find(|n| !stored.iter().any(|(held, ..)| held == n))?
        }
    };
    params.insert(format!("{key}.{index}.x"), x);
    params.insert(format!("{key}.{index}.y"), y);
    Some(index)
}

/// Takes point `point` off the curve and numbers the rest from 0 again, in
/// the order they were stored; a curve left with fewer than two points is
/// the straight line again.
pub fn remove_curve_point(params: &mut BTreeMap<String, f64>, key: &str, point: i32) {
    let kept: Vec<(f64, f64)> = stored_points(params, key)
        .into_iter()
        .filter(|(n, ..)| i32::try_from(*n).ok() != Some(point))
        .map(|(_, x, y)| (x, y))
        .collect();
    clear_curve(params, key);
    if kept.len() < 2 {
        return;
    }
    for (n, (x, y)) in kept.into_iter().enumerate() {
        params.insert(format!("{key}.{n}.x"), x);
        params.insert(format!("{key}.{n}.y"), y);
    }
}

/// Every point of the curve taken off: the straight line.
pub fn clear_curve(params: &mut BTreeMap<String, f64>, key: &str) {
    let prefix = format!("{key}.");
    params.retain(|held, _| {
        !(held.starts_with(&prefix)
            && held[prefix.len()..]
                .split_once('.')
                .is_some_and(|(n, _)| n.parse::<usize>().is_ok()))
    });
}

pub(crate) const MATCH_PROMPT: &str = "/一键调色 本地";
pub(crate) const MATCH_ID: &str = "local-shot-color-match";

/// Build a previewable edit from two source frames, never from the current composite.
pub(crate) fn shot_match(
    project: &concat_project::Project,
    selection: &[String],
) -> Result<concat_autoedit::Candidate, String> {
    use concat_project::{Command, commands::ClipPatch, model::ClipKind};
    let invalid = "同轨选中两段不重叠的视频，前段作参考，后段为目标。";
    let [a, b] = selection else { return Err(invalid.into()) };
    let timeline = project.active();
    let a = timeline.clip(a).ok_or(invalid)?;
    let b = timeline.clip(b).ok_or(invalid)?;
    let (reference, target) = if a.start < b.start { (a, b) } else { (b, a) };
    if a.kind != ClipKind::Video || b.kind != ClipKind::Video || a.track_id != b.track_id
        || !timeline.track(&a.track_id).is_some_and(|track| track.visible)
        || reference.start + reference.duration > target.start + 1e-6 || a.id == b.id
    {
        return Err(invalid.into());
    }
    if timeline.video.color_space.is_hdr() {
        return Err("本地配色仅支持 SDR 时间线和 SDR 原片。".into());
    }
    let mut effects = target.video_effects.clone();
    if effects.iter().any(|link| matches!(link.id.as_str(), "concat.color-match" | "color-match")) {
        return Err("目标已有颜色匹配，请在属性中调整现有曲线或先移除该效果。".into());
    }
    let look = sample_midpoint(project, reference)?;
    let source = sample_midpoint(project, target)?;
    effects.push(matched_filter(&source, &look)?);
    let command = Command::UpdateClip {
        clip_id: target.id.clone(),
        patch: ClipPatch { video_effects: Some(effects), ..Default::default() },
    };
    let mut candidate = concat_autoedit::Candidate::new(MATCH_ID, "本地镜头配色", vec![command]);
    candidate.rationale = format!(
        "参考「{}」({:.2} 秒)，目标「{}」({:.2} 秒)。比较两段原片中点，仅在目标效果末尾追加 50% RGB 曲线匹配。请预演核对颜色。",
        reference.name, reference.start, target.name, target.start,
    );
    Ok(candidate)
}

fn sample_midpoint(
    project: &concat_project::Project,
    clip: &concat_project::model::Clip,
) -> Result<Vec<[u8; 4]>, String> {
    use std::path::Path;
    let item = project.media_by_id(&clip.media_id)
        .filter(|m| m.kind == concat_project::model::MediaKind::Video && !m.missing && !m.placeholder
            && m.color_space.is_sdr() && Path::new(&m.path).is_file())
        .ok_or("请选用可读取的本地 SDR 视频原片。")?;
    let at = clip.source_start + concat_project::speed::source_consumed(clip, clip.duration / 2.0);
    if at < 0.0 || item.duration.is_some_and(|duration| at >= duration) {
        return Err("片段中点超出原片时长。".into());
    }
    sample_path_at(Path::new(&item.path), at, false)
}

/// Decode one requested SDR midpoint from the original file, without rendering a composite.
pub(crate) fn sample_sdr_path_at(path: &std::path::Path, at: f64) -> Result<Vec<[u8; 4]>, String> {
    let info = concat_media::probe(path).map_err(|e| format!("原片探测失败：{e}"))?;
    if !info.video.is_some_and(|v| v.signal == concat_core::frame::Signal::Sdr)
        || !at.is_finite() || at < 0.0 || info.duration.is_none_or(|duration| at >= duration.as_f64())
    {
        return Err("仅支持时长内的普通 SDR 原片采样。".into());
    }
    sample_path_at(path, at, true)
}

fn sample_path_at(path: &std::path::Path, at: f64, strict_sdr: bool) -> Result<Vec<[u8; 4]>, String> {
    use concat_media::{DecodeOptions, Decoder, FrameSource, HwPolicy};
    let time = concat_core::time::Rational::approximate(at).ok_or("原片时间无效。")?;
    let options = DecodeOptions { hardware: HwPolicy::Software, threads: 1, ..Default::default() }
        .scaled_to(160, 90).starting_at(time).limited_to(1);
    let frame = Decoder::open(path, &options)
        .and_then(|mut decoder| decoder.next_frame())
        .map_err(|e| format!("原片取帧失败：{e}"))?
        .filter(|frame| frame.bytes_per_pixel() == 4 && (!strict_sdr || frame.signal() == concat_core::frame::Signal::Sdr))
        .ok_or("未取得原片中点的 8 位画面。")?;
    Ok(frame.pixels().as_chunks::<4>().0.iter().copied().filter(|p| p[3] == 255).collect())
}

pub(crate) fn matched_filter(source: &[[u8; 4]], reference: &[[u8; 4]]) -> Result<concat_project::model::AppliedFilter, String> {
    use concat_effects::color_match::{Histogram, transfer};
    let mut link = concat_project::model::AppliedFilter::new("concat.color-match");
    for (channel, key) in ["red", "green", "blue"].iter().enumerate() {
        let input = Histogram::from_channel(source, channel);
        let look = Histogram::from_channel(reference, channel);
        if input == look || look.bins.iter().filter(|&&n| n > 0).count() < 2 { continue; }
        // Pin black and white. Only sample populated interior levels, since the
        // transfer of an empty bin need not be an identity even for equal looks.
        let levels: Vec<_> = (1..255).filter(|&x| input.bins[x] > 0).collect();
        if levels.len() < 2 { continue; }
        let curve = transfer(&input, &look);
        let n = levels.len().min(MAX_CURVE_POINTS - 2);
        let mut changed = false;
        for i in 1..=n {
            let x = levels[i * levels.len() / (n + 1)];
            let y = curve[x];
            changed |= (x as f64 - y).abs() >= 0.5;
            set_curve_point(&mut link.params, key, -1, x as f64 / 255.0, y / 255.0)
                .ok_or("颜色曲线控制点过多。")?;
        }
        if !changed { clear_curve(&mut link.params, key); }
    }
    if link.params.is_empty() {
        return Err("中点画面变化不足或没有可用的色阶，请改选其他片段。".into());
    }
    link.params.insert("strength".into(), 50.0);
    Ok(link)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_match_has_bounded_monotone_curves_and_rejects_blank_or_equal_samples() {
        let source: Vec<_> = (1u8..=190).map(|v| [v, v, 255 - v, 255]).collect();
        let reference: Vec<_> = (1u8..=190).map(|v| [v + 40, v, 235 - v, 255]).collect();
        assert!(matched_filter(&source, &source).is_err());
        assert!(matched_filter(&source, &[[0, 0, 0, 255]; 4]).is_err());
        assert!(matched_filter(&[], &reference).is_err());
        let link = matched_filter(&source, &reference).unwrap();
        assert_eq!(link.params["strength"], 50.0);
        assert!(stored_points(&link.params, "green").is_empty());
        for (key, direction) in [("red", 1.0), ("blue", -1.0)] {
            let points = curve_points(&link.params, key);
            assert_eq!(points.len(), MAX_CURVE_POINTS);
            assert!(points.windows(2).all(|p| p[0].0 < p[1].0 && p[0].1 <= p[1].1));
            let middle = curve_value(&points, &monotone_slopes(&points), 0.5);
            assert!((middle - 0.5) * direction > 0.04);
        }
        assert!(!concat_effects::Catalogue::builtin().shader_passes(&[link], None).is_empty());
    }

    #[test]
    #[ignore = "requires the local sample4k-voice.mp4 and tone.mp4 fixtures"]
    fn local_match_previews_real_frames_preserves_both_chains_and_undoes_once() {
        use concat_project::{DocumentSettings, Editor, Project, model::{AppliedFilter, Clip, ClipKind, MediaItem}};
        use std::{fs, path::PathBuf, sync::Arc};
        let source = PathBuf::from(std::env::var_os("BOBBYCAT_DIRECTOR_SOURCE").unwrap());
        let mut project = Project::new();
        for (id, media, at, path) in [("c1", "m1", 0.0, source.clone()), ("c2", "m2", 4.0, source.with_file_name("tone.mp4"))] {
            project.media.push(MediaItem { id: media.into(), path: path.to_string_lossy().into_owned(),
                name: media.into(), has_audio: true, ..Default::default() });
            let mut clip = Clip::blank(id, "T1", ClipKind::Video, id, at, 4.0);
            clip.media_id = media.into();
            clip.filters.push(AppliedFilter::new("concat.echo"));
            let mut grade = AppliedFilter::new("concat.adjust");
            grade.params.insert("temperature".into(), 5600.0);
            clip.video_effects.push(grade);
            project.active_mut().clips.push(Arc::new(clip));
        }
        let ids = ["c2".to_owned(), "c1".to_owned()];
        assert!(shot_match(&project, &ids[..1]).is_err());
        assert!(shot_match(&project, &[ids[0].clone(), ids[0].clone()]).is_err());
        let mut editor = Editor::from_document(&serde_json::json!(project)).unwrap();
        let before = editor.project().clone();
        let candidate = shot_match(&before, &ids).unwrap();
        let root = tempfile::tempdir().unwrap();
        let manifest = root.path().join("concat.json");
        let settings = DocumentSettings { name: "Match QA".into(), width: 1920, height: 1080,
            rate_num: 30, rate_den: 1, canvas: [0, 0, 0, 255] };
        let original = serde_json::to_vec(&editor.to_document(&settings)).unwrap();
        fs::write(&manifest, &original).unwrap();
        let preview = concat_autoedit::Session::local_rough_cut(root.path(), Ok(candidate.clone()));
        assert_eq!(preview.adoptable(), 1);
        assert_eq!(fs::read(&manifest).unwrap(), original);
        editor.apply(candidate.as_batch()).unwrap();
        let after = editor.project().active();
        assert_eq!(after.clip("c1"), before.active().clip("c1"));
        let mut restored = after.clip("c2").unwrap().clone();
        assert_eq!(restored.video_effects.pop().unwrap().id, "concat.color-match");
        assert_eq!(&restored, before.active().clip("c2").unwrap());
        if let Some(directory) = std::env::var_os("BOBBYCAT_DIRECTOR_EVIDENCE") {
            let folder = PathBuf::from(directory).join("grading-real-project");
            fs::create_dir(&folder).unwrap();
            fs::write(folder.join("before.json"), &original).unwrap();
            fs::write(folder.join("after.json"), serde_json::to_vec(&editor.to_document(&settings)).unwrap()).unwrap();
        }
        assert!(shot_match(editor.project(), &ids).is_err());
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
    }

    /// A first point bends a straight curve between its two ends; a moved
    /// point stays where it was stored; a removed one leaves the rest
    /// numbered from 0; and a curve left with one point is straight again.
    #[test]
    fn a_curve_is_edited_point_by_point() {
        let mut params = BTreeMap::from([("gain.m".to_owned(), 0.5)]);
        assert_eq!(set_curve_point(&mut params, "luma", -1, 0.5, 0.7), Some(2));
        assert_eq!(
            stored_points(&params, "luma"),
            [(0, 0.0, 0.0), (1, 1.0, 1.0), (2, 0.5, 0.7)]
        );
        assert_eq!(set_curve_point(&mut params, "luma", 1, 1.2, 0.9), Some(1));
        assert_eq!(
            stored_points(&params, "luma")[1],
            (1, 1.0, 0.9),
            "held to the square"
        );
        remove_curve_point(&mut params, "luma", 0);
        assert_eq!(
            stored_points(&params, "luma"),
            [(0, 1.0, 0.9), (1, 0.5, 0.7)],
            "numbered from 0 again"
        );
        remove_curve_point(&mut params, "luma", 1);
        assert!(stored_points(&params, "luma").is_empty(), "straight again");
        assert_eq!(
            params.get("gain.m"),
            Some(&0.5),
            "the other knobs untouched"
        );
        for _ in 0..MAX_CURVE_POINTS {
            set_curve_point(&mut params, "red", -1, 0.3, 0.3);
        }
        assert_eq!(stored_points(&params, "red").len(), MAX_CURVE_POINTS);
        assert_eq!(
            set_curve_point(&mut params, "red", -1, 0.4, 0.4),
            None,
            "full"
        );
    }

    /// A curve is drawn as the shader works it out: from black to white
    /// when straight, through its points when bent.
    #[test]
    fn a_curve_is_drawn_as_the_shader_draws_it() {
        let straight = curve_path(&BTreeMap::new(), "luma");
        assert!(straight.starts_with("M 0.0000 1.0000 "), "{straight}");
        assert!(straight.ends_with("L 1.0000 0.0000"), "{straight}");
        let mut params = BTreeMap::new();
        set_curve_point(&mut params, "luma", -1, 0.5, 0.75);
        assert!(curve_path(&params, "luma").contains("L 0.5000 0.2500"));
        assert_eq!(wheel_keys("lift"), ["lift.x", "lift.y", "lift.m"]);
    }
}
