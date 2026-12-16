// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

//! Explicitly loaded CLAP effects for bounded, offline stereo processing.
//! The ABI layouts follow the MIT-licensed free-audio/clap headers.

use std::collections::{BTreeMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::ptr::{NonNull, null, null_mut};

use libloading::Library;
use serde::{Deserialize, Serialize};

const VERSION: Version = Version {
    major: 1,
    minor: 2,
    revision: 0,
};
const MAX_DESCRIPTORS: u32 = 256;
const MAX_PARAMETERS: u32 = 1024;
const MAX_BLOCK: usize = 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
/// Durable parameter overrides for one effect instance.
pub struct Settings {
    /// The module's stable CLAP plugin ID.
    pub plugin_id: String,
    /// Values in the parameter's native units, keyed by its stable ABI ID.
    pub parameters: BTreeMap<u32, f64>,
    /// Leave the input samples unchanged.
    pub bypass: bool,
}

#[derive(Debug, PartialEq)]
/// An effect advertised by the selected module.
pub struct Descriptor {
    /// Stable CLAP plugin ID.
    pub id: String,
    /// The plugin's display name.
    pub name: String,
}

#[derive(Debug, PartialEq)]
/// An editable plugin control in its native units.
pub struct Parameter {
    /// Stable parameter ID.
    pub id: u32,
    /// Display label.
    pub name: String,
    /// Lower bound.
    pub minimum: f64,
    /// Upper bound.
    pub maximum: f64,
    /// Starting value without overrides.
    pub default: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Version {
    major: u32,
    minor: u32,
    revision: u32,
}

#[repr(C)]
struct Entry {
    version: Version,
    init: unsafe extern "C" fn(*const c_char) -> bool,
    deinit: unsafe extern "C" fn(),
    factory: unsafe extern "C" fn(*const c_char) -> *const Factory,
}

#[repr(C)]
struct Factory {
    count: unsafe extern "C" fn(*const Factory) -> u32,
    describe: unsafe extern "C" fn(*const Factory, u32) -> *const AbiDescriptor,
    create: unsafe extern "C" fn(*const Factory, *const Host, *const c_char) -> *const Plugin,
}

#[repr(C)]
struct AbiDescriptor {
    version: Version,
    id: *const c_char,
    name: *const c_char,
}

#[repr(C)]
struct Host {
    version: Version,
    data: *mut c_void,
    name: *const c_char,
    vendor: *const c_char,
    url: *const c_char,
    release: *const c_char,
    extension: unsafe extern "C" fn(*const Host, *const c_char) -> *const c_void,
    restart: unsafe extern "C" fn(*const Host),
    process: unsafe extern "C" fn(*const Host),
    callback: unsafe extern "C" fn(*const Host),
}

#[repr(C)]
struct Plugin {
    descriptor: *const AbiDescriptor,
    data: *mut c_void,
    init: unsafe extern "C" fn(*const Plugin) -> bool,
    destroy: unsafe extern "C" fn(*const Plugin),
    activate: unsafe extern "C" fn(*const Plugin, f64, u32, u32) -> bool,
    deactivate: unsafe extern "C" fn(*const Plugin),
    start: unsafe extern "C" fn(*const Plugin) -> bool,
    stop: unsafe extern "C" fn(*const Plugin),
    reset: unsafe extern "C" fn(*const Plugin),
    process: unsafe extern "C" fn(*const Plugin, *const Process) -> i32,
    extension: unsafe extern "C" fn(*const Plugin, *const c_char) -> *const c_void,
    on_main_thread: unsafe extern "C" fn(*const Plugin),
}

#[repr(C)]
struct Ports {
    count: unsafe extern "C" fn(*const Plugin, bool) -> u32,
    get: unsafe extern "C" fn(*const Plugin, u32, bool, *mut Port) -> bool,
}

#[repr(C)]
struct Port {
    id: u32,
    name: [c_char; 256],
    flags: u32,
    channels: u32,
    ty: *const c_char,
    pair: u32,
}

#[repr(C)]
struct Latency {
    get: unsafe extern "C" fn(*const Plugin) -> u32,
}

#[repr(C)]
struct Params {
    count: unsafe extern "C" fn(*const Plugin) -> u32,
    get: unsafe extern "C" fn(*const Plugin, u32, *mut Param) -> bool,
}

#[repr(C)]
struct Param {
    id: u32,
    flags: u32,
    cookie: *mut c_void,
    name: [c_char; 256],
    module: [c_char; 1024],
    minimum: f64,
    maximum: f64,
    default: f64,
}

fn editable_parameter(
    plugin_id: &str,
    name: &str,
    abi: &Param,
) -> Result<Option<Parameter>, String> {
    // Consolidated labels unused slots "-" and can return arbitrary defaults for
    // them on reload. Don't expose them or send them back as parameter events.
    if plugin_id == "com.airwindows.consolidated" && name == "-" {
        return Ok(None);
    }
    if !abi.default.is_finite() || !(abi.minimum..=abi.maximum).contains(&abi.default) {
        return Err("invalid CLAP parameter metadata".into());
    }
    Ok(Some(Parameter {
        id: abi.id,
        name: name.to_owned(),
        minimum: abi.minimum,
        maximum: abi.maximum,
        default: abi.default,
    }))
}

#[repr(C)]
struct Header {
    size: u32,
    time: u32,
    space: u16,
    ty: u16,
    flags: u32,
}

#[repr(C)]
struct ParamEvent {
    header: Header,
    id: u32,
    cookie: *mut c_void,
    note: i32,
    port: i16,
    channel: i16,
    key: i16,
    value: f64,
}

#[repr(C)]
struct InputEvents {
    context: *const c_void,
    size: unsafe extern "C" fn(*const InputEvents) -> u32,
    get: unsafe extern "C" fn(*const InputEvents, u32) -> *const Header,
}

#[repr(C)]
struct OutputEvents {
    context: *mut c_void,
    push: unsafe extern "C" fn(*const OutputEvents, *const Header) -> bool,
}

#[repr(C)]
struct AudioBuffer {
    data32: *mut *mut f32,
    data64: *mut *mut f64,
    channels: u32,
    latency: u32,
    constant: u64,
}

#[repr(C)]
struct Process {
    steady_time: i64,
    frames: u32,
    transport: *const c_void,
    inputs: *const AudioBuffer,
    outputs: *mut AudioBuffer,
    input_count: u32,
    output_count: u32,
    in_events: *const InputEvents,
    out_events: *const OutputEvents,
}

/// Lists direct CLAP files without loading any library or leaving the chosen
/// directory. Loading is a separate action on a single explicitly trusted file.
pub fn candidates(root: &Path) -> Result<Vec<PathBuf>, String> {
    let root = root.canonicalize().map_err(|error| error.to_string())?;
    let mut found = Vec::new();
    for entry in std::fs::read_dir(&root).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_file())
            && path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("clap"))
        {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

/// An initialized native library that owns its CLAP entry and factory.
pub struct Module {
    entry: NonNull<Entry>,
    factory: NonNull<Factory>,
    _library: Library,
}

impl Module {
    /// Loads one file from the chosen native plugin directory.
    ///
    /// # Safety
    /// The caller must trust the library and all its dependencies as native
    /// code, and ensure no other instance of this host opens this module
    /// concurrently. The exposed CLAP types and callbacks must obey the ABI.
    pub unsafe fn open(root: &Path, file: &Path) -> Result<Self, String> {
        let root = root.canonicalize().map_err(|error| error.to_string())?;
        let path = file.canonicalize().map_err(|error| error.to_string())?;
        if path.parent() != Some(root.as_path())
            || !path.is_file()
            || !path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("clap"))
        {
            return Err("CLAP module must be a file inside the chosen directory".into());
        }
        let name = CString::new(path.to_str().ok_or("CLAP module path is not UTF-8")?)
            .map_err(|error| error.to_string())?;
        // The exported symbol is the entry object, not a pointer variable.
        unsafe {
            let library = Library::new(&path).map_err(|error| error.to_string())?;
            let entry = NonNull::new(
                *library
                    .get::<*mut Entry>(b"clap_entry\0")
                    .map_err(|error| error.to_string())?,
            )
            .ok_or("CLAP has no entry object")?;
            let api = entry.as_ref();
            if api.version.major != VERSION.major || !(api.init)(name.as_ptr()) {
                return Err("CLAP module is incompatible or could not initialize".into());
            }
            let Some(factory) =
                NonNull::new((api.factory)(c"clap.plugin-factory".as_ptr()).cast_mut())
            else {
                (api.deinit)();
                return Err("CLAP module has no plugin factory".into());
            };
            Ok(Self {
                entry,
                factory,
                _library: library,
            })
        }
    }

    /// Lists the plugin IDs and names exported by this module.
    pub fn descriptors(&self) -> Result<Vec<Descriptor>, String> {
        let factory = self.factory.as_ptr();
        unsafe {
            let api = self.factory.as_ref();
            let count = (api.count)(factory);
            if count > MAX_DESCRIPTORS {
                return Err("CLAP module reports too many plugins".into());
            }
            let mut items = Vec::new();
            let mut seen = HashSet::new();
            for index in 0..count {
                let descriptor = (api.describe)(factory, index)
                    .as_ref()
                    .ok_or("missing CLAP descriptor")?;
                let id = string(descriptor.id)?;
                let name = string(descriptor.name)?;
                if descriptor.version.major != VERSION.major || !seen.insert(id.clone()) {
                    return Err("CLAP descriptor is incompatible or has a duplicate ID".into());
                }
                items.push(Descriptor { id, name });
            }
            Ok(items)
        }
    }

    /// Reads one plugin's writable audio parameters.
    pub fn parameters(&self, plugin_id: &str) -> Result<Vec<Parameter>, String> {
        let instance = self.instantiate(plugin_id)?;
        instance.stereo_ports()?;
        instance.parameters(plugin_id)
    }

    fn instantiate(&self, plugin_id: &str) -> Result<Instance<'_>, String> {
        if !self.descriptors()?.iter().any(|item| item.id == plugin_id) {
            return Err(format!("CLAP plugin {plugin_id} is unavailable"));
        }
        let id = CString::new(plugin_id).map_err(|error| error.to_string())?;
        let host = Box::new(Host {
            version: VERSION,
            data: null_mut(),
            name: c"BobbyCat".as_ptr(),
            vendor: c"BobbyCat".as_ptr(),
            url: c"".as_ptr(),
            release: c"development".as_ptr(),
            extension: host_extension,
            restart: ignore_host_request,
            process: ignore_host_request,
            callback: ignore_host_request,
        });
        unsafe {
            let factory = self.factory.as_ref();
            let ptr = (factory.create)(self.factory.as_ptr(), &*host, id.as_ptr());
            let api = ptr.as_ref().ok_or("CLAP instance creation failed")?;
            let instance = Instance {
                api,
                _host: host,
                active: false,
                processing: false,
            };
            if !(api.init)(api) {
                return Err("CLAP instance initialization failed".into());
            }
            Ok(instance)
        }
    }

    /// Processes a finite stereo buffer away from any live audio callback.
    /// The input buffer is returned unchanged when settings select bypass.
    pub fn process_stereo(
        &self,
        settings: &Settings,
        rate: u32,
        input: &[[f32; 2]],
    ) -> Result<Vec<[f32; 2]>, String> {
        if settings.bypass || input.is_empty() {
            return Ok(input.to_vec());
        }
        self.stereo_processor(settings, rate)?.process(input)
    }

    /// Starts a persistent offline CLAP instance. Supply successive PCM
    /// blocks to keep its sample clock and the plugin's state continuous.
    pub fn stereo_processor(
        &self,
        settings: &Settings,
        rate: u32,
    ) -> Result<StereoProcessor<'_>, String> {
        if !(8_000..=192_000).contains(&rate) {
            return Err("unsupported CLAP sample rate".into());
        }
        let mut instance = self.instantiate(&settings.plugin_id)?;
        instance.stereo_ports()?;
        let parameters = instance.parameters(&settings.plugin_id)?;
        let events = settings
            .parameters
            .iter()
            .map(|(&id, &value)| {
                let limit = parameters
                    .iter()
                    .find(|param| param.id == id)
                    .ok_or_else(|| format!("unknown or read-only CLAP parameter {id}"))?;
                if !value.is_finite() || !(limit.minimum..=limit.maximum).contains(&value) {
                    return Err(format!("CLAP parameter {id} is outside its range"));
                }
                Ok(ParamEvent {
                    header: Header {
                        size: size_of::<ParamEvent>() as u32,
                        time: 0,
                        space: 0,
                        ty: 5,
                        flags: 0,
                    },
                    id,
                    cookie: null_mut(),
                    note: -1,
                    port: -1,
                    channel: -1,
                    key: -1,
                    value,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        instance.start(rate)?;
        Ok(StereoProcessor {
            instance,
            events,
            frame: 0,
        })
    }
}

/// A stereo processor for a single render on the caller's worker thread.
pub struct StereoProcessor<'a> {
    instance: Instance<'a>,
    events: Vec<ParamEvent>,
    frame: i64,
}

impl StereoProcessor<'_> {
    /// Processes the next consecutive chunk.
    pub fn process(&mut self, input: &[[f32; 2]]) -> Result<Vec<[f32; 2]>, String> {
        let result = self.instance.process(input, &self.events, self.frame)?;
        if !input.is_empty() {
            self.events.clear();
            self.frame += input.len() as i64;
        }
        Ok(result)
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        unsafe { (self.entry.as_ref().deinit)() }
    }
}

struct Instance<'module> {
    api: &'module Plugin,
    _host: Box<Host>,
    active: bool,
    processing: bool,
}

impl Instance<'_> {
    fn stereo_ports(&self) -> Result<(), String> {
        unsafe {
            let ports = (self.api.extension)(self.api, c"clap.audio-ports".as_ptr())
                .cast::<Ports>()
                .as_ref()
                .ok_or("CLAP audio ports are unavailable")?;
            for input in [true, false] {
                let mut port: Port = std::mem::zeroed();
                if (ports.count)(self.api, input) != 1
                    || !(ports.get)(self.api, 0, input, &mut port)
                    || port.channels != 2
                {
                    return Err(
                        "CLAP effect requires one stereo input and one stereo output".into(),
                    );
                }
            }
        }
        Ok(())
    }

    fn parameters(&self, plugin_id: &str) -> Result<Vec<Parameter>, String> {
        unsafe {
            let params = (self.api.extension)(self.api, c"clap.params".as_ptr()).cast::<Params>();
            let Some(params) = params.as_ref() else {
                return Ok(Vec::new());
            };
            let count = (params.count)(self.api);
            if count > MAX_PARAMETERS {
                return Err("CLAP reports too many parameters".into());
            }
            let mut all = Vec::new();
            let mut seen = HashSet::new();
            for index in 0..count {
                let mut abi: Param = std::mem::zeroed();
                if !(params.get)(self.api, index, &mut abi) {
                    return Err("CLAP parameter could not be read".into());
                }
                if abi.flags & (1 << 3) != 0 {
                    continue; // read only
                }
                if !seen.insert(abi.id)
                    || !abi.minimum.is_finite()
                    || !abi.maximum.is_finite()
                    || abi.minimum > abi.maximum
                {
                    return Err("invalid CLAP parameter metadata".into());
                }
                let name = CStr::from_bytes_until_nul(std::slice::from_raw_parts(
                    abi.name.as_ptr().cast::<u8>(),
                    abi.name.len(),
                ))
                .map_err(|error| error.to_string())?;
                let name = name.to_str().map_err(|error| error.to_string())?;
                if let Some(param) = editable_parameter(plugin_id, name, &abi)? {
                    all.push(param);
                }
            }
            Ok(all)
        }
    }

    fn start(&mut self, rate: u32) -> Result<(), String> {
        unsafe {
            self.active = (self.api.activate)(self.api, rate.into(), 1, MAX_BLOCK as u32);
            if !self.active {
                return Err("CLAP activation failed".into());
            }
            let latency = (self.api.extension)(self.api, c"clap.latency".as_ptr()).cast::<Latency>();
            if latency.as_ref().is_some_and(|latency| (latency.get)(self.api) > 0) {
                return Err("this CLAP effect adds delay to the audio; choose a zero-latency plugin".into());
            }
            self.processing = (self.api.start)(self.api);
            if !self.processing {
                return Err("CLAP could not start audio processing".into());
            }
        }
        Ok(())
    }

    fn process(
        &self,
        input: &[[f32; 2]],
        events: &[ParamEvent],
        first_frame: i64,
    ) -> Result<Vec<[f32; 2]>, String> {
        let mut result = Vec::with_capacity(input.len());
        let mut left = [0.0; MAX_BLOCK];
        let mut right = [0.0; MAX_BLOCK];
        let mut out_left = [0.0; MAX_BLOCK];
        let mut out_right = [0.0; MAX_BLOCK];
        for (block, source) in input.chunks(MAX_BLOCK).enumerate() {
            for (slot, sample) in source.iter().enumerate() {
                [left[slot], right[slot]] = *sample;
                out_left[slot] = 0.0;
                out_right[slot] = 0.0;
            }
            let mut in_planar = [left.as_mut_ptr(), right.as_mut_ptr()];
            let mut out_planar = [out_left.as_mut_ptr(), out_right.as_mut_ptr()];
            let inputs = buffer(&mut in_planar);
            let mut outputs = buffer(&mut out_planar);
            let packet = if block == 0 { events } else { &[] };
            let in_events = InputEvents {
                context: (&packet as *const &[ParamEvent]).cast(),
                size: input_size,
                get: input_get,
            };
            let out_events = OutputEvents {
                context: null_mut(),
                push: discard_event,
            };
            let process = Process {
                steady_time: first_frame + (block * MAX_BLOCK) as i64,
                frames: source.len() as u32,
                transport: null(),
                inputs: &inputs,
                outputs: &mut outputs,
                input_count: 1,
                output_count: 1,
                in_events: &in_events,
                out_events: &out_events,
            };
            let status = unsafe { (self.api.process)(self.api, &process) };
            if !(1..=4).contains(&status) {
                return Err("CLAP processing failed".into());
            }
            result.extend((0..source.len()).map(|index| [out_left[index], out_right[index]]));
        }
        if result.iter().flatten().any(|sample| !sample.is_finite()) {
            return Err("CLAP produced invalid audio samples".into());
        }
        Ok(result)
    }
}

impl Drop for Instance<'_> {
    fn drop(&mut self) {
        unsafe {
            if self.processing {
                (self.api.stop)(self.api);
            }
            if self.active {
                (self.api.deactivate)(self.api);
            }
            (self.api.destroy)(self.api);
        }
    }
}

fn buffer(channels: &mut [*mut f32; 2]) -> AudioBuffer {
    AudioBuffer {
        data32: channels.as_mut_ptr(),
        data64: null_mut(),
        channels: 2,
        latency: 0,
        constant: 0,
    }
}

unsafe fn string(ptr: *const c_char) -> Result<String, String> {
    if ptr.is_null() {
        return Err("CLAP descriptor string is missing".into());
    }
    let text = unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .map_err(|error| error.to_string())?;
    if text.is_empty() {
        return Err("CLAP descriptor string is blank".into());
    }
    Ok(text.to_owned())
}

unsafe extern "C" fn host_extension(_: *const Host, _: *const c_char) -> *const c_void {
    null()
}
unsafe extern "C" fn ignore_host_request(_: *const Host) {}
unsafe extern "C" fn discard_event(_: *const OutputEvents, _: *const Header) -> bool {
    true
}

unsafe extern "C" fn input_size(input: *const InputEvents) -> u32 {
    let events = unsafe { *(*input).context.cast::<&[ParamEvent]>() };
    events.len() as u32
}

unsafe extern "C" fn input_get(input: *const InputEvents, index: u32) -> *const Header {
    let events = unsafe { *(*input).context.cast::<&[ParamEvent]>() };
    events
        .get(index as usize)
        .map_or(null(), |event| &event.header)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consolidated_unused_slots_never_become_parameter_events() {
        let id = "com.airwindows.consolidated";
        let mut param = Param {
            id: 2_944_917_346,
            flags: 32,
            cookie: null_mut(),
            name: [0; 256],
            module: [0; 1024],
            minimum: 0.0,
            maximum: 1.0,
            default: 0.0,
        };
        for value in [0.0, f64::NAN, -5.5e26, 7.8e31, f64::INFINITY] {
            param.default = value;
            assert_eq!(editable_parameter(id, "-", &param), Ok(None));
            for (plugin, name) in [(id, "Replace"), ("another", "-")] {
                let result = editable_parameter(plugin, name, &param);
                if value == 0.0 {
                    assert_eq!(result.unwrap().unwrap().id, param.id);
                } else {
                    assert!(result.is_err());
                }
            }
        }
    }
}
