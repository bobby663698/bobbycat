// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use concat_media::audio::{AudioClip, MIX_RATE, mix_pcm};
use concat_plugin::clap::{Descriptor, Module, Parameter, Settings};
use concat_project::Command;
use concat_project::model::{ClapAudio, ClipKind, MediaOrigin};
use slint::{ModelRc, VecModel};

use crate::host::{pick_files_then, spawn_long_in_project};
use crate::i18n::{t, tf};
use crate::studio::Studio;
use crate::ui::{App, ClapAudioData, ClapParamData};

#[derive(Default)]
pub(crate) struct ClapAudioPane {
    target: Option<String>,
    generation: u64,
    busy: bool,
    file: Option<PathBuf>,
    plugins: Vec<Descriptor>,
    selected: usize,
    params: Vec<Parameter>,
    values: std::collections::BTreeMap<u32, f64>,
    preview: Option<OwnedAudio>,
    status: String,
    failed: bool,
}

impl Studio {
    pub fn open_clap_audio(&mut self, clip_id: &str) {
        if self.clap_audio.busy || self.clap_source(clip_id).is_none() {
            return;
        }
        self.dismiss_clap_audio();
        self.clap_audio.target = Some(clip_id.to_owned());
    }

    pub fn dismiss_clap_audio(&mut self) {
        if self
            .source
            .as_ref()
            .is_some_and(|source| source.card.starts_with("clap-audio:"))
        {
            self.close_source();
        }
        let generation = self.clap_audio.generation.wrapping_add(1);
        self.clap_audio = ClapAudioPane {
            generation,
            ..Default::default()
        };
    }

    pub fn choose_clap_audio(&mut self) {
        let Some(clip_id) = self
            .clap_audio
            .target
            .clone()
            .filter(|_| !self.clap_audio.busy)
        else {
            return;
        };
        let generation = self.clap_audio.generation;
        pick_files_then(
            t("clapAudio.choose"),
            Some((t("clapAudio.pluginFile"), &["clap"])),
            move |studio, _, _, paths| {
                let [file] = paths.as_slice() else {
                    return;
                };
                if studio.clap_audio.generation == generation {
                    studio.inspect_clap_audio(&clip_id, file.clone(), None);
                }
            },
        );
    }

    pub fn select_clap_audio(&mut self, index: i32) {
        let pane = &self.clap_audio;
        let (Some(target), Some(file), Some(plugin)) = (
            pane.target.clone(),
            pane.file.clone(),
            pane.plugins.get(index as usize).filter(|_| !pane.busy),
        ) else {
            return;
        };
        self.inspect_clap_audio(&target, file, Some(plugin.id.clone()));
    }

    fn inspect_clap_audio(&mut self, clip_id: &str, file: PathBuf, selected: Option<String>) {
        let saved = self.clip(clip_id).and_then(|clip| clip.clap_audio());
        let saved_id = saved.as_ref().map(|effect| effect.plugin_id.clone());
        let generation = self.clap_audio.generation;
        let chosen = file.clone();
        self.clap_audio.busy = true;
        spawn_long_in_project(
            move || -> Result<_, String> {
                let module = trusted_module(&chosen)?;
                let plugins = module.descriptors()?;
                let index = selected
                    .or(saved_id)
                    .as_ref()
                    .and_then(|id| plugins.iter().position(|plugin| &plugin.id == id))
                    .unwrap_or(0);
                let plugin = plugins
                    .get(index)
                    .ok_or("this library has no CLAP plugins")?;
                let params = module.parameters(&plugin.id)?;
                Ok((plugins, index, params))
            },
            move |studio, _, _, result| {
                let pane = &mut studio.clap_audio;
                if pane.generation != generation {
                    return;
                }
                pane.busy = false;
                match result {
                    Ok((plugins, index, params)) => {
                        let saved = saved.filter(|effect| effect.plugin_id == plugins[index].id);
                        pane.values = params
                            .iter()
                            .map(|param| {
                                let value = saved
                                    .as_ref()
                                    .and_then(|effect| effect.parameters.get(&param.id))
                                    .copied()
                                    .filter(|value| (param.minimum..=param.maximum).contains(value))
                                    .unwrap_or(param.default);
                                (param.id, value)
                            })
                            .collect();
                        pane.file = Some(file);
                        pane.plugins = plugins;
                        pane.selected = index;
                        pane.params = params;
                        pane.status.clear();
                        pane.failed = false;
                    }
                    Err(error) => {
                        pane.status = tf("clapAudio.failed", &[&error]);
                        pane.failed = true;
                    }
                }
            },
        );
    }

    pub fn edit_clap_parameter(&mut self, row: i32, value: &str) {
        let pane = &mut self.clap_audio;
        let Some(parameter) = pane.params.get(row as usize).filter(|_| !pane.busy) else {
            return;
        };
        match value.trim().parse::<f64>() {
            Ok(value)
                if value.is_finite()
                    && (parameter.minimum..=parameter.maximum).contains(&value) =>
            {
                pane.values.insert(parameter.id, value);
                pane.status.clear();
                pane.failed = false;
            }
            _ => {
                pane.status = tf("clapAudio.range", &[&parameter.minimum, &parameter.maximum]);
                pane.failed = true;
            }
        }
    }

    pub fn set_clap_bypass(&mut self, bypassed: bool) {
        if let Some(clip_id) = self.clap_audio.target.clone() {
            self.bypass_clap_audio(&clip_id, bypassed);
        }
    }

    pub fn bypass_clap_audio(&mut self, clip_id: &str, bypassed: bool) {
        if self.clap_source(clip_id).is_none() {
            return;
        }
        self.apply(Command::BypassClipClap {
            clip_id: clip_id.to_owned(),
            bypassed,
        });
    }

    pub fn run_clap_audio(&mut self, listen_original: bool, adopt: bool) {
        let pane = &self.clap_audio;
        let Some(clip_id) = pane.target.clone().filter(|_| !pane.busy) else {
            return;
        };
        let Some((mut source, length)) = self.clap_source(&clip_id) else {
            return;
        };
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let root = PathBuf::from(session.path());
        let Some(clip) = self.clip(&clip_id) else {
            return;
        };
        let original = (clip.media_id.clone(), clip.audio_stream);
        let in_point = clip.source_start;
        let current = self.clip(&clip_id).and_then(|clip| {
            let asset = clip.clap_media(self.project())?;
            Path::new(&asset.path)
                .is_file()
                .then(|| PathBuf::from(&asset.path))
        });
        let choice = pane.file.clone().zip(
            pane.plugins
                .get(pane.selected)
                .map(|plugin| plugin.id.clone()),
        );
        if !adopt && !listen_original && choice.is_none() {
            if let Some(current) = current {
                self.preview_file("clap-audio:applied", &t("clapAudio.processed"), &current);
                self.source_seek(in_point.max(0.0));
            }
            return;
        }
        let render = if listen_original {
            None
        } else if let Some((file, plugin_id)) = choice {
            Some((
                file,
                Settings {
                    plugin_id,
                    parameters: pane.values.clone(),
                    bypass: false,
                },
            ))
        } else {
            return;
        };
        let render_id = format!(
            "{:x}-{:x}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let folder = if adopt {
            root.join("audio").join("clap")
        } else {
            root.join("cache").join("clap")
        };
        let generation = pane.generation;
        self.clap_audio.busy = true;
        self.clap_audio.status.clear();
        self.clap_audio.failed = false;
        self.stop_clap_audio();
        self.pause();
        // Keep the processor continuous from source time zero. Audition writes
        // only the portion beginning at the clip's current source in-point.
        let bounds = if adopt {
            (0.0, length)
        } else {
            (in_point, (in_point + 12.0).min(length))
        };
        source.duration = bounds.1;
        spawn_long_in_project(
            move || -> Result<_, String> {
                let rendered = render_audio(
                    source,
                    bounds,
                    folder.join(format!("{render_id}.wav")),
                    render.as_ref(),
                )?;
                let summary = if adopt {
                    Some(concat_host::media::probe(&rendered.path.to_string_lossy())?)
                } else {
                    None
                };
                Ok((
                    rendered,
                    summary,
                    render.map(|(_, settings)| settings),
                    render_id,
                ))
            },
            move |studio, _, _, result| {
                if studio.clap_audio.generation != generation {
                    return;
                }
                studio.clap_audio.busy = false;
                let current_clip = studio
                    .clip(&clip_id)
                    .map(|clip| (clip.media_id.clone(), clip.audio_stream));
                if current_clip != Some(original) || studio.clap_source(&clip_id).is_none() {
                    studio.clap_audio.status = t("clapAudio.sourceChanged");
                    studio.clap_audio.failed = true;
                    return;
                }
                match result {
                    Ok((mut rendered, Some(summary), Some(settings), render_id)) => {
                        let mut item = summary.to_new_media();
                        item.origin = Some(MediaOrigin::Processed);
                        let identified = render_id.clone();
                        studio.apply(Command::RenderClipClap {
                            clip_id: clip_id.clone(),
                            item,
                            plugin_id: settings.plugin_id,
                            parameters: settings.parameters,
                            render_id,
                        });
                        if studio
                            .clip(&clip_id)
                            .and_then(|clip| clip.clap_audio())
                            .is_some_and(|effect| effect.render_id == identified)
                        {
                            rendered.keep = true;
                            studio.clap_audio.status = t("clapAudio.saved");
                        }
                    }
                    Ok((rendered, None, _, render_id)) => {
                        let label = t(if listen_original {
                            "clapAudio.original"
                        } else {
                            "clapAudio.processed"
                        });
                        studio.preview_file(
                            &format!("clap-audio:{render_id}"),
                            &label,
                            &rendered.path,
                        );
                        studio.clap_audio.preview = Some(rendered);
                    }
                    Ok(_) => {}
                    Err(error) => {
                        studio.clap_audio.status = tf("clapAudio.failed", &[&error]);
                        studio.clap_audio.failed = true;
                    }
                }
            },
        );
    }

    pub fn stop_clap_audio(&mut self) {
        if self
            .source
            .as_ref()
            .is_some_and(|source| source.card.starts_with("clap-audio:"))
        {
            self.close_source();
        }
        self.clap_audio.preview = None;
    }

    pub(super) fn clap_source(&self, clip_id: &str) -> Option<(AudioClip, f64)> {
        let clip = self.clip(clip_id)?;
        let media = self.project().media_by_id(&clip.media_id)?;
        let length = media.duration?;
        if clip.kind != ClipKind::Audio
            || clip.voice.is_some()
            || self.locked(&clip.track_id)
            || !media.has_audio
            || media.missing
            || !(0.0..=11_000.0).contains(&length)
            || length == 0.0
            || clip.source_start >= length
        {
            return None;
        }
        Some((
            AudioClip {
                path: PathBuf::from(&media.path),
                stream: clip.audio_stream.map(|index| index as usize),
                start: 0.0,
                duration: length,
                source_start: 0.0,
                speed: 1.0,
                tempo: Vec::new(),
                preserve_pitch: true,
                volume: 1.0,
                volume_curve: Default::default(),
                fade_in: 0.0,
                fade_out: 0.0,
                filter_chain: String::new(),
            },
            length,
        ))
    }

    pub(crate) fn publish_clap_audio(&self, app: &App) {
        let pane = &self.clap_audio;
        let Some(id) = pane.target.as_deref() else {
            if app.get_clap_audio().open {
                app.set_clap_audio(Default::default());
            }
            return;
        };
        let Some(clip) = self.clip(id) else {
            app.set_clap_audio(Default::default());
            return;
        };
        let saved = clip.clap_audio();
        let bypassed = saved.as_ref().is_some_and(|effect| effect.bypassed);
        let rendered = clip
            .clap_media(self.project())
            .is_some_and(|item| !item.missing && Path::new(&item.path).is_file());
        let (name, rows) = if let Some(plugin) = pane.plugins.get(pane.selected) {
            (
                plugin.name.clone(),
                pane.params
                    .iter()
                    .map(|param| ClapParamData {
                        name: param.name.as_str().into(),
                        value: pane
                            .values
                            .get(&param.id)
                            .copied()
                            .unwrap_or(param.default)
                            .to_string()
                            .into(),
                        range: format!("{}–{}", param.minimum, param.maximum).into(),
                    })
                    .collect(),
            )
        } else if let Some(ClapAudio {
            plugin_id,
            parameters,
            ..
        }) = &saved
        {
            (
                plugin_id.clone(),
                parameters
                    .iter()
                    .map(|(id, value)| ClapParamData {
                        name: format!("#{id}").into(),
                        value: value.to_string().into(),
                        range: Default::default(),
                    })
                    .collect(),
            )
        } else {
            (String::new(), Vec::new())
        };
        let status = if pane.status.is_empty() && saved.is_some() && !rendered {
            t("clapAudio.missingRender")
        } else {
            pane.status.clone()
        };
        app.set_clap_audio(ClapAudioData {
            open: true,
            busy: pane.busy,
            configurable: pane.file.is_some(),
            has_render: rendered,
            has_saved: saved.is_some(),
            bypassed,
            can_apply: pane.file.is_some() && !pane.failed,
            failed: pane.failed || saved.is_some() && !rendered,
            title: clip.name.as_str().into(),
            plugin_name: name.into(),
            status: status.into(),
            selected: pane.selected as i32,
            plugins: ModelRc::new(VecModel::from(
                pane.plugins
                    .iter()
                    .map(|plugin| plugin.name.as_str().into())
                    .collect::<Vec<_>>(),
            )),
            params: ModelRc::new(VecModel::from(rows)),
        });
    }
}

fn trusted_module(path: &Path) -> Result<Module, String> {
    let root = path
        .parent()
        .ok_or("the selected CLAP file has no directory")?;
    // The picker explicitly describes loading trusted native code. Nothing
    // from a project document or discovered on startup reaches this call.
    unsafe { Module::open(root, path) }
}

struct OwnedAudio {
    path: PathBuf,
    keep: bool,
}

impl Drop for OwnedAudio {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn render_audio(
    source: AudioClip,
    (from, to): (f64, f64),
    path: PathBuf,
    render: Option<&(PathBuf, Settings)>,
) -> Result<OwnedAudio, String> {
    let module = render.map(|(file, _)| trusted_module(file)).transpose()?;
    let mut process = module
        .as_ref()
        .zip(render)
        .map(|(module, (_, settings))| module.stereo_processor(settings, MIX_RATE))
        .transpose()?;
    let parent = path.parent().ok_or("the CLAP render has no destination")?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .map_err(|error| error.to_string())?;
    let artifact = OwnedAudio { path, keep: false };
    let mut file = BufWriter::new(file);
    let io = |error| concat_media::Error::Io {
        path: artifact.path.clone(),
        source: error,
    };
    let dsp = |detail| concat_media::Error::Probe {
        path: artifact.path.clone(),
        detail,
    };
    file.write_all(&[0; 44])
        .map_err(io)
        .map_err(|error| error.to_string())?;
    let skip = (from.max(0.0) * f64::from(MIX_RATE)).round() as u64;
    let mut traversed = 0_u64;
    let mut size = 0_u32;
    mix_pcm(&[source], &[], 0.0, to, |bytes| {
        let chunk: Vec<_> = bytes
            .chunks_exact(4)
            .map(|frame| {
                [
                    i16::from_le_bytes([frame[0], frame[1]]) as f32 / 32768.0,
                    i16::from_le_bytes([frame[2], frame[3]]) as f32 / 32768.0,
                ]
            })
            .collect();
        let samples = if let Some(process) = &mut process {
            process.process(&chunk).map_err(dsp)?
        } else {
            chunk
        };
        let unneeded = skip.saturating_sub(traversed).min(samples.len() as u64) as usize;
        traversed += samples.len() as u64;
        let data: Vec<_> = samples[unneeded..]
            .iter()
            .flatten()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        size = size
            .checked_add(data.len() as u32)
            .ok_or_else(|| dsp("CLAP WAV exceeds its maximum size".into()))?;
        file.write_all(&data).map_err(io)?;
        Ok(())
    })
    .map_err(|error| error.to_string())?;
    if size == 0 {
        return Err("the selected audio has no samples to process".into());
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|error| error.to_string())?;
    wav_header(&mut file, size).map_err(|error| error.to_string())?;
    file.flush().map_err(|error| error.to_string())?;
    file.get_ref()
        .sync_all()
        .map_err(|error| error.to_string())?;
    Ok(artifact)
}

fn wav_header(file: &mut impl Write, size: u32) -> std::io::Result<()> {
    file.write_all(b"RIFF")?;
    file.write_all(&(36 + size).to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    file.write_all(&16_u32.to_le_bytes())?;
    file.write_all(&3_u16.to_le_bytes())?; // IEEE float
    file.write_all(&2_u16.to_le_bytes())?;
    file.write_all(&MIX_RATE.to_le_bytes())?;
    file.write_all(&(MIX_RATE * 8).to_le_bytes())?;
    file.write_all(&8_u16.to_le_bytes())?;
    file.write_all(&32_u16.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&size.to_le_bytes())
}
