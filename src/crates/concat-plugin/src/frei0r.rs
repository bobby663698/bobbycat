// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

use libloading::Library;
use serde::{Deserialize, Serialize};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::path::Path;
use std::ptr::NonNull;

/// Project data. Resolve the ID through the host's explicitly installed filters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FilterSettings {
    /// Stable ID assigned by the host's installation catalog.
    pub plugin_id: String,
    /// Normalized parameter overrides keyed by ABI index.
    pub values: std::collections::BTreeMap<usize, f64>,
}

/// An editable Frei0r parameter.
#[derive(Debug, Clone, PartialEq)]
pub struct Parameter {
    /// Display name.
    pub name: String,
    /// Whether the editor should present a toggle instead of a scalar.
    pub toggle: bool,
    /// Value used when the project has no override.
    pub default: f64,
}

#[repr(C)]
struct PluginInfo {
    name: *const c_char,
    author: *const c_char,
    kind: c_int,
    color: c_int,
    abi: c_int,
    major: c_int,
    minor: c_int,
    count: c_int,
    explanation: *const c_char,
}

#[repr(C)]
struct ParamInfo {
    name: *const c_char,
    kind: c_int,
    explanation: *const c_char,
}

type Create = unsafe extern "C" fn(u32, u32) -> *mut c_void;
type Destroy = unsafe extern "C" fn(*mut c_void);
type ParamValue = unsafe extern "C" fn(*mut c_void, *mut c_void, c_int);
type Update = unsafe extern "C" fn(*mut c_void, f64, *const u32, *mut u32);
type Deinit = unsafe extern "C" fn();

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Pixels([u8; 16]);

/// An initialized native filter library. Keep one handle per installed module.
pub struct Filter {
    name: String,
    parameters: Vec<Parameter>,
    bgra: bool,
    create: Create,
    destroy: Destroy,
    set: ParamValue,
    update: Update,
    deinit: Deinit,
    _library: Library,
}

impl Filter {
    /// Loads an explicitly trusted local native filter and reads its metadata.
    ///
    /// # Safety
    /// The library and its dependencies must be trusted and honor the Frei0r
    /// ABI. The caller must ensure this is the sole initialized handle for the
    /// module until it is dropped.
    pub unsafe fn open(path: &Path) -> Result<Self, String> {
        if !path.is_absolute() || !path.is_file() {
            return Err("Frei0r requires an absolute path to an installed library".into());
        }
        // All callbacks are resolved before init. After init, Filter owns deinit
        // and each successfully constructed instance owns its destruct callback.
        unsafe {
            let library = Library::new(path).map_err(|e| e.to_string())?;
            let init = *library
                .get::<unsafe extern "C" fn() -> c_int>(b"f0r_init")
                .map_err(|e| e.to_string())?;
            let info = *library
                .get::<unsafe extern "C" fn(*mut PluginInfo)>(b"f0r_get_plugin_info")
                .map_err(|e| e.to_string())?;
            let param_info = *library
                .get::<unsafe extern "C" fn(*mut ParamInfo, c_int)>(b"f0r_get_param_info")
                .map_err(|e| e.to_string())?;
            let get = *library
                .get::<ParamValue>(b"f0r_get_param_value")
                .map_err(|e| e.to_string())?;
            let mut filter = Self {
                name: String::new(),
                parameters: Vec::new(),
                bgra: false,
                create: *library
                    .get::<Create>(b"f0r_construct")
                    .map_err(|e| e.to_string())?,
                destroy: *library
                    .get::<Destroy>(b"f0r_destruct")
                    .map_err(|e| e.to_string())?,
                set: *library
                    .get::<ParamValue>(b"f0r_set_param_value")
                    .map_err(|e| e.to_string())?,
                update: *library
                    .get::<Update>(b"f0r_update")
                    .map_err(|e| e.to_string())?,
                deinit: *library
                    .get::<Deinit>(b"f0r_deinit")
                    .map_err(|e| e.to_string())?,
                _library: library,
            };
            if init() == 0 {
                filter.deinit = noop;
                return Err("Frei0r initialization failed".into());
            }
            let mut metadata: PluginInfo = std::mem::zeroed();
            info(&mut metadata);
            if metadata.abi != 1
                || metadata.kind != 0
                || !(0..=2).contains(&metadata.color)
                || !(0..=1024).contains(&metadata.count)
            {
                return Err("Unsupported Frei0r filter metadata".into());
            }
            filter.name = read_name(metadata.name)?;
            filter.bgra = metadata.color == 0;
            let instance = filter.instance(8, 8)?;
            let mut parameters = Vec::new();
            for index in 0..metadata.count {
                let mut param: ParamInfo = std::mem::zeroed();
                param_info(&mut param, index);
                if !matches!(param.kind, 0 | 1) {
                    return Err("Unsupported Frei0r parameter type".into());
                }
                let mut default = 0.0_f64;
                get(
                    instance.ptr.as_ptr(),
                    (&mut default as *mut f64).cast(),
                    index,
                );
                if !(0.0..=1.0).contains(&default) {
                    return Err("Invalid Frei0r parameter default".into());
                }
                parameters.push(Parameter {
                    name: read_name(param.name)?,
                    toggle: param.kind == 0,
                    default,
                });
            }
            drop(instance);
            filter.parameters = parameters;
            Ok(filter)
        }
    }

    /// Returns the display name reported by the module.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns parameter metadata in ABI order.
    pub fn parameters(&self) -> &[Parameter] {
        &self.parameters
    }

    fn instance(&self, width: u32, height: u32) -> Result<Instance<'_>, String> {
        let ptr = NonNull::new(unsafe { (self.create)(width, height) })
            .ok_or("Frei0r instance construction failed")?;
        Ok(Instance { filter: self, ptr })
    }

    /// Applies the filter to a tightly packed RGBA frame in place.
    ///
    /// Dimensions are padded to the ABI's eight-pixel grid, then cropped back.
    /// The frame is left intact on validation and construction errors.
    pub fn apply(
        &mut self,
        settings: &FilterSettings,
        time: f64,
        width: u32,
        height: u32,
        rgba: &mut [u8],
    ) -> Result<(), String> {
        if !(1..=2048).contains(&width)
            || !(1..=2048).contains(&height)
            || rgba.len() != (width * height * 4) as usize
            || !time.is_finite()
            || time < 0.0
        {
            return Err("Invalid Frei0r frame dimensions, length or time".into());
        }
        for (&index, &value) in &settings.values {
            if index >= self.parameters.len() || !(0.0..=1.0).contains(&value) {
                return Err("Invalid Frei0r parameter override".into());
            }
        }
        let padded_width = width.next_multiple_of(8);
        let padded_height = height.next_multiple_of(8);
        let instance = self.instance(padded_width, padded_height)?;
        for (&index, &value) in &settings.values {
            let mut value = if self.parameters[index].toggle {
                f64::from(value >= 0.5)
            } else {
                value
            };
            unsafe {
                (self.set)(
                    instance.ptr.as_ptr(),
                    (&mut value as *mut f64).cast(),
                    index as c_int,
                )
            };
        }
        let count = (padded_width * padded_height / 4) as usize;
        let mut input = vec![Pixels([0; 16]); count];
        let mut output = vec![Pixels([0; 16]); count];
        let stride = (padded_width * 4) as usize;
        // Pixels is an aligned, padding-free byte block, so these byte views
        // cover exactly the initialized allocation.
        let data =
            unsafe { std::slice::from_raw_parts_mut(input.as_mut_ptr().cast::<u8>(), count * 16) };
        for (src, dst) in rgba
            .chunks_exact((width * 4) as usize)
            .zip(data.chunks_exact_mut(stride))
        {
            dst[..src.len()].copy_from_slice(src);
            if self.bgra {
                for pixel in dst[..src.len()].chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
            }
        }
        unsafe {
            (self.update)(
                instance.ptr.as_ptr(),
                time,
                input.as_ptr().cast(),
                output.as_mut_ptr().cast(),
            )
        };
        let data = unsafe { std::slice::from_raw_parts(output.as_ptr().cast::<u8>(), count * 16) };
        for (dst, src) in rgba
            .chunks_exact_mut((width * 4) as usize)
            .zip(data.chunks_exact(stride))
        {
            dst.copy_from_slice(&src[..dst.len()]);
            if self.bgra {
                for pixel in dst.chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
            }
        }
        Ok(())
    }
}

unsafe extern "C" fn noop() {}

impl Drop for Filter {
    fn drop(&mut self) {
        unsafe { (self.deinit)() };
    }
}

struct Instance<'a> {
    filter: &'a Filter,
    ptr: NonNull<c_void>,
}

impl Drop for Instance<'_> {
    fn drop(&mut self) {
        unsafe { (self.filter.destroy)(self.ptr.as_ptr()) };
    }
}

unsafe fn read_name(ptr: *const c_char) -> Result<String, String> {
    if ptr.is_null() {
        return Err("Missing Frei0r name".into());
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .map(str::to_owned)
        .map_err(|e| e.to_string())
}
