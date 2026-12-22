// SPDX-License-Identifier: AGPL-3.0-or-later

//! Local, regenerable material evidence. Source time is stored in microseconds.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

const INDEX_VERSION: u32 = 2;
const SAMPLE_BYTES: usize = 64 * 1024;

/// File identity used to check a cached record without rereading the movie.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceIdentity {
    /// File size in bytes.
    pub bytes: u64,
    /// Modification time since the epoch, in nanoseconds, if available.
    pub mtime_ns: Option<u64>,
    /// Digest of the beginning, middle and end of the file.
    pub sample_sha256: String,
}

/// Basic media evidence, with unknown values kept absent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaEvidence {
    /// Source duration in microseconds.
    pub duration_us: Option<u64>,
    /// Width and height of the displayed video, if present.
    pub dimensions: Option<[u32; 2]>,
    /// Exact average frame rate.
    pub rate: Option<String>,
    /// Source stream indices, in file order.
    pub audio_streams: Vec<u32>,
}

/// A complete probe record. No absolute user path or transcript is stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeRecord {
    /// Index data format version.
    pub index_version: u32,
    /// Project media identifier.
    pub asset_id: String,
    /// Cheap cache identity.
    pub identity: SourceIdentity,
    /// Full source content digest, computed on a cache miss.
    pub source_sha256: String,
    /// The media facts observed by the demuxer.
    pub media: MediaEvidence,
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) { Err("material analysis cancelled".into()) } else { Ok(()) }
}

fn identity(file: &mut File) -> Result<SourceIdentity, String> {
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    let bytes = metadata.len();
    let mtime_ns = metadata.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|duration| u64::try_from(duration.as_nanos()).ok());
    let mut digest = Sha256::new();
    let mut block = vec![0; SAMPLE_BYTES];
    for offset in [0, bytes.saturating_sub(SAMPLE_BYTES as u64) / 2, bytes.saturating_sub(SAMPLE_BYTES as u64)] {
        file.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
        let length = (bytes - offset).min(SAMPLE_BYTES as u64) as usize;
        file.read_exact(&mut block[..length]).map_err(|e| e.to_string())?;
        digest.update(offset.to_le_bytes());
        digest.update(&block[..length]);
    }
    Ok(SourceIdentity { bytes, mtime_ns, sample_sha256: format!("{:x}", digest.finalize()) })
}

fn full_digest(file: &mut File, cancel: &AtomicBool) -> Result<String, String> {
    let mut digest = Sha256::new();
    let mut buffer = vec![0; 1024 * 1024];
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    loop {
        check_cancel(cancel)?;
        let read = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 { break; }
        digest.update(&buffer[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn index_dir(project: &Path, asset_id: &str) -> Result<PathBuf, String> {
    if asset_id.is_empty() || asset_id.len() > 128 || !asset_id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_') {
        return Err("invalid material identifier".into());
    }
    let dir = crate::project_storage::cache_dir(project).join("material-index/v1/assets").join(asset_id);
    check_index_dir(&dir)?;
    Ok(dir)
}

// Check cache/material-index/v1/assets/<id> from the top down, before any
// lookup through a redirected parent. A fresh project can lack the whole suffix.
fn check_index_dir(dir: &Path) -> Result<(), String> {
    for path in dir.ancestors().take(5).collect::<Vec<_>>().into_iter().rev() {
        match fs::symlink_metadata(path) {
            Ok(meta) if plain_dir_entry(&meta) => {}
            Ok(_) => return Err("unsafe material index directory".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

const INDEX_BUDGET: u64 = 500 * 1024 * 1024;
const SHOT_LIMIT: usize = 100;
const RGBA_BYTES: usize = 36 * 32 * 4;
const PACK_NAME: &str = "bobbycat-shots-v1.rgba";
const MAGIC: &[u8; 8] = b"BCSHOT1\0";
// Magic, the record key, raw frames in shot order, then the key + frames digest.
const OVERHEAD: usize = MAGIC.len() + 32 + 32;
static INDEX_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn preview_key(record: &VisualRecord) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(record.index_version.to_le_bytes());
    hash.update(record.asset_id.as_bytes());
    hash.update([0]);
    hash.update(record.source_sha256.as_bytes());
    for shot in record.shots.iter().take(SHOT_LIMIT) {
        hash.update(shot.representative_us.to_le_bytes());
    }
    hash.finalize().into()
}

fn plain_dir_entry(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 { return false; }
    }
    meta.is_dir()
}

fn plain_directory(dir: &Path) -> bool {
    dir.ancestors().filter(|p| !p.as_os_str().is_empty()).all(|p| {
        fs::symlink_metadata(p).is_ok_and(|meta| plain_dir_entry(&meta))
    })
}

// A scan reads only the header. Before touching, replacing or removing a pack,
// also verify the entire bounded payload. Foreign or torn files stay untouched.
fn open_pack(path: &Path, verify: bool) -> Option<(File, fs::Metadata, Vec<u8>)> {
    if !fs::symlink_metadata(path).ok()?.is_file() || !plain_directory(path.parent()?) {
        return None;
    }
    let mut opts = File::options();
    opts.read(true).write(verify);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts.open(path).ok()?;
    let meta = file.metadata().ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 { return None; }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // The handle belongs to the live file, and info is writable for this call.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
            || info.nNumberOfLinks != 1 || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        {
            return None;
        }
    }
    let size = usize::try_from(meta.len()).ok()?.checked_sub(OVERHEAD)?;
    if size == 0 || size > SHOT_LIMIT * RGBA_BYTES || size % RGBA_BYTES != 0 { return None; }
    if verify { file.try_lock().ok()?; }
    let mut magic = [0; MAGIC.len()];
    file.read_exact(&mut magic).ok()?;
    if &magic != MAGIC { return None; }
    let mut body = Vec::new();
    if verify {
        body.resize(32 + size, 0);
        file.read_exact(&mut body).ok()?;
        let mut checksum = [0; 32];
        file.read_exact(&mut checksum).ok()?;
        if Sha256::digest(&body)[..] != checksum { return None; }
    }
    Some((file, meta, body))
}

/// Up to 100 shot pictures, each 36 × 32 RGBA, without reopening the movie.
/// Missing, old or damaged previews do not invalidate an analysis.
pub fn shot_previews(project: &Path, record: &VisualRecord) -> Vec<Option<Vec<u8>>> {
    let count = record.shots.len().min(SHOT_LIMIT);
    let _guard = INDEX_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    if record.index_version == INDEX_VERSION
        && let Ok(dir) = index_dir(project, &record.asset_id)
        && let Some((file, _, body)) = open_pack(&dir.join("frames").join(PACK_NAME), true)
        && body.len() == 32 + count * RGBA_BYTES && body[..32] == preview_key(record)
    {
        let _ = file.set_modified(std::time::SystemTime::now());
        return body[32..].chunks_exact(RGBA_BYTES).map(|rgba| Some(rgba.to_vec())).collect();
    }
    vec![None; count]
}

fn new_pack(dir: &Path, record: &VisualRecord, pixels: &[u8]) -> Option<Vec<u8>> {
    if pixels.is_empty() || pixels.len() != record.shots.len().min(SHOT_LIMIT) * RGBA_BYTES
        || !plain_directory(dir) { return None; }
    let frames = dir.join("frames");
    if let Err(error) = fs::create_dir(&frames)
        && error.kind() != std::io::ErrorKind::AlreadyExists { return None; }
    if !plain_directory(&frames) { return None; }
    let path = frames.join(PACK_NAME);
    match fs::symlink_metadata(&path) {
        Ok(_) => { open_pack(&path, true)?; }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }
    let mut bytes = Vec::with_capacity(OVERHEAD + pixels.len());
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&preview_key(record));
    bytes.extend_from_slice(pixels);
    let checksum = Sha256::digest(&bytes[MAGIC.len()..]);
    bytes.extend_from_slice(&checksum);
    Some(bytes)
}

// Rebuild the small manifest from complete records. The manifest is derived;
// an interrupted write cannot make a partially generated analysis ready.
fn update_manifest(dir: &Path, previews: Option<(&VisualRecord, &[u8])>, budget: u64) -> Result<(), String> {
    let _guard = INDEX_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    check_index_dir(dir)?;
    let assets = dir.parent().ok_or("invalid index directory")?;
    let root = assets.parent().ok_or("invalid index directory")?;
    let mut entries = Vec::new();
    let mut total = 0u64;
    let mut packed = 0u64;
    let mut current = 0u64;
    let mut candidates = Vec::new();
    for entry in fs::read_dir(assets).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let metadata = entry.metadata().map_err(|error| error.to_string())?;
        if !plain_dir_entry(&metadata) { continue; }
        let asset = entry.path();
        let Ok(probe_bytes) = fs::read(asset.join("probe.json")) else { continue; };
        let Ok(probe) = serde_json::from_slice::<ProbeRecord>(&probe_bytes) else { continue; };
        if probe.index_version != INDEX_VERSION || entry.file_name().to_string_lossy() != probe.asset_id { continue; }
        total = total.saturating_add(probe_bytes.len() as u64);
        let visual = fs::read(asset.join("visual.json")).ok();
        if let Some(bytes) = &visual { total = total.saturating_add(bytes.len() as u64); }
        let ready = visual.as_deref().and_then(|bytes| serde_json::from_slice::<VisualRecord>(bytes).ok())
            .is_some_and(|record| record.index_version == INDEX_VERSION && record.asset_id == probe.asset_id && record.source_sha256 == probe.source_sha256);
        let audio = load_evidence::<AudioEvidence>(&asset, "audio.json", &probe).is_some();
        let speech = load_evidence::<SpeechEvidence>(&asset, "speech.json", &probe).is_some();
        for name in ["audio.json", "speech.json"] {
            if let Ok(info) = fs::metadata(asset.join(name)) { total = total.saturating_add(info.len()); }
        }
        let path = asset.join("frames").join(PACK_NAME);
        if let Some((_, meta, _)) = open_pack(&path, false) {
            packed = packed.saturating_add(meta.len());
            if asset == dir {
                current = meta.len();
            } else if let Ok(used) = meta.modified() {
                candidates.push((used, path, meta.len()));
            }
        }
        entries.push(serde_json::json!({"assetId": probe.asset_id, "sourceSha256": probe.source_sha256, "probe": "ready", "visual": if ready { "ready" } else { "pending" }, "audio": if audio { "ready" } else { "pending" }, "speech": if speech { "ready" } else { "pending" }}));
    }
    // Only the pack for an inactive asset may be discarded. The JSON is
    // authoritative even if it alone exceeds the budget.
    let new = previews.filter(|(_, pixels)| {
        total.saturating_add((OVERHEAD + pixels.len()) as u64) <= budget
    }).and_then(|(record, pixels)| new_pack(dir, record, pixels));
    total = total.saturating_add(packed);
    let replacement = new.as_ref().map_or(current, |bytes| bytes.len() as u64);
    let projected = |total: u64| total.saturating_sub(current).saturating_add(replacement);
    if projected(total) > budget {
        candidates.sort_unstable();
        for (used, path, size) in candidates {
            if projected(total) <= budget { break; }
            if let Some((_file, meta, _)) = open_pack(&path, true)
                && meta.len() == size && meta.modified().ok() == Some(used)
                && fs::remove_file(&path).is_ok()
            {
                total = total.saturating_sub(size);
            }
        }
    }
    if let Some(bytes) = new && projected(total) <= budget {
        let frames = dir.join("frames");
        if plain_directory(&frames) && crate::projects::write_atomic(&frames, &frames.join(PACK_NAME), &bytes).is_ok() {
            total = projected(total);
        }
    }
    entries.sort_by(|a, b| a["assetId"].as_str().cmp(&b["assetId"].as_str()));
    let bytes = serde_json::to_vec_pretty(&serde_json::json!({"indexVersion": INDEX_VERSION, "timeBase": "microseconds", "totalBytes": total, "budgetBytes": budget, "assets": entries})).map_err(|error| error.to_string())?;
    crate::projects::write_atomic(root, &root.join("manifest.json"), &bytes)
}

/// Read a valid cached probe or atomically commit a newly measured record.
/// The bool reports a cache hit. Cancelled or changed inputs never replace the last result.
pub fn analyze_probe(project: &Path, asset_id: &str, source: &Path, cancel: &AtomicBool) -> Result<(ProbeRecord, bool), String> {
    check_cancel(cancel)?;
    let dir = index_dir(project, asset_id)?;
    let path = dir.join("probe.json");
    let mut file = File::open(source).map_err(|e| e.to_string())?;
    let before = identity(&mut file)?;
    if let Ok(bytes) = fs::read(&path)
        && let Ok(record) = serde_json::from_slice::<ProbeRecord>(&bytes)
        && record.index_version == INDEX_VERSION && record.asset_id == asset_id && record.identity == before {
        return Ok((record, true));
    }
    let source_sha256 = full_digest(&mut file, cancel)?;
    let media = concat_media::probe(source).map_err(|e| e.to_string())?;
    let record = ProbeRecord {
        index_version: INDEX_VERSION, asset_id: asset_id.to_owned(), identity: before,
        source_sha256,
        media: MediaEvidence {
            duration_us: media.duration.map(|t| (t.as_f64().max(0.0) * 1_000_000.0).round() as u64),
            dimensions: media.video.as_ref().map(|v| [v.width, v.height]),
            rate: media.video.as_ref().map(|v| v.frame_rate.fps().to_string()),
            audio_streams: media.audio_streams.iter().map(|stream| stream.index).collect(),
        },
    };
    check_cancel(cancel)?;
    // Reopen by path to detect a replacement while probing or hashing.
    let mut current = File::open(source).map_err(|e| e.to_string())?;
    if identity(&mut current)? != record.identity { return Err("material changed during analysis".into()); }
    check_index_dir(&dir)?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec_pretty(&record).map_err(|e| e.to_string())?;
    crate::projects::write_atomic(&dir, &path, &bytes)?;
    update_manifest(&dir, None, INDEX_BUDGET)?;
    Ok((record, false))
}

/// Sampled shot boundaries, in source microseconds. Fingerprints describe a
/// representative frame, and are candidates for comparison, not semantic labels.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShotEvidence {
    /// Inclusive source start, in microseconds.
    pub start_us: u64,
    /// Exclusive source end, in microseconds.
    pub end_us: u64,
    /// Source time of the fingerprint sample.
    pub representative_us: u64,
    /// Optional perceptual hash of a distinctive picture.
    pub fingerprint: Option<u64>,
}

/// A potentially unusable interval. It is never automatically removed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QualityFlag {
    /// Rule that nominated this interval.
    pub code: String,
    /// Inclusive source start, in microseconds.
    pub start_us: u64,
    /// Exclusive source end, in microseconds.
    pub end_us: u64,
}

/// Deterministic visual evidence sampled at two frames per source second.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualRecord {
    /// Visual index format version.
    pub index_version: u32,
    /// Project media identifier.
    pub asset_id: String,
    /// Full source file digest from the probe.
    pub source_sha256: String,
    /// Spacing of the source-time sampling grid.
    pub sample_interval_us: u64,
    /// Number of decoded samples inspected.
    pub sample_count: u64,
    /// Ordered sampled shot ranges.
    pub shots: Vec<ShotEvidence>,
    /// Rule-based quality candidates.
    pub quality_flags: Vec<QualityFlag>,
    /// Whether bright-luma screening was included in this analysis version.
    /// Older visual caches retain useful shots but have no bright-luma evidence.
    #[serde(default)]
    pub bright_luma_checked: bool,
    /// Local low-edge-detail candidates. None means the legacy cache was not screened.
    /// These coarse samples cannot establish optical blur.
    #[serde(default)]
    pub low_edge_candidates: Option<Vec<QualityFlag>>,
    /// Coarse decoded RGB/luma statistics. Older visual caches may lack them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone_summary: Option<VisualToneSummary>,
}

/// Equal-weight statistics over sampled 36x32 RGBA frames, on a 0–255 scale.
/// These are decoded-code-value proxies, not brightness in nits, saturation,
/// a colour space or a grading transform.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualToneSummary {
    pub sample_count: u64,
    pub mean_frame_luma: u8,
    pub min_frame_luma: u8,
    pub max_frame_luma: u8,
    pub mean_frame_contrast: u8,
    pub mean_rgb_spread: u8,
}

impl VisualToneSummary {
    pub(crate) fn valid_for(&self, count: u64) -> bool {
        count > 0 && self.sample_count == count
            && self.min_frame_luma <= self.mean_frame_luma
            && self.mean_frame_luma <= self.max_frame_luma
    }
}

#[derive(Default)]
struct ToneAccumulator {
    count: u64,
    luma: u64,
    min_luma: Option<u8>,
    max_luma: Option<u8>,
    contrast: u64,
    rgb_spread: u64,
}

impl ToneAccumulator {
    fn sample(&mut self, rgba: &[u8], detail: &[u8]) {
        let count = 36 * 32;
        if rgba.len() != count * 4 || detail.len() != count { return; }
        let mut histogram = [0u16; 256];
        let mut luma = 0u32;
        for &pixel in detail {
            histogram[usize::from(pixel)] += 1;
            luma += u32::from(pixel);
        }
        let percentile = |rank: usize| {
            let mut seen = 0usize;
            histogram.iter().position(|&value| {
                seen += usize::from(value);
                seen > rank
            }).unwrap_or(255) as u8
        };
        let mean = (luma / count as u32) as u8;
        let contrast = percentile(count * 9 / 10) - percentile(count / 10);
        let spread: u32 = rgba.chunks_exact(4).map(|pixel| {
            let high = pixel[0].max(pixel[1]).max(pixel[2]);
            let low = pixel[0].min(pixel[1]).min(pixel[2]);
            u32::from(high - low)
        }).sum();
        self.count += 1;
        self.luma += u64::from(mean);
        self.contrast += u64::from(contrast);
        self.rgb_spread += u64::from(spread / count as u32);
        self.min_luma = Some(self.min_luma.map_or(mean, |value| value.min(mean)));
        self.max_luma = Some(self.max_luma.map_or(mean, |value| value.max(mean)));
    }

    fn finish(self) -> Option<VisualToneSummary> {
        (self.count > 0).then(|| VisualToneSummary {
            sample_count: self.count,
            mean_frame_luma: (self.luma / self.count) as u8,
            min_frame_luma: self.min_luma.unwrap(),
            max_frame_luma: self.max_luma.unwrap(),
            mean_frame_contrast: (self.contrast / self.count) as u8,
            mean_rgb_spread: (self.rgb_spread / self.count) as u8,
        })
    }
}

const VISUAL_INTERVAL_US: u64 = 500_000;

fn visual_sample(frame: &concat_core::frame::Frame) -> Vec<u8> {
    frame.pixels().chunks_exact(4).map(|pixel| {
        ((u32::from(pixel[0]) * 77 + u32::from(pixel[1]) * 150 + u32::from(pixel[2]) * 29) >> 8) as u8
    }).collect()
}

fn coarse_luma(detail: &[u8]) -> Vec<u8> {
    (0..8).flat_map(|y| (0..9).map(move |x| {
        let sum: u32 = (0..4).flat_map(|dy| (0..4).map(move |dx| u32::from(detail[(y * 4 + dy) * 36 + x * 4 + dx]))).sum();
        (sum / 16) as u8
    })).collect()
}

fn frozen_frame(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(&a, &b)| a.abs_diff(b) <= 1)
}

fn perceptual_hash(luma: &[u8]) -> Option<u64> {
    // Flat pictures have no distinctive spatial evidence.
    if luma.len() != 72 || luma.iter().min()?.abs_diff(*luma.iter().max()?) < 24 { return None; }
    let mut hash = 0u64;
    for row in luma.chunks_exact(9) {
        for pair in row.windows(2) { hash = (hash << 1) | u64::from(pair[0] > pair[1]); }
    }
    Some(hash)
}

fn distance(a: &[u8], b: &[u8]) -> u32 {
    a.iter().zip(b).map(|(&a, &b)| u32::from(a.abs_diff(b))).sum::<u32>() / a.len().max(1) as u32
}

// A near-white frame is only a review candidate. Snow, slides and graphics
// can be intentionally bright, and low-resolution samples cannot prove
// sensor clipping or recover lost highlight detail.
fn bright_luma_candidate(detail: &[u8]) -> bool {
    !detail.is_empty() && detail.iter().filter(|&&value| value >= 250).count() * 10 >= detail.len() * 9
}

// The strongest 5% of four-neighbour luma curvatures, normalized by
// the frame's robust contrast. Low contrast alone is not edge evidence.
fn low_edge_candidate(detail: &[u8]) -> bool {
    if detail.len() != 36 * 32 { return false; }
    let mut luma = detail.to_vec();
    luma.sort_unstable();
    let contrast = u32::from(luma[luma.len() * 9 / 10] - luma[luma.len() / 10]);
    if contrast < 24 { return false; }

    let mut curvature = Vec::with_capacity(34 * 30);
    for y in 1..31 {
        for x in 1..35 {
            let i = y * 36 + x;
            let center = 4 * i32::from(detail[i]);
            let neighbours = i32::from(detail[i - 1]) + i32::from(detail[i + 1])
                + i32::from(detail[i - 36]) + i32::from(detail[i + 36]);
            curvature.push((center - neighbours).unsigned_abs());
        }
    }
    curvature.sort_unstable_by(|a, b| b.cmp(a));
    let top = curvature.len().div_ceil(20);
    let sum: u32 = curvature[..top].iter().sum();
    sum * 8 <= contrast * top as u32
}

fn finish_flag(flags: &mut Vec<QualityFlag>, code: &str, start: &mut Option<u64>, end: u64, minimum: u64) {
    if let Some(start) = start.take() && end.saturating_sub(start) >= minimum {
        flags.push(QualityFlag { code: code.into(), start_us: start, end_us: end });
    }
}

/// Analyze a video with a small software decoder, retaining the last complete
/// record if cancelled. Shot boundaries are approximate to the sample grid.
pub fn analyze_visual(project: &Path, asset_id: &str, source: &Path, cancel: &AtomicBool) -> Result<(VisualRecord, bool), String> {
    use concat_core::time::{FrameRate, Rational};
    use concat_media::{DecodeOptions, Decoder, FrameSource, HwPolicy};
    let (probe, _) = analyze_probe(project, asset_id, source, cancel)?;
    let dir = index_dir(project, asset_id)?;
    let path = dir.join("visual.json");
    if let Ok(bytes) = fs::read(&path)
        && let Ok(record) = serde_json::from_slice::<VisualRecord>(&bytes)
        && record.index_version == INDEX_VERSION && record.asset_id == asset_id
        && record.source_sha256 == probe.source_sha256 && record.bright_luma_checked
        && record.low_edge_candidates.is_some()
        && (record.sample_count == 0 || record.tone_summary.as_ref().is_some_and(|tone| tone.valid_for(record.sample_count)))
    { return Ok((record, true)); }
    let mut record = VisualRecord { index_version: INDEX_VERSION, asset_id: asset_id.into(), source_sha256: probe.source_sha256.clone(), sample_interval_us: VISUAL_INTERVAL_US, sample_count: 0, shots: Vec::new(), quality_flags: Vec::new(), bright_luma_checked: true, low_edge_candidates: None, tone_summary: None };
    let mut tone = ToneAccumulator::default();
    let mut pixels = Vec::new();
    let mut low_edge_candidates = Vec::new();
    if probe.media.dimensions.is_some() {
        let mut decoder = Decoder::open(source, &DecodeOptions { size: Some((36, 32)), frame_rate: Some(FrameRate::new(Rational::new(2, 1))), hardware: HwPolicy::Software, threads: 1, ..Default::default() }).map_err(|e| e.to_string())?;
        let mut previous: Option<Vec<u8>> = None;
        let mut shot: Option<ShotEvidence> = None;
        let mut dark = None;
        let mut bright = None;
        let mut low_edge = None;
        let mut freeze = None;
        let mut previous_detail: Option<Vec<u8>> = None;
        let mut freeze_anchor: Option<Vec<u8>> = None;
        let mut end = 0;
        loop {
            check_cancel(cancel)?;
            let Some(frame) = decoder.next_frame().map_err(|e| e.to_string())? else { break; };
            let at = decoder.position().map(|p| (p.as_f64().max(0.0) * 1_000_000.0).round() as u64).unwrap_or(record.sample_count * VISUAL_INTERVAL_US);
            if probe.media.duration_us.is_some_and(|duration| at >= duration) { break; }
            let detail = visual_sample(&frame);
            tone.sample(frame.pixels(), &detail);
            let luma = coarse_luma(&detail);
            let difference = previous.as_ref().map(|last| distance(last, &luma));
            if shot.is_none() || difference.is_some_and(|value| value >= 45) {
                if let Some(mut previous_shot) = shot.take() { previous_shot.end_us = at; record.shots.push(previous_shot); }
                shot = Some(ShotEvidence { start_us: at, end_us: at, representative_us: at, fingerprint: perceptual_hash(&luma) });
            }
            if let Some(current) = shot.as_mut() && current.fingerprint.is_none() {
                if let Some(hash) = perceptual_hash(&luma) { current.fingerprint = Some(hash); current.representative_us = at; }
            }
            // Reuse exactly the frame chosen by the existing fingerprint logic,
            // including a later distinctive frame that supersedes a flat one.
            let row = record.shots.len();
            if row < SHOT_LIMIT && shot.as_ref().is_some_and(|s| s.representative_us == at)
                && frame.pixels().len() == RGBA_BYTES
            {
                pixels.resize((row + 1) * RGBA_BYTES, 0);
                pixels[row * RGBA_BYTES..].copy_from_slice(frame.pixels());
            }
            let mean = luma.iter().map(|&value| u32::from(value)).sum::<u32>() / luma.len().max(1) as u32;
            if mean <= 16 { dark.get_or_insert(at); } else { finish_flag(&mut record.quality_flags, "dark", &mut dark, at, 1_000_000); }
            if bright_luma_candidate(&detail) {
                bright.get_or_insert(at);
            } else {
                finish_flag(&mut record.quality_flags, "bright-luma", &mut bright, at, 1_000_000);
            }
            if low_edge_candidate(&detail) {
                low_edge.get_or_insert(at);
            } else {
                finish_flag(&mut low_edge_candidates, "low-edge-detail", &mut low_edge, at, 1_000_000);
            }
            let same = previous_detail.as_ref().is_some_and(|last| frozen_frame(last, &detail))
                && freeze_anchor.as_ref().is_none_or(|anchor| frozen_frame(anchor, &detail));
            if same {
                freeze.get_or_insert(at.saturating_sub(VISUAL_INTERVAL_US));
                if freeze_anchor.is_none() { freeze_anchor = previous_detail.clone(); }
            } else {
                finish_flag(&mut record.quality_flags, "freeze", &mut freeze, at, 2_000_000);
                freeze_anchor = None;
            }
            previous_detail = Some(detail);
            previous = Some(luma);
            record.sample_count += 1;
            end = at.saturating_add(VISUAL_INTERVAL_US).min(probe.media.duration_us.unwrap_or(u64::MAX));
        }
        if let Some(mut shot) = shot { shot.end_us = end; record.shots.push(shot); }
        finish_flag(&mut record.quality_flags, "dark", &mut dark, end, 1_000_000);
        finish_flag(&mut record.quality_flags, "bright-luma", &mut bright, end, 1_000_000);
        finish_flag(&mut record.quality_flags, "freeze", &mut freeze, end, 2_000_000);
        finish_flag(&mut low_edge_candidates, "low-edge-detail", &mut low_edge, end, 1_000_000);
    }
    record.low_edge_candidates = Some(low_edge_candidates);
    record.tone_summary = tone.finish().filter(|summary| summary.valid_for(record.sample_count));
    check_cancel(cancel)?;
    if identity(&mut File::open(source).map_err(|e| e.to_string())?)? != probe.identity { return Err("material changed during visual analysis".into()); }
    let bytes = serde_json::to_vec_pretty(&record).map_err(|e| e.to_string())?;
    check_index_dir(&dir)?;
    crate::projects::write_atomic(&dir, &path, &bytes)?;
    update_manifest(&dir, Some((&record, &pixels)), INDEX_BUDGET)?;
    Ok((record, false))
}

/// Locate a source interval on a placed clip, accounting for trim and speed.
pub fn source_interval_on_clip(clip: &concat_project::model::Clip, start_us: u64, end_us: u64) -> Option<(f64, f64)> {
    if end_us <= start_us {
        return None;
    }
    let relative = |at| at as f64 / 1_000_000.0 - clip.source_start;
    concat_project::ducking::timeline_spans(clip, &[(relative(start_us), relative(end_us))]).into_iter().next()
}

/// Locate a source point on a placed clip, excluding its exclusive end.
pub fn source_point_on_clip(clip: &concat_project::model::Clip, at_us: u64) -> Option<f64> {
    if at_us as f64 / 1_000_000.0 < clip.source_start {
        return None;
    }
    source_interval_on_clip(clip, at_us, at_us.checked_add(1)?).map(|(start, _)| start)
}

/// Source audio facts measured without changing the original file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioEvidence {
    /// The file's actual demuxer stream index, absent when there is no audio.
    pub stream: Option<u32>,
    /// Decoded audio duration in microseconds.
    pub duration_us: Option<u64>,
    /// Integrated EBU R128 loudness, unavailable for silence and short clips.
    pub integrated_lufs: Option<f64>,
    /// Linear peak amplitude before clipping.
    pub sample_peak: Option<f64>,
    /// Number of samples near full scale.
    pub suspect_samples: u64,
    /// Detected recurring tempo, absent where no reliable pulse was found.
    pub bpm: Option<f64>,
    /// Observed beat times in source microseconds.
    pub beats_us: Vec<u64>,
}

/// One recognized word range: character offsets refer to the segment text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeechWord {
    /// Beginning character offset.
    pub first: usize,
    /// Exclusive end character offset.
    pub end: usize,
    /// Source start in microseconds.
    pub start_us: u64,
    /// Exclusive source end in microseconds.
    pub end_us: u64,
}

/// Local speech evidence, never used as an automatic edit without review.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeechSegment {
    /// Source start in microseconds.
    pub start_us: u64,
    /// Exclusive source end in microseconds.
    pub end_us: u64,
    /// Recognizer output.
    pub text: String,
    /// Only recognizer-aligned ranges.
    pub words: Vec<SpeechWord>,
}

/// A model-specific transcription. The model identity invalidates cached speech.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeechEvidence {
    /// Selected audio stream.
    pub stream: u32,
    /// Installed model identifier.
    pub model_id: String,
    /// Full digest of the model used in this transcription.
    pub model_sha256: String,
    /// Cheap identity of the model file for cache validation.
    pub model_identity: SourceIdentity,
    /// Requested language, or auto detection.
    pub language: Option<String>,
    /// Source-aligned recognized segments.
    pub segments: Vec<SpeechSegment>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexedEvidence<T> {
    index_version: u32,
    asset_id: String,
    source_sha256: String,
    result: T,
}

fn load_evidence<T: serde::de::DeserializeOwned>(dir: &Path, name: &str, probe: &ProbeRecord) -> Option<T> {
    let record: IndexedEvidence<T> = serde_json::from_slice(&fs::read(dir.join(name)).ok()?).ok()?;
    (record.index_version == INDEX_VERSION && record.asset_id == probe.asset_id && record.source_sha256 == probe.source_sha256).then_some(record.result)
}

fn save_evidence<T: Serialize>(project: &Path, source: &Path, probe: &ProbeRecord, name: &str, result: &T, cancel: &AtomicBool) -> Result<(), String> {
    check_cancel(cancel)?;
    if identity(&mut File::open(source).map_err(|e| e.to_string())?)? != probe.identity { return Err("material changed during audio analysis".into()); }
    let dir = index_dir(project, &probe.asset_id)?;
    let record = IndexedEvidence { index_version: INDEX_VERSION, asset_id: probe.asset_id.clone(), source_sha256: probe.source_sha256.clone(), result };
    let bytes = serde_json::to_vec_pretty(&record).map_err(|e| e.to_string())?;
    crate::projects::write_atomic(&dir, &dir.join(name), &bytes)?;
    update_manifest(&dir, None, INDEX_BUDGET)
}

/// Load cached audio analysis for an already validated probe.
pub fn cached_audio(project: &Path, probe: &ProbeRecord) -> Option<AudioEvidence> {
    load_evidence(&index_dir(project, &probe.asset_id).ok()?, "audio.json", probe)
}

/// Atomically store source audio evidence.
pub fn save_audio(project: &Path, source: &Path, probe: &ProbeRecord, result: &AudioEvidence, cancel: &AtomicBool) -> Result<(), String> {
    save_evidence(project, source, probe, "audio.json", result, cancel)
}

/// Load transcription evidence for an already validated probe.
pub fn cached_speech(project: &Path, probe: &ProbeRecord) -> Option<SpeechEvidence> {
    load_evidence(&index_dir(project, &probe.asset_id).ok()?, "speech.json", probe)
}

/// Atomically store locally recognized speech evidence.
pub fn save_speech(project: &Path, source: &Path, probe: &ProbeRecord, result: &SpeechEvidence, cancel: &AtomicBool) -> Result<(), String> {
    save_evidence(project, source, probe, "speech.json", result, cancel)
}

/// An inexpensive source or model fingerprint.
pub fn file_identity(path: &Path) -> Result<SourceIdentity, String> {
    identity(&mut File::open(path).map_err(|e| e.to_string())?)
}

/// Compute a full digest with cancellation, used to identify model weights.
pub fn file_digest(path: &Path, cancel: &AtomicBool) -> Result<String, String> {
    full_digest(&mut File::open(path).map_err(|e| e.to_string())?, cancel)
}

/// Validate an existing probe without decoding or indexing a missing asset.
pub fn cached_probe(project: &Path, asset_id: &str, source: &Path) -> Option<ProbeRecord> {
    let dir = index_dir(project, asset_id).ok()?;
    let probe: ProbeRecord = serde_json::from_slice(&fs::read(dir.join("probe.json")).ok()?).ok()?;
    (probe.index_version == INDEX_VERSION && probe.asset_id == asset_id
        && file_identity(source).ok()? == probe.identity).then_some(probe)
}

/// Read existing visual evidence only when its current source still matches
/// the probe identity. Does not trigger another asset's decoding or hashing.
pub fn cached_visual(project: &Path, asset_id: &str, source: &Path) -> Option<VisualRecord> {
    let probe = cached_probe(project, asset_id, source)?;
    let dir = index_dir(project, asset_id).ok()?;
    let visual: VisualRecord = serde_json::from_slice(&fs::read(dir.join("visual.json")).ok()?).ok()?;
    (visual.index_version == INDEX_VERSION && visual.asset_id == asset_id && visual.source_sha256 == probe.source_sha256).then_some(visual)
}

const DIRECTOR_SHORTLIST_LIMIT: usize = 24;
const DIRECTOR_MIN_SHOT_US: u64 = 500_000;

/// Keep usable source ranges, including those after a short bad section in a shot.
/// A shortlist is a suggestion; it never edits the project.
fn director_shortlist(
    visual: &VisualRecord,
    duration_us: Option<u64>,
    clips: &[&concat_project::model::Clip],
) -> serde_json::Value {
    use serde_json::json;
    let mut blocked: Vec<_> = visual.quality_flags.iter()
        .filter(|flag| matches!(flag.code.as_str(), "dark" | "freeze") && flag.end_us > flag.start_us)
        .map(|flag| (flag.start_us, flag.end_us)).collect();
    blocked.sort_unstable();
    let mut merged = Vec::<(u64,u64)>::new();
    for (start,end) in blocked {
        if let Some(last) = merged.last_mut().filter(|last| start <= last.1) {
            last.1 = last.1.max(end);
        } else {
            merged.push((start,end));
        }
    }
    let mut ranges = Vec::new();
    for (index, shot) in visual.shots.iter().enumerate() {
        let end = shot.end_us.min(duration_us.unwrap_or(u64::MAX));
        let mut start = shot.start_us;
        if end <= start { continue; }
        let first = merged.partition_point(|&(_,bad_end)| bad_end <= start);
        for &(bad_start, bad_end) in &merged[first..] {
            if bad_end <= start { continue; }
            if bad_start >= end { break; }
            if bad_start.saturating_sub(start) >= DIRECTOR_MIN_SHOT_US {
                ranges.push((index, start, bad_start));
            }
            start = start.max(bad_end);
            if start >= end { break; }
        }
        if end.saturating_sub(start) >= DIRECTOR_MIN_SHOT_US {
            ranges.push((index, start, end));
        }
    }
    let total = ranges.len();
    let mut fingerprints = Vec::<u64>::new();
    let count = total.min(DIRECTOR_SHORTLIST_LIMIT);
    let shortlist: Vec<_> = (0..count).map(|i| {
        // Spread the bounded list across the whole source rather than taking only its opening.
        let at = if count == 1 { 0 } else { i * (total - 1) / (count - 1) };
        let (index, start, end) = ranges[at];
        let shot = &visual.shots[index];
        let representative = (start..end).contains(&shot.representative_us).then_some(shot.representative_us);
        let fingerprint = representative.and(shot.fingerprint);
        let similar = fingerprint.is_some_and(|value| fingerprints.iter()
            .any(|prior| (*prior ^ value).count_ones() <= 6));
        if let Some(value) = fingerprint { fingerprints.push(value); }
        let placements: Vec<_> = clips.iter()
            .filter(|clip| clip.media_id == visual.asset_id && clip.kind == concat_project::model::ClipKind::Video)
            .filter_map(|clip| source_interval_on_clip(clip, start, end).map(|(a,b)| {
                json!({"clipId":clip.id,"start":a,"end":b})
            }))
            .take(4).collect();
        json!({"shotIndex":index,"startUs":start,"endUs":end,
               "representativeUs":representative,"possibleSimilarToEarlier":similar,
               "timelinePlacements":placements})
    }).collect();
    json!({"eligibleRangeCount":total,"ranges":shortlist})
}
/// Attach bounded, numeric analysis that already exists for the advertised media.
/// Raw frames, speech, paths, and source fingerprints are never included.
pub fn attach_director_evidence(
    folder: &Path,
    media: &[concat_project::model::MediaItem],
    clips: &[&concat_project::model::Clip],
    timeline: &mut serde_json::Value,
) {
    use serde_json::json;
    let Some(items) = timeline["media"].as_array() else { return };
    let clip_ids: std::collections::HashSet<_> = timeline["timelines"][0]["clips"]
        .as_array().into_iter().flatten().filter_map(|item| item["id"].as_str()).collect();
    let visible_clips: Vec<_> = clips.iter().copied().filter(|clip| clip_ids.contains(clip.id.as_str())).collect();
    let mut records = Vec::new();
    for item in items.iter().take(128) {
        let Some(id) = item["id"].as_str() else { continue };
        let Some(source) = media.iter().find(|source| source.id == id) else { continue };
        let path = Path::new(&source.path);
        let Some(probe) = cached_probe(folder, id, path) else { continue };
        let mut row = json!({"mediaId": id});
        if let Some(visual) = cached_visual(folder, id, path) {
            let shots: Vec<_> = visual.shots.iter().take(24)
                .map(|s| json!([s.start_us, s.end_us, s.representative_us])).collect();
            let flags: Vec<_> = visual.quality_flags.iter()
                .filter(|flag| matches!(flag.code.as_str(), "dark" | "freeze" | "bright-luma"))
                .take(24).map(|f| json!([f.code, f.start_us, f.end_us])).collect();
            row["visual"] = json!({
                "sampleIntervalUs": visual.sample_interval_us,
                "brightLumaChecked": visual.bright_luma_checked,
                "shotCount": visual.shots.len(), "shots": shots,
                "qualityFlagCount": visual.quality_flags.len(), "qualityFlags": flags,
                "shortlist": director_shortlist(&visual, probe.media.duration_us, &visible_clips)
            });
        }
        if let Some(audio) = cached_audio(folder, &probe) {
            row["audio"] = json!({
                "integratedLufs": audio.integrated_lufs, "samplePeak": audio.sample_peak,
                "bpm": audio.bpm, "beatCount": audio.beats_us.len(),
                "beatsUs": audio.beats_us.iter().take(32).collect::<Vec<_>>()
            });
        }
        if row.get("visual").is_some() || row.get("audio").is_some() {
            records.push(row);
        }
    }
    let advertised_media_count = items.len();
    timeline["materialContext"]["indexedSources"] = json!({
        "timeBase": "sourceMicroseconds",
        "advertisedMediaCount": advertised_media_count,
        "records": records
    });
}
/// Match distinctive representative frames within a small Hamming distance.
/// The returned indices identify approximate visual candidates only.
pub fn similar_shots(a: &VisualRecord, b: &VisualRecord) -> Vec<(usize, usize, u32)> {
    let mut matches = Vec::new();
    let same_asset = a.asset_id == b.asset_id && a.source_sha256 == b.source_sha256;
    for (j, right) in b.shots.iter().enumerate() {
        let Some(right) = right.fingerprint else { continue; };
        let best = a.shots.iter().enumerate().filter(|(i, _)| !same_asset || *i < j)
            .filter_map(|(i, left)| Some((i, (left.fingerprint? ^ right).count_ones())))
            .filter(|(_, bits)| *bits <= 6).min_by_key(|(_, bits)| *bits);
        if let Some((i, bits)) = best { matches.push((i, j, bits)); }
    }
    matches
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shot_fixture(project: &Path, id: &str, count: usize) -> (PathBuf, VisualRecord) {
        let dir = index_dir(project, id).unwrap();
        fs::create_dir_all(&dir).unwrap();
        let record = VisualRecord {
            index_version: INDEX_VERSION, asset_id: id.into(), source_sha256: "a".repeat(64),
            sample_interval_us: VISUAL_INTERVAL_US, sample_count: count as u64,
            shots: (0..count as u64).map(|i| ShotEvidence {
                start_us: i, end_us: i + 1, representative_us: i, fingerprint: None,
            }).collect(),
            quality_flags: Vec::new(),
            bright_luma_checked: true,
            low_edge_candidates: Some(Vec::new()),
            tone_summary: None,
        };
        let probe = serde_json::json!({
            "indexVersion": INDEX_VERSION, "assetId": id, "sourceSha256": record.source_sha256,
            "identity": {"bytes": 1, "sampleSha256": "test"}, "media": {"audioStreams": []},
        });
        fs::write(dir.join("probe.json"), probe.to_string()).unwrap();
        fs::write(dir.join("visual.json"), serde_json::to_vec(&record).unwrap()).unwrap();
        (dir, record)
    }

    #[test]
    fn coarse_tone_measurements_track_luma_contrast_and_rgb_spread() {
        let count = 36 * 32;
        let mut tones = ToneAccumulator::default();
        assert!(ToneAccumulator::default().finish().is_none());
        let black = [0, 0, 0, 255].repeat(count);
        tones.sample(&black, &vec![0; count]);
        let rgba: Vec<_> = (0..count).flat_map(|i| {
            if i % 2 == 0 { [255, 0, 0, 255] } else { [255, 255, 255, 255] }
        }).collect();
        let detail: Vec<_> = (0..count).map(|i| if i % 2 == 0 {76} else {255}).collect();
        tones.sample(&rgba, &detail);
        let tone = tones.finish().unwrap();
        assert_eq!(tone.sample_count, 2);
        assert_eq!(tone.mean_frame_luma, 82);
        assert_eq!(tone.min_frame_luma, 0);
        assert_eq!(tone.max_frame_luma, 165);
        assert_eq!(tone.mean_frame_contrast, 89);
        assert_eq!(tone.mean_rgb_spread, 63);
        assert!(tone.valid_for(2));
        assert!(!tone.valid_for(3));
    }

    #[test]
    fn low_edge_candidates_distinguish_sharp_steps_and_smooth_gradients() {
        let sharp: Vec<u8> = (0..36 * 32).map(|i| if i % 36 < 18 { 20 } else { 230 }).collect();
        let smooth: Vec<u8> = (0..36 * 32).map(|i| 20 + (i % 36) as u8 * 6).collect();
        assert!(!low_edge_candidate(&sharp));
        assert!(low_edge_candidate(&smooth));
        assert!(!low_edge_candidate(&[128; 36 * 32]));
        assert!(!low_edge_candidate(&[]));
        let mut flags = Vec::new();
        finish_flag(&mut flags, "low-edge-detail", &mut Some(0), 500_000, 1_000_000);
        assert!(flags.is_empty());
        finish_flag(&mut flags, "low-edge-detail", &mut Some(0), 1_000_000, 1_000_000);
        assert_eq!(flags[0].end_us, 1_000_000);

        let temp = tempfile::tempdir().unwrap();
        let (_, record) = shot_fixture(temp.path(), "m1", 1);
        let mut wire = serde_json::to_value(record).unwrap();
        wire.as_object_mut().unwrap().remove("lowEdgeCandidates");
        let legacy: VisualRecord = serde_json::from_value(wire).unwrap();
        assert!(legacy.low_edge_candidates.is_none());
        assert_eq!(legacy.shots.len(), 1);
    }

    #[test]
    #[ignore = "requires a four-second local sharp-step/smooth-gradient fixture"]
    fn low_edge_fixture_marks_only_smooth_section_and_upgrades_legacy_cache() {
        let file = std::env::var_os("BOBBYCAT_LOW_EDGE_FIXTURE").expect("fixture path");
        let source = Path::new(&file);
        let root = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let (first, hit) = analyze_visual(root.path(), "m1", source, &cancel).unwrap();
        assert!(!hit && first.sample_count == 8);
        let tone = first.tone_summary.as_ref().expect("real decoded tone");
        assert!(tone.valid_for(8));
        assert!(tone.mean_frame_contrast > 100);
        assert!(tone.mean_rgb_spread < 5);
        assert_eq!(first.low_edge_candidates.as_deref(), Some(&[
            QualityFlag { code: "low-edge-detail".into(), start_us: 2_000_000, end_us: 4_000_000 }
        ][..]));

        let result_path = index_dir(root.path(), "m1").unwrap().join("visual.json");
        let completed = fs::read(&result_path).unwrap();
        let mut legacy: serde_json::Value = serde_json::from_slice(&completed).unwrap();
        legacy.as_object_mut().unwrap().remove("lowEdgeCandidates");
        legacy.as_object_mut().unwrap().remove("toneSummary");
        let legacy = serde_json::to_vec_pretty(&legacy).unwrap();
        fs::write(&result_path, &legacy).unwrap();
        assert!(cached_visual(root.path(), "m1", source).unwrap().low_edge_candidates.is_none());
        cancel.store(true, Ordering::Relaxed);
        assert!(analyze_visual(root.path(), "m1", source, &cancel).is_err());
        assert_eq!(fs::read(&result_path).unwrap(), legacy);
        cancel.store(false, Ordering::Relaxed);
        let (updated, hit) = analyze_visual(root.path(), "m1", source, &cancel).unwrap();
        assert!(!hit && updated == first);
        assert_eq!(fs::read(&result_path).unwrap(), completed);
        let (cached, hit) = analyze_visual(root.path(), "m1", source, &cancel).unwrap();
        assert!(hit && cached == first);
    }

    #[test]
    fn bright_luma_screening_threshold_and_legacy_cache_are_explicit() {
        assert!(!bright_luma_candidate(&[]));
        assert!(!bright_luma_candidate(&[249; 100]));
        let mut sample = vec![250; 90];
        sample.resize(100, 0);
        assert!(bright_luma_candidate(&sample));
        sample[89] = 249;
        assert!(!bright_luma_candidate(&sample));
        let mut flags = Vec::new();
        finish_flag(&mut flags, "bright-luma", &mut Some(0), 500_000, 1_000_000);
        assert!(flags.is_empty());
        finish_flag(&mut flags, "bright-luma", &mut Some(0), 1_000_000, 1_000_000);
        assert_eq!(flags[0].code, "bright-luma");

        let temp = tempfile::tempdir().unwrap();
        let (_, record) = shot_fixture(temp.path(), "m1", 1);
        let mut wire = serde_json::to_value(record).unwrap();
        wire.as_object_mut().unwrap().remove("brightLumaChecked");
        let legacy: VisualRecord = serde_json::from_value(wire).unwrap();
        assert!(!legacy.bright_luma_checked);
        assert_eq!(legacy.shots.len(), 1);
    }

    #[test]
    fn bright_luma_candidates_do_not_exclude_otherwise_eligible_shots() {
        let temp = tempfile::tempdir().unwrap();
        let (_, mut visual) = shot_fixture(temp.path(), "m1", 1);
        visual.shots[0].end_us = 4_000_000;
        visual.quality_flags.push(QualityFlag {
            code: "bright-luma".into(), start_us: 0, end_us: 4_000_000,
        });
        let report = director_shortlist(&visual, Some(4_000_000), &[]);
        assert_eq!(report["eligibleRangeCount"], 1);
    }

    #[test]
    fn director_shortlist_excludes_bad_intervals_and_maps_trimmed_clips() {
        use concat_project::model::{Clip, ClipKind};
        let temp = tempfile::tempdir().unwrap();
        let (_, mut visual) = shot_fixture(temp.path(), "m1", 3);
        for (i, shot) in visual.shots.iter_mut().enumerate() {
            shot.start_us = i as u64 * 4_000_000;
            shot.end_us = shot.start_us + 4_000_000;
            shot.representative_us = shot.start_us + 1_000_000;
            shot.fingerprint = Some(0x123456789abcdef0);
        }
        visual.quality_flags = vec![
            QualityFlag { code: "freeze".into(), start_us: 5_000_000, end_us: 8_000_000 },
            QualityFlag { code: "dark".into(), start_us: 2_000_000, end_us: 3_000_000 },
            QualityFlag { code: "dark".into(), start_us: 2_500_000, end_us: 3_500_000 },
        ];
        let mut clip = Clip::blank("c1", "t1", ClipKind::Video, "source", 10.0, 4.0);
        clip.media_id = "m1".into();
        clip.source_start = 1.0;
        clip.speed = 2.0;
        let result = director_shortlist(&visual, Some(11_000_000), &[&clip]);
        let rows = result["ranges"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0]["startUs"], 0);
        assert_eq!(rows[0]["endUs"], 2_000_000);
        assert!((rows[0]["timelinePlacements"][0]["start"].as_f64().unwrap() - 10.0).abs() < 1e-8);
        assert!((rows[0]["timelinePlacements"][0]["end"].as_f64().unwrap() - 10.5).abs() < 1e-8);
        assert_eq!(rows[1]["startUs"], 3_500_000);
        assert_eq!(rows[1]["endUs"], 4_000_000);
        assert!(rows[1]["representativeUs"].is_null());
        assert_eq!(rows[2]["startUs"], 4_000_000);
        assert_eq!(rows[2]["endUs"], 5_000_000);
        assert_eq!(rows[3]["endUs"], 11_000_000);
        assert_eq!(rows[3]["possibleSimilarToEarlier"], true);
        assert!(!result.to_string().contains("123456789abcdef0"));
    }

    #[test]
    fn director_shortlist_covers_late_shots_with_bounded_output() {
        let temp = tempfile::tempdir().unwrap();
        let (_, mut visual) = shot_fixture(temp.path(), "m1", 100);
        for (i, shot) in visual.shots.iter_mut().enumerate() {
            shot.start_us = i as u64 * 1_000_000;
            shot.end_us = shot.start_us + 1_000_000;
            shot.representative_us = shot.start_us + 500_000;
        }
        let result = director_shortlist(&visual, None, &[]);
        let rows = result["ranges"].as_array().unwrap();
        assert_eq!(result["eligibleRangeCount"], 100);
        assert_eq!(rows.len(), DIRECTOR_SHORTLIST_LIMIT);
        assert_eq!(rows.first().unwrap()["shotIndex"], 0);
        assert_eq!(rows.last().unwrap()["shotIndex"], 99);
        assert!(rows.iter().all(|row| row["possibleSimilarToEarlier"] == false));
    }

    #[test]    fn director_evidence_is_bounded_and_excludes_stale_sources() {
        use concat_project::model::MediaItem;
        use serde_json::json;
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().canonicalize().unwrap();
        let source = folder.join("private-source.mov");
        fs::write(&source, b"example source content").unwrap();
        let (dir, mut visual) = shot_fixture(&folder, "m1", 30);
        let mut probe: ProbeRecord =
            serde_json::from_slice(&fs::read(dir.join("probe.json")).unwrap()).unwrap();
        probe.identity = file_identity(&source).unwrap();
        fs::write(dir.join("probe.json"), serde_json::to_vec(&probe).unwrap()).unwrap();
        visual.quality_flags.push(QualityFlag {
            code: "dark".into(), start_us: 0, end_us: 1_000_000,
        });
        visual.low_edge_candidates = Some(vec![QualityFlag {
            code: "low-edge-detail".into(), start_us: 0, end_us: 1_000_000,
        }]);
        fs::write(dir.join("visual.json"), serde_json::to_vec(&visual).unwrap()).unwrap();
        let media = vec![MediaItem { id: "m1".into(), path: source.to_string_lossy().into(), ..Default::default() }];
        let mut context = json!({"media":[{"id":"m1"},{"id":"missing"}],"materialContext":{"frameEvidence":"unavailable"}});
        attach_director_evidence(&folder, &media, &[], &mut context);
        let indexed = &context["materialContext"]["indexedSources"];
        assert_eq!(indexed["advertisedMediaCount"], 2);
        assert_eq!(indexed["records"][0]["visual"]["shotCount"], 30);
        assert_eq!(indexed["records"][0]["visual"]["shots"].as_array().unwrap().len(), 24);
        assert_eq!(indexed["records"][0]["visual"]["qualityFlags"][0][0], "dark");
        assert_eq!(indexed["records"][0]["visual"]["qualityFlagCount"], 1);
        assert!(!context.to_string().contains("low-edge-detail"));
        assert!(!context.to_string().contains("lowEdgeCandidates"));
        assert_eq!(context["materialContext"]["frameEvidence"], "unavailable");
        assert!(!context.to_string().contains("private-source"));
        assert!(!context.to_string().contains("sourceSha256"));
        fs::write(&source, b"changed content").unwrap();
        attach_director_evidence(&folder, &media, &[], &mut context);
        assert!(context["materialContext"]["indexedSources"]["records"].as_array().unwrap().is_empty());
    }
    #[test]
    fn shot_previews_are_bounded_and_bound_to_the_analysis() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().canonicalize().unwrap();
        let (dir, mut record) = shot_fixture(&project, "m1", 101);
        assert_eq!(shot_previews(&project, &record), vec![None; 100]);
        let pixels: Vec<_> = (0..100u8).flat_map(|i| std::iter::repeat_n(i, RGBA_BYTES)).collect();
        update_manifest(&dir, Some((&record, &pixels)), INDEX_BUDGET).unwrap();
        let images = shot_previews(&project, &record);
        assert_eq!(images.len(), 100);
        for (i, image) in images.iter().enumerate() {
            assert_eq!(image.as_ref().unwrap(), &vec![i as u8; RGBA_BYTES]);
        }
        record.shots[0].representative_us += 1;
        assert_eq!(shot_previews(&project, &record), vec![None; 100]);
        record.shots[0].representative_us -= 1;
        record.source_sha256 = "b".repeat(64);
        assert_eq!(shot_previews(&project, &record), vec![None; 100]);
    }

    #[test]
    fn shot_cache_reclaims_least_recently_read_pack_and_reports_actual_bytes() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().canonicalize().unwrap();
        let (a, first) = shot_fixture(&project, "m1", 1);
        let (b, second) = shot_fixture(&project, "m2", 1);
        let (c, third) = shot_fixture(&project, "m3", 1);
        let pixels = vec![3; RGBA_BYTES];
        let manifest = a.parent().unwrap().parent().unwrap().join("manifest.json");
        let read = || serde_json::from_slice::<serde_json::Value>(&fs::read(&manifest).unwrap()).unwrap();
        update_manifest(&c, None, INDEX_BUDGET).unwrap();
        assert_eq!(read()["budgetBytes"], 524_288_000);
        let records = read()["totalBytes"].as_u64().unwrap();
        let pack = (RGBA_BYTES + OVERHEAD) as u64;
        let budget = records + 2 * pack;
        let path = |dir: &Path| dir.join("frames").join(PACK_NAME);
        for (dir, record, age) in [(&a, &first, 1), (&b, &second, 2)] {
            update_manifest(dir, Some((record, &pixels)), budget).unwrap();
            File::options().write(true).open(path(dir)).unwrap()
                .set_modified(UNIX_EPOCH + std::time::Duration::from_secs(age)).unwrap();
        }
        assert_eq!(read()["totalBytes"], budget);
        assert_eq!(shot_previews(&project, &first), vec![Some(pixels.clone())]);
        update_manifest(&c, Some((&third, &pixels)), budget).unwrap();
        assert!(path(&a).exists() && !path(&b).exists() && path(&c).exists());
        assert_eq!(shot_previews(&project, &second), vec![None]);
        assert_eq!(read()["totalBytes"], budget);
        assert_eq!(read()["assets"][1]["visual"], "ready");
        // Protect the currently analysed asset even under pressure.
        update_manifest(&a, None, records).unwrap();
        assert!(path(&a).exists() && !path(&c).exists());
        assert_eq!(read()["totalBytes"], records + pack);
        update_manifest(&b, Some((&second, &pixels)), records).unwrap();
        assert!(!path(&b).exists());
        assert_eq!(read()["totalBytes"], records);
        for dir in [&a, &b, &c] {
            assert!(dir.join("probe.json").is_file() && dir.join("visual.json").is_file());
        }
    }

    #[test]
    fn shot_cache_accounts_for_a_smaller_replacement_before_evicting() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().canonicalize().unwrap();
        let (a, mut record) = shot_fixture(&project, "m1", 2);
        let (b, cold) = shot_fixture(&project, "m2", 1);
        let probe_path = a.join("probe.json");
        let visual = a.join("visual.json");
        let manifest = a.parent().unwrap().parent().unwrap().join("manifest.json");
        let total = || serde_json::from_slice::<serde_json::Value>(&fs::read(&manifest).unwrap())
            .unwrap()["totalBytes"].as_u64().unwrap();
        let mut probe: ProbeRecord = serde_json::from_slice(&fs::read(&probe_path).unwrap()).unwrap();
        probe.media.dimensions = Some([1920, 1080]);
        probe.media.duration_us = Some(10_000_000);
        fs::write(&probe_path, serde_json::to_vec_pretty(&probe).unwrap()).unwrap();
        record.sample_count = 20;
        record.shots[0].end_us = 5_000_000;
        record.shots[1] = ShotEvidence {
            start_us: 5_000_000, end_us: 10_000_000, representative_us: 5_000_000, fingerprint: None,
        };
        let old = serde_json::to_vec_pretty(&record).unwrap();
        fs::write(&visual, &old).unwrap();
        let pixels = vec![2; RGBA_BYTES];
        update_manifest(&b, Some((&cold, &pixels)), INDEX_BUDGET).unwrap();
        update_manifest(&a, Some((&record, &pixels.repeat(2))), INDEX_BUDGET).unwrap();
        let budget = total();

        // Replacing the source writes the probe first, with the old visual still on disk.
        probe.identity.sample_sha256 = "next".into();
        probe.source_sha256 = "b".repeat(64);
        fs::write(&probe_path, serde_json::to_vec_pretty(&probe).unwrap()).unwrap();
        update_manifest(&a, None, budget).unwrap();
        assert_eq!(total(), budget);

        // One dark, frozen shot has more JSON evidence but saves one full RGBA frame.
        record.source_sha256 = probe.source_sha256;
        record.shots.truncate(1);
        record.shots[0].end_us = 10_000_000;
        record.quality_flags = ["dark", "freeze"].map(|code| QualityFlag {
            code: code.into(), start_us: 0, end_us: 10_000_000,
        }).into();
        let next = serde_json::to_vec_pretty(&record).unwrap();
        assert!(next.len() > old.len() && next.len() < old.len() + RGBA_BYTES);
        fs::write(&visual, &next).unwrap();
        update_manifest(&a, Some((&record, &pixels)), budget).unwrap();
        assert_eq!(shot_previews(&project, &cold), vec![Some(pixels.clone())]);
        assert_eq!(shot_previews(&project, &record), vec![Some(pixels)]);
        assert_eq!(total(), budget - RGBA_BYTES as u64 + (next.len() - old.len()) as u64);
    }

    #[test]
    fn shot_cache_preserves_unknown_files_damaged_packs_and_links() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().canonicalize().unwrap();
        let (a, first) = shot_fixture(&project, "m1", 1);
        let (b, _) = shot_fixture(&project, "m2", 1);
        let frames = a.join("frames");
        let path = frames.join(PACK_NAME);
        let pixels = vec![1; RGBA_BYTES];
        let write = || update_manifest(&a, Some((&first, &pixels)), INDEX_BUDGET).unwrap();
        write();
        let alias = project.join("keep.bin");
        fs::hard_link(&path, &alias).unwrap();
        update_manifest(&b, None, 0).unwrap();
        assert!(path.exists());
        fs::remove_file(&alias).unwrap();
        let mut damaged = fs::read(&path).unwrap();
        *damaged.last_mut().unwrap() ^= 1;
        fs::write(&path, &damaged).unwrap();
        fs::write(frames.join("user-labels.json"), b"keep").unwrap();
        fs::write(frames.join("picture.jpg"), b"keep").unwrap();
        write();
        update_manifest(&b, None, 0).unwrap();
        assert_eq!(shot_previews(&project, &first), vec![None]);
        assert_eq!(fs::read(&path).unwrap(), damaged);
        assert_eq!(fs::read(frames.join("user-labels.json")).unwrap(), b"keep");
        assert_eq!(fs::read(frames.join("picture.jpg")).unwrap(), b"keep");
    }

    #[cfg(any(unix, windows))]
    fn link_fixture_dir(_temp: &Path, target: &Path, at: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, at).unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // A junction needs no symlink privilege. Pass only fixture names to cmd.
            let root = target.parent().unwrap();
            let status = std::process::Command::new("cmd.exe")
                .current_dir(_temp)
                .args(["/D", "/C", "mklink", "/J"])
                .arg(at.strip_prefix(root).unwrap().components().collect::<PathBuf>())
                .arg(target.file_name().unwrap())
                .creation_flags(0x0800_0000)
                .status().unwrap();
            assert!(status.success());
        }
        assert_eq!(at.canonicalize().unwrap(), target.canonicalize().unwrap());
    }

    #[test]
    #[cfg(any(unix, windows))]
    fn linked_index_directories_block_reads_writes_and_scans() {
        for level in 0..5 {
            let root = tempfile::tempdir().unwrap();
            let project = root.path().canonicalize().unwrap().join("project");
            let (a, record) = shot_fixture(&project, "m1", 1);
            let (b, _) = shot_fixture(&project, "m2", 1);
            let source = project.join("source.bin");
            fs::write(&source, b"sample").unwrap();
            let path = a.join("probe.json");
            let mut probe: ProbeRecord = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            probe.identity = file_identity(&source).unwrap();
            fs::write(&path, serde_json::to_vec(&probe).unwrap()).unwrap();
            assert_eq!(cached_visual(&project, "m1", &source), Some(record));

            let moved = a.ancestors().nth(level).unwrap();
            let outside = project.with_file_name("elsewhere");
            fs::rename(moved, &outside).unwrap();
            link_fixture_dir(root.path(), &outside, moved);
            assert!(path.is_file());
            assert!(cached_probe(&project, "m1", &source).is_none());
            assert!(save_evidence(&project, &source, &probe, "audio.json", &0, &AtomicBool::new(false)).is_err());
            assert!(!outside.join(a.strip_prefix(moved).unwrap()).join("audio.json").exists());

            let result = update_manifest(&b, None, INDEX_BUDGET);
            if level == 0 {
                result.unwrap();
                let manifest = b.parent().unwrap().parent().unwrap().join("manifest.json");
                let json: serde_json::Value = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
                assert_eq!(json["assets"].as_array().unwrap().len(), 1);
                assert_eq!(json["assets"][0]["assetId"], "m2");
            } else {
                assert!(result.is_err());
            }
        }
    }

    #[test]
    #[cfg(any(unix, windows))]
    fn shot_cache_never_follows_a_linked_frames_directory() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().canonicalize().unwrap();
        let (a, record) = shot_fixture(&project, "m1", 1);
        let (b, _) = shot_fixture(&project, "m2", 1);
        let frames = a.join("frames");
        let outside = project.join("elsewhere");
        let pixels = vec![1; RGBA_BYTES];
        let write = || update_manifest(&a, Some((&record, &pixels)), INDEX_BUDGET).unwrap();
        write();
        fs::rename(&frames, &outside).unwrap();
        link_fixture_dir(root.path(), &outside, &frames);
        assert_eq!(shot_previews(&project, &record), vec![None]);
        update_manifest(&b, None, 0).unwrap();
        fs::remove_file(outside.join(PACK_NAME)).unwrap();
        write();
        assert!(!outside.join(PACK_NAME).exists());
    }

    #[test]
    #[ignore = "requires an existing local test media file"]
    fn probe_fixture_reuses_atomic_record() {
        let file = std::env::var_os("BOBBYCAT_INDEX_FIXTURE").expect("fixture path");
        let root = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let (one, hit) = analyze_probe(root.path(), "m1", Path::new(&file), &cancel).unwrap();
        assert!(!hit);
        assert!(one.media.dimensions.is_some());
        assert!(one.media.duration_us.is_some());
        let path = index_dir(root.path(), "m1").unwrap().join("probe.json");
        let before = fs::read(&path).unwrap();
        let started = std::time::Instant::now();
        let (two, hit) = analyze_probe(root.path(), "m1", Path::new(&file), &cancel).unwrap();
        assert!(hit);
        assert!(started.elapsed().as_secs_f64() < 1.0);
        assert_eq!(one, two);
        assert_eq!(before, fs::read(&path).unwrap());
        cancel.store(true, Ordering::Relaxed);
        assert!(analyze_probe(root.path(), "m1", Path::new(&file), &cancel).is_err());
        assert_eq!(before, fs::read(&path).unwrap());
        eprintln!("probe={} cacheHitMs={}", serde_json::to_string(&two).unwrap(), started.elapsed().as_millis());
    }

    #[test]
    fn source_time_maps_trimmed_constant_and_curved_clips() {
        use concat_project::model::{Clip, ClipKind, SpeedPoint};
        let mut clip = Clip::blank("c1", "t1", ClipKind::Video, "source", 10.0, 4.0);
        clip.source_start = 2.0;
        clip.speed = 2.0;
        let (start, end) = source_interval_on_clip(&clip, 1_000_000, 6_000_000).unwrap();
        assert!((start - 10.0).abs() < 1e-8);
        assert!((end - 12.0).abs() < 1e-8);
        assert!(source_point_on_clip(&clip, 1_999_999).is_none());
        assert!(source_point_on_clip(&clip, 10_000_000).is_none());
        assert!((source_point_on_clip(&clip, 4_000_000).unwrap() - 11.0).abs() < 1e-8);
        clip.speed_curve = Some(vec![
            SpeedPoint { at: 0.0, speed: 1.0, slope: None },
            SpeedPoint { at: 1.0, speed: 3.0, slope: None },
        ]);
        let consumed = concat_project::speed::source_consumed(&clip, 2.0);
        let at = ((clip.source_start + consumed) * 1_000_000.0).round() as u64;
        assert!((source_point_on_clip(&clip, at).unwrap() - 12.0).abs() < 1e-6);
    }

    #[test]
    fn detailed_freeze_rule_rejects_small_local_motion() {
        let still = vec![50; 36 * 32];
        let mut moving = still.clone();
        moving[100] = 61;
        assert_eq!(coarse_luma(&still), coarse_luma(&moving));
        assert!(!frozen_frame(&still, &moving));
        assert!(frozen_frame(&still, &still));
    }

    #[test]
    #[ignore = "requires moving 4K shot and static section fixtures"]
    fn four_k_motion_is_not_frozen() {
        let source = std::env::var_os("BOBBYCAT_MOVING_4K_FIXTURE").expect("4K fixture");
        let root = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let (record, _) = analyze_visual(root.path(), "m1", Path::new(&source), &cancel).unwrap();
        eprintln!("moving 4K: shots={} flags={:?}", record.shots.len(), record.quality_flags);
        assert!(!record.quality_flags.iter().any(|flag| flag.code == "freeze"));
        let static_source = std::env::var_os("BOBBYCAT_STATIC_4K_FIXTURE").expect("static fixture");
        let (record, _) = analyze_visual(root.path(), "m2", Path::new(&static_source), &cancel).unwrap();
        assert!(record.quality_flags.iter().any(|flag| flag.code == "freeze"));
    }

    #[test]
    fn visual_rules_reject_flat_fingerprints_and_short_flags() {
        assert_eq!(perceptual_hash(&[0; 72]), None);
        let gradient: Vec<u8> = (0..72).map(|i| (i % 9) * 30).collect();
        assert!(perceptual_hash(&gradient).is_some());
        assert_eq!(distance(&[0; 72], &[255; 72]), 255);
        let mut flags = Vec::new();
        finish_flag(&mut flags, "dark", &mut Some(0), 500_000, 1_000_000);
        assert!(flags.is_empty());
        finish_flag(&mut flags, "dark", &mut Some(0), 1_000_000, 1_000_000);
        assert_eq!(flags[0].end_us, 1_000_000);
    }

    #[test]
    #[ignore = "requires a local video fixture"]
    fn visual_fixture_is_deterministic_and_cached() {
        let file = std::env::var_os("BOBBYCAT_INDEX_FIXTURE").expect("fixture path");
        let root = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let (first, hit) = analyze_visual(root.path(), "m1", Path::new(&file), &cancel).unwrap();
        assert!(!hit && first.sample_count > 0 && !first.shots.is_empty());
        let result_path = index_dir(root.path(), "m1").unwrap().join("visual.json");
        let bytes = fs::read(&result_path).unwrap();
        let (second, hit) = analyze_visual(root.path(), "m1", Path::new(&file), &cancel).unwrap();
        assert!(hit && first == second);
        assert_eq!(cached_visual(root.path(), "m1", Path::new(&file)), Some(first.clone()));
        let manifest_path = index_dir(root.path(), "m1").unwrap().parent().unwrap().parent().unwrap().join("manifest.json");
        let manifest: serde_json::Value = serde_json::from_slice(&fs::read(manifest_path).unwrap()).unwrap();
        assert_eq!(manifest["assets"][0]["visual"], "ready");
        assert!(manifest["totalBytes"].as_u64().unwrap() > 0);
        let previews = shot_previews(root.path(), &first);
        assert_eq!(previews.len(), first.shots.len().min(SHOT_LIMIT));
        assert!(previews.iter().all(|image| image.as_ref().is_some_and(|p| p.len() == RGBA_BYTES)));
        fs::remove_file(&result_path).unwrap();
        let (third, hit) = analyze_visual(root.path(), "m1", Path::new(&file), &cancel).unwrap();
        assert!(!hit && first == third);
        assert_eq!(bytes, fs::read(&result_path).unwrap());
        cancel.store(true, Ordering::Relaxed);
        assert!(analyze_visual(root.path(), "m1", Path::new(&file), &cancel).is_err());
        assert_eq!(bytes, fs::read(&result_path).unwrap());
        eprintln!("visual={}", serde_json::to_string(&first).unwrap());
    }

    #[test]
    fn identities_are_stable_and_detect_same_size_sample_changes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("source.bin");
        fs::write(&path, vec![2; 180_000]).unwrap();
        let first = identity(&mut File::open(&path).unwrap()).unwrap();
        assert_eq!(first, identity(&mut File::open(&path).unwrap()).unwrap());
        fs::write(&path, vec![3; 180_000]).unwrap();
        let second = identity(&mut File::open(&path).unwrap()).unwrap();
        assert_eq!(first.bytes, second.bytes);
        assert_ne!(first.sample_sha256, second.sample_sha256);
        assert!(index_dir(root.path(), "../escape").is_err());
        assert!(analyze_probe(root.path(), "m1", &path, &AtomicBool::new(true)).is_err());
        assert!(!index_dir(root.path(), "m1").unwrap().exists());
    }
}
