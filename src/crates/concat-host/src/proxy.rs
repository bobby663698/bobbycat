// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! Proxies: a smaller copy of a large file, written once into the
//! project's cache, that playback and the filmstrips read instead of the
//! original.
//!
//! A 4K file decodes at a few frames a second on a laptop without
//! hardware decode; its quarter-size copy decodes at dozens. So a file
//! larger than HD gets one, written on the scheduler's proxy lane - one
//! at a time, on two threads, so the machine stays usable meanwhile - and
//! adopted into the reader pool as the file's stand-in. A request that
//! asks for the proxy reads it; an exact paused preview and an export read
//! the original. The copy is named after the file's path,
//! size and modification time, so a file replaced on disk gets a fresh
//! one and the old copy is swept with the rest of the cache.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use concat_core::frame::Signal;
use concat_media::decode::{DecodeOptions, Decoder, FrameSource};
use concat_media::{ColorRange, EncodeOptions, Encoder, FrameSink, Priority, RateMode, VideoCodec};

/// A file with more pixels than this gets a proxy: anything larger than
/// full HD.
const PIXELS_WITHOUT_PROXY: u64 = 1920 * 1080;
/// The proxy's long side is the original's divided by this, and never
/// shorter than [`SHORTEST_LONG_SIDE`].
const DIVISOR: u32 = 4;
const SHORTEST_LONG_SIDE: u32 = 960;

/// Whether a `width` by `height` file is worth a proxy.
pub fn wanted(width: u32, height: u32) -> bool {
    u64::from(width) * u64::from(height) > PIXELS_WITHOUT_PROXY
}

/// The proxy's size for a `width` by `height` original: the long side a
/// quarter of the original's, not under [`SHORTEST_LONG_SIDE`] and never
/// over the original, the aspect kept, both sides even.
pub fn size_for(width: u32, height: u32) -> (u32, u32) {
    let (width, height) = (width.max(2), height.max(2));
    let long = width.max(height);
    let target = (long / DIVISOR).max(SHORTEST_LONG_SIDE).min(long);
    let scale = f64::from(target) / f64::from(long);
    let side = |px: u32| (((f64::from(px) * scale).round() as u32) & !1).max(2);
    (side(width), side(height))
}

/// Where the proxy of `media` lives under `project`: named by the file's
/// path, size and modification time, and by the range it is read as,
/// since the copy is written from the corrected picture and a correction
/// changed is a different copy - and by whether the file is HDR, whose
/// proxy keeps its signal, so the tone-mapped copies earlier builds wrote
/// of one are written again. None for a file that cannot be stat'ed,
/// which cannot be read either.
pub fn path_for(
    project: &Path,
    media: &str,
    range: Option<ColorRange>,
    hdr: bool,
) -> Option<PathBuf> {
    let meta = std::fs::metadata(media).ok()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    media.hash(&mut hasher);
    meta.len().hash(&mut hasher);
    if let Some(range) = range {
        range.name().hash(&mut hasher);
    }
    if hdr {
        "hdr".hash(&mut hasher);
    }
    if let Ok(modified) = meta.modified()
        && let Ok(since) = modified.duration_since(std::time::UNIX_EPOCH)
    {
        since.as_secs().hash(&mut hasher);
    }
    Some(
        crate::project_storage::proxy_dir(project)
            .join(format!("{:016x}.mp4", hasher.finish())),
    )
}

/// The proxy of `media` under `project`, read as `range`, when it has
/// been written - an HDR one or an SDR one, whichever there is: a
/// filmstrip reads either.
pub fn existing(project: &Path, media: &str, range: Option<ColorRange>) -> Option<PathBuf> {
    [true, false]
        .into_iter()
        .filter_map(|hdr| path_for(project, media, range, hdr))
        .find(|path| path.is_file())
}

/// Where a requested proxy is in its preparation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// The source does not need a proxy or is not available.
    Unavailable,
    /// A compatible proxy is already in the reader pool.
    Ready,
    /// A generation job is waiting or writing.
    Pending,
    /// A generation job attempted the source and failed.
    Failed,
}

/// A background writer cannot know which project is still on screen.
/// A window accepts its own completion after checking its project epoch.
pub struct Completion {
    target: PathBuf,
    status: Status,
}

impl Completion {
    /// Adopt a finished proxy only if its destination still matches the current project and media.
    pub fn accept(
        self,
        project: &Path,
        media: &str,
        range: Option<ColorRange>,
        hdr: bool,
    ) -> Option<Status> {
        if path_for(project, media, range, hdr)? != self.target {
            return None;
        }
        if self.status == Status::Ready {
            if !self.target.is_file() {
                return Some(Status::Failed);
            }
            crate::project_storage::adopt_if_current(project, Path::new(media), &self.target);
        }
        Some(self.status)
    }
}

type ProxyFinished = Box<dyn FnOnce(Completion) + Send + 'static>;
type ProxyJobs = HashMap<PathBuf, Vec<ProxyFinished>>;

/// Adopts an existing proxy or schedules its generation. When the result is
/// pending, `finished` observes completion even if another request queued it.
pub fn ensure(
    project: &Path,
    media: &str,
    width: u32,
    height: u32,
    range: Option<ColorRange>,
    hdr: bool,
    finished: impl FnOnce(Status) + Send + 'static,
) -> Status {
    let root = project.to_owned();
    let source = media.to_owned();
    ensure_deferred(project, media, width, height, range, hdr, move |result| {
        finished(result.accept(&root, &source, range, hdr).unwrap_or(Status::Unavailable));
    })
}

/// Existing files are adopted synchronously. For a pending job the caller
/// must accept its completion against the current project and media item.
pub fn ensure_deferred(
    project: &Path,
    media: &str,
    width: u32,
    height: u32,
    range: Option<ColorRange>,
    hdr: bool,
    finished: impl FnOnce(Completion) + Send + 'static,
) -> Status {
    if !wanted(width, height) {
        return Status::Unavailable;
    }
    let Some(target) = path_for(project, media, range, hdr) else {
        return Status::Unavailable;
    };
    let pool = crate::scheduler().pool();
    if target.is_file() {
        if pool.proxy_of(Path::new(media)).as_deref() != Some(target.as_path()) {
            pool.adopt_proxy(Path::new(media), target);
        }
        return Status::Ready;
    }
    let jobs = writing();
    {
        let mut jobs = jobs.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(listeners) = jobs.get_mut(&target) {
            listeners.push(Box::new(finished));
            return Status::Pending;
        }
        // Completion may have written the file while this request waited
        // for the lock. Only enqueue if it is still not on disk.
        if target.is_file() {
            drop(jobs);
            pool.adopt_proxy(Path::new(media), target);
            return Status::Ready;
        }
        jobs.insert(target.clone(), vec![Box::new(finished)]);
    }
    let source = media.to_owned();
    let size = size_for(width, height);
    crate::scheduler().submit(Priority::Proxy, move || {
        let status = match write(&source, &target, size, range) {
            Ok(()) => {
                log::info!("{source}: proxy written to {}", target.display());
                Status::Ready
            }
            Err(error) => {
                log::warn!("{source}: no proxy: {error}");
                Status::Failed
            }
        };
        let listeners = jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&target)
            .unwrap_or_default();
        for listener in listeners {
            listener(Completion { target: target.clone(), status });
        }
    });
    Status::Pending
}

/// Active writers and callbacks, also shared with artifact cleanup.
fn writing() -> &'static Mutex<ProxyJobs> {
    static WRITING: OnceLock<Mutex<ProxyJobs>> = OnceLock::new();
    WRITING.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Removes the proxies under `project` that `keep` does not name: the
/// copies of media no longer in the project, or read as a range they no
/// longer are. Nothing else sweeps this folder, and a proxy is a
/// quarter-size copy of every file over HD the project ever held
/// (audit 2026-09-23, #15). One being written is left for its writer.
/// Returns how many files went.
pub fn sweep(project: &Path, keep: &HashSet<PathBuf>) -> usize {
    let Ok(stale) = crate::project_storage::stale_proxies(project, keep) else {
        return 0;
    };
    let writing = writing()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut removed = 0;
    for path in stale {
        if !writing.contains_key(&path) && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Writes the proxy of `source`, read as `range`, at `size` to `target`:
/// the working codec (see [`VideoCodec::WORKING`]), two CPU threads,
/// into a temporary file that is moved into place only when complete.
/// The copy is tagged video range and converted to
/// match, so it is read as it is and needs no correction of its own. An
/// HDR source's copy keeps its signal - HEVC in ten bits, HLG or PQ as the
/// source is, on the hardware encoder where there is one - so an HDR
/// timeline plays it as the original draws when paused.
pub fn write(
    source: &str,
    target: &Path,
    (width, height): (u32, u32),
    range: Option<ColorRange>,
) -> Result<(), String> {
    let started = std::time::Instant::now();
    let info = concat_media::probe(source).map_err(|error| error.to_string())?;
    let (rate, signal) = info
        .video
        .as_ref()
        .map(|video| (video.frame_rate, video.signal))
        .ok_or_else(|| "no video stream".to_owned())?;
    let hdr = matches!(signal, Signal::Hlg | Signal::Pq);
    if let Some(folder) = target.parent() {
        std::fs::create_dir_all(folder)
            .map_err(|error| format!("{}: {error}", folder.display()))?;
    }
    // Written beside the target under a name the muxer still knows the
    // format of, and moved into place only when whole.
    let partial = target.with_extension("part.mp4");
    let options = DecodeOptions::default()
        .scaled_to(width, height)
        .threaded(2)
        .in_range(range)
        .deep(hdr);
    // On Windows, respect the user's hardware preference for large HEVC
    // sources. The decoder resumes in software if the device fails.
    #[cfg(not(windows))]
    let options = options.in_software();
    let mut decoder = Decoder::open(source, &options).map_err(|error| error.to_string())?;
    let encoding = EncodeOptions {
        codec: if hdr {
            VideoCodec::Hevc
        } else {
            VideoCodec::WORKING
        },
        preset: "veryfast".to_owned(),
        crf: 23,
        // A proxy is a working copy: the CRF says how good, and no
        // bitrate target ever applies to it.
        rate_mode: RateMode::Vbr,
        bitrate_kbps: 0,
        ten_bit: false,
        color_range: ColorRange::Limited,
        // HEVC in ten bits costs the CPU far more than H.264 does; the
        // media engine does it for nothing where there is one.
        hardware: hdr,
        threads: 2,
        software_only: false,
    };
    let mut encoder = if hdr {
        Encoder::create_hdr(&partial, width, height, rate, &encoding, signal)
    } else {
        Encoder::create(&partial, width, height, rate, &encoding)
    }
    .map_err(|error| error.to_string())?;
    let result = (|| {
        while let Some(frame) = decoder.next_frame().map_err(|error| error.to_string())? {
            encoder
                .write_frame(&frame)
                .map_err(|error| error.to_string())?;
        }
        encoder.finish().map_err(|error| error.to_string())
    })();
    if result.is_ok() {
        log::info!(
            "proxy encoded: {} frames at {width}x{height} in {} · {} on {} -> {}",
            decoder.produced(),
            concat_log::span(started.elapsed()),
            decoder.codec_name(),
            decoder
                .hardware()
                .map_or("software", |device| device.label()),
            encoder.encoder_name(),
        );
    }
    // Windows will not rename or delete a file something still holds open,
    // and a finished encoder keeps its output open until it is dropped.
    drop(encoder);
    drop(decoder);
    match result {
        Ok(()) => std::fs::rename(&partial, target)
            .map_err(|error| format!("{}: {error}", target.display())),
        Err(error) => {
            let _ = std::fs::remove_file(&partial);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An HDR file's proxy keeps its signal: HEVC, HLG as the file is,
    /// its grey coming back as the same signal - under a name of its own,
    /// so the tone-mapped copy an earlier build wrote is written again.
    #[test]
    fn an_hdr_file_gets_an_hdr_proxy() {
        use concat_core::frame::{Depth, Frame};
        use concat_core::time::FrameRate;
        if !VideoCodec::Hevc.available() {
            eprintln!("no HEVC encoder in the linked FFmpeg; skipped");
            return;
        }
        let dir = std::env::temp_dir().join(format!("concat-proxy-hdr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let media = dir.join("iphone.mp4");
        let value = (0.6f64 * 65_535.0).round() as u16;
        {
            let encoder = Encoder::create_hdr(
                &media,
                640,
                360,
                FrameRate::THIRTY,
                &EncodeOptions {
                    codec: VideoCodec::Hevc,
                    preset: "ultrafast".to_owned(),
                    hardware: false,
                    ..EncodeOptions::default()
                },
                Signal::Hlg,
            );
            let mut encoder = match encoder {
                Ok(encoder) => encoder,
                Err(error) if VideoCodec::Hevc.ten_bit_only_on_hardware() => {
                    eprintln!("no ten-bit HEVC encoder opens here ({error}); skipped");
                    return;
                }
                Err(error) => panic!("encodes: {error}"),
            };
            let pixel: Vec<u8> = [value, value, value, u16::MAX]
                .iter()
                .flat_map(|channel| channel.to_le_bytes())
                .collect();
            let frame = Frame::from_rgba64(640, 360, pixel.repeat(640 * 360), Signal::Hlg)
                .expect("a deep frame");
            for _ in 0..6 {
                encoder.write_frame(&frame).expect("writes");
            }
            encoder.finish().expect("finishes");
        }
        let source = media.to_string_lossy().into_owned();
        let project = dir.join("project");
        let target = path_for(&project, &source, None, true).expect("a path");
        assert_ne!(
            Some(&target),
            path_for(&project, &source, None, false).as_ref()
        );
        write(&source, &target, (320, 180), None).expect("writes the proxy");
        let info = concat_media::probe(&target).expect("probes");
        let video = info.video.expect("has pictures");
        assert_eq!((video.codec.as_str(), video.signal), ("hevc", Signal::Hlg));
        let mut decoder =
            Decoder::open(&target, &DecodeOptions::default().deep(true)).expect("opens");
        let frame = decoder.next_frame().expect("decodes").expect("a frame");
        assert_eq!(frame.depth(), Depth::Sixteen);
        let at = ((90 * 320 + 160) * 8) as usize;
        let got = u16::from_le_bytes([frame.pixels()[at], frame.pixels()[at + 1]]);
        assert!(
            got.abs_diff(value) < 1_000,
            "the HLG grey {value} came back {got}"
        );
        assert_eq!(existing(&project, &source, None), Some(target));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn late_proxy_never_replaces_another_projects_copy_of_the_same_source() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        let media = tmp.path().join("same.mov");
        std::fs::write(&media, b"source").unwrap();
        let source = media.to_str().unwrap();
        let file = |project: &Path| {
            let path = path_for(project, source, None, false).unwrap();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"proxy").unwrap();
            path
        };
        let first = file(&a);
        let second = file(&b);
        let ready = |path: &Path| Completion { target: path.to_owned(), status: Status::Ready };
        assert_eq!(ready(&second).accept(&b, source, None, false), Some(Status::Ready));
        assert_eq!(ready(&first).accept(&b, source, None, false), None);
        assert_eq!(ready(&second).accept(&b, source, None, true), None);
        assert_eq!(crate::scheduler().pool().proxy_of(&media), Some(second));
    }

    #[test]
    fn only_files_larger_than_hd_get_a_proxy() {
        assert!(!wanted(1920, 1080));
        assert!(!wanted(1280, 720));
        assert!(wanted(3840, 2160));
        assert!(wanted(2560, 1440));
        assert!(!wanted(0, 0));
    }

    #[test]
    fn a_proxy_is_a_quarter_of_the_long_side_but_never_tiny_or_larger() {
        assert_eq!(size_for(3840, 2160), (960, 540));
        assert_eq!(size_for(7680, 4320), (1920, 1080));
        // A tall file keeps its way up.
        assert_eq!(size_for(2160, 3840), (540, 960));
        // A file too small for a quarter gets the floor, never upscaled.
        assert_eq!(size_for(2560, 1440), (960, 540));
        assert_eq!(size_for(640, 480), (640, 480));
        // Odd sizes come out even, and nothing is ever under two.
        let (w, h) = size_for(3841, 2161);
        assert!(w % 2 == 0 && h % 2 == 0);
        assert_eq!(size_for(1, 1), (2, 2));
    }

    /// A proxy written from a file larger than HD is a quarter of it, is
    /// adopted by the pool, and serves a moving request while the paused
    /// one still reads the original.
    #[test]
    fn a_written_proxy_is_read_for_a_moving_picture_only() {
        use concat_core::frame::Frame;
        use concat_core::time::FrameRate;
        let dir = std::env::temp_dir().join(format!("concat-proxy-write-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let media = dir.join("big.mp4");
        {
            let mut encoder = Encoder::create(
                &media,
                2560,
                1440,
                FrameRate::THIRTY,
                &EncodeOptions {
                    preset: "ultrafast".to_owned(),
                    hardware: false,
                    ..EncodeOptions::default()
                },
            )
            .expect("encodes");
            for index in 0..6u8 {
                let mut frame = Frame::black(2560, 1440);
                frame.fill([index * 40, 20, 200, 255]);
                encoder.write_frame(&frame).expect("writes");
            }
            encoder.finish().expect("finishes");
        }
        let project = dir.join("project");
        let source = media.to_string_lossy().into_owned();
        let (finished, status) = std::sync::mpsc::channel();
        assert_eq!(
            ensure(&project, &source, 2560, 1440, None, false, move |result| {
                finished.send(result).expect("callback result");
            }),
            Status::Pending,
            "a new proxy is scheduled"
        );
        crate::scheduler().drain();
        assert_eq!(status.try_recv().expect("reports completion"), Status::Ready);
        let proxy = existing(&project, &source, None).expect("the proxy was written");
        let info = concat_media::probe(&proxy).expect("probes");
        let video = info.video.expect("has pictures");
        assert_eq!((video.width, video.height), (960, 540));
        let pool = crate::scheduler().pool();
        assert_eq!(
            pool.proxy_of(Path::new(&source)).as_deref(),
            Some(proxy.as_path())
        );
        // Second time round: nothing to write, still adopted.
        assert_eq!(
            ensure(&project, &source, 2560, 1440, None, false, |_| {}),
            Status::Ready
        );
        let time = FrameRate::THIRTY.time_of_frame(2);
        let moving = pool
            .frame(&concat_media::FrameRequest::new(&source, time, 480, 270).from_proxy(true))
            .expect("reads the proxy");
        assert_eq!((moving.width(), moving.height()), (480, 270));
        let paused = pool
            .frame(&concat_media::FrameRequest::new(&source, time, 480, 270))
            .expect("reads the original");
        assert_eq!((paused.width(), paused.height()), (480, 270));
        // A file not worth a proxy is left alone.
        assert_eq!(
            ensure(&project, &source, 1280, 720, None, false, |_| {}),
            Status::Unavailable
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_proxy_path_follows_the_file_and_changes_when_the_file_does() {
        let dir = std::env::temp_dir().join(format!("concat-proxy-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let media = dir.join("clip.mp4");
        std::fs::write(&media, b"one").expect("writes");
        let project = dir.join("project");
        let first = path_for(&project, &media.to_string_lossy(), None, false).expect("a path");
        assert!(first.starts_with(project.join("cache").join("proxy")));
        assert!(existing(&project, &media.to_string_lossy(), None).is_none());
        // Read as another range, the file is another proxy too: the copy
        // holds the corrected picture.
        let full = path_for(
            &project,
            &media.to_string_lossy(),
            Some(ColorRange::Full),
            false,
        )
        .expect("a path");
        assert_ne!(first, full, "a file read as full range is another proxy");
        std::fs::write(&media, b"one more byte").expect("writes");
        let second = path_for(&project, &media.to_string_lossy(), None, false).expect("a path");
        assert_ne!(first, second, "a changed file is another proxy");
        assert!(
            path_for(
                &project,
                &dir.join("missing.mp4").to_string_lossy(),
                None,
                false
            )
            .is_none()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sweep_respects_source_files_saved_versions_and_unknown_mp4_names() {
        use concat_project::{DocumentSettings, Editor};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let dir = crate::project_storage::proxy_dir(root);
        std::fs::create_dir_all(&dir).unwrap();
        let original = dir.join("camera-original.mp4");
        let active = dir.join("1111111111111111.mp4");
        let saved = dir.join("2222222222222222.mp4");
        let stale = dir.join("3333333333333333.mp4");
        let partial = dir.join("work.part.mp4");
        for file in [&original, &active, &saved, &stale, &partial] {
            std::fs::write(file, b"fixture").unwrap();
        }
        let settings = DocumentSettings {
            name: "Saved edit".to_owned(),
            width: 640,
            height: 360,
            rate_num: 30,
            rate_den: 1,
            canvas: concat_project::model::OPAQUE_BLACK,
        };
        let mut doc = Editor::with_video(settings.video()).to_document(&settings);
        doc["media"] = serde_json::json!([{
            "id":"m1", "name":"saved.mp4", "kind":"video",
            "path":saved, "duration":5.0, "hasAudio":false
        }]);
        crate::project_history::save_named(root, &doc, "protected").unwrap();
        let keep = HashSet::from([active.clone()]);
        assert_eq!(sweep(root, &keep), 1);
        assert!(!stale.exists());
        for file in [&original, &active, &saved, &partial] {
            assert_eq!(std::fs::read(file).unwrap(), b"fixture");
        }
    }

    #[test]
    fn sweep_skips_deletion_if_a_snapshot_cannot_be_read() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let dir = crate::project_storage::proxy_dir(root);
        std::fs::create_dir_all(&dir).unwrap();
        let maybe_source = dir.join("1111111111111111.mp4");
        std::fs::write(&maybe_source, b"keep").unwrap();
        let history = root.join(".bobbycat-history");
        std::fs::create_dir(&history).unwrap();
        let snapshot = history.join("0000000000000001-1-0000000000000001.json");
        std::fs::write(snapshot, b"{").unwrap();
        assert_eq!(crate::project_history::snapshots(root).unwrap().len(), 1);
        assert_eq!(sweep(root, &HashSet::new()), 0);
        assert!(crate::project_storage::clear_rebuildable(root, &[]).is_err());
        assert_eq!(std::fs::read(maybe_source).unwrap(), b"keep");
    }

    #[test]
    fn a_sweep_keeps_what_is_named_and_what_is_being_written() {
        let scratch =
            std::env::temp_dir().join(format!("concat-proxy-sweep-{}", std::process::id()));
        let dir = scratch.join("cache").join("proxy");
        std::fs::create_dir_all(&dir).expect("a proxy folder");
        let kept = dir.join("1111111111111111.mp4");
        let stale = dir.join("2222222222222222.mp4");
        let busy = dir.join("3333333333333333.mp4");
        let partial = dir.join("4444444444444444.mp4.part");
        for file in [&kept, &stale, &busy, &partial] {
            std::fs::write(file, b"x").expect("writes");
        }
        writing()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(busy.clone(), Vec::new());
        let keep: HashSet<PathBuf> = [kept.clone()].into_iter().collect();
        assert_eq!(sweep(&scratch, &keep), 1);
        assert!(kept.is_file() && busy.is_file() && partial.is_file());
        assert!(!stale.is_file());
        writing()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&busy);
        let _ = std::fs::remove_dir_all(&scratch);
    }
}
