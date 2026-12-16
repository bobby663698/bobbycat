// SPDX-License-Identifier: AGPL-3.0-or-later
//! Integration checks against compiled Frei0r ABI fixtures.
#![cfg(any(unix, windows))]

use concat_plugin::frei0r::{Filter, FilterSettings};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

fn compile(dir: &Path, name: &str, kind: i32, color: i32) -> PathBuf {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/frei0r_filter.c");
    let library = dir.join(format!("{name}.{}", std::env::consts::DLL_EXTENSION));
    let mut cc = Command::new("gcc");
    cc.arg(if cfg!(target_os = "macos") {
        "-dynamiclib"
    } else {
        "-shared"
    });
    if cfg!(unix) {
        cc.arg("-fPIC");
    }
    assert!(
        cc.arg(format!("-DNAME=\"{name}\""))
            .arg(format!("-DKIND={kind}"))
            .arg(format!("-DCOLOR={color}"))
            .arg(fixture)
            .arg("-o")
            .arg(&library)
            .status()
            .expect("gcc is required to build the Frei0r ABI fixture")
            .success()
    );
    library
}

#[test]
#[ignore = "requires gcc to build native fixture libraries"]
fn native_filters_round_trip_and_report_failures() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.dll");
    assert!(unsafe { Filter::open(&missing) }.is_err());

    let unsupported = compile(dir.path(), "source", 1, 0);
    assert!(unsafe { Filter::open(&unsupported) }.is_err());

    for (name, color) in [("bgra", 0), ("rgba", 1), ("packed", 2)] {
        let path = compile(dir.path(), name, 0, color);
        let mut filter = unsafe { Filter::open(&path) }.unwrap();
        assert_eq!(filter.name(), name);
        assert_eq!(filter.parameters()[0].default, 0.5);
        let settings = FilterSettings {
            plugin_id: name.into(),
            values: [(0, 0.75)].into(),
        };
        let json = serde_json::to_string(&settings).unwrap();
        let restored = serde_json::from_str(&json).unwrap();
        assert_eq!(settings, restored);
        let mut frame = [10, 20, 30, 255].repeat(9);
        filter.apply(&restored, 0.0, 3, 3, &mut frame).unwrap();
        assert_eq!(frame, [150, 20, 30, 255].repeat(9));

        let mut invalid = settings;
        invalid.values.insert(1, 0.5);
        assert!(filter.apply(&invalid, 0.0, 3, 3, &mut frame).is_err());
        assert_eq!(frame, [150, 20, 30, 255].repeat(9));
    }
}

#[test]
#[ignore = "requires the three official Frei0r plugins in BOBBYCAT_FREI0R_DIR"]
fn official_invert_contrast_and_brightness_process_frames() {
    let root = PathBuf::from(std::env::var_os("BOBBYCAT_FREI0R_DIR").unwrap())
        .canonicalize()
        .unwrap();
    for id in ["invert0r", "contrast0r", "brightness"] {
        let path = root.join(format!("{id}.{}", std::env::consts::DLL_EXTENSION));
        let mut filter =
            unsafe { Filter::open(&path) }.unwrap_or_else(|error| panic!("{id}: {error}"));
        assert!(!filter.name().is_empty());

        let mut settings = FilterSettings {
            plugin_id: id.into(),
            values: Default::default(),
        };
        let source = [64, 96, 128, 255].repeat(64);
        let mut default_frame = source.clone();
        filter
            .apply(&settings, 0.0, 8, 8, &mut default_frame)
            .unwrap();
        if id == "invert0r" {
            assert_eq!(&default_frame[..4], &[191, 159, 127, 255]);
        } else {
            assert!(!filter.parameters().is_empty());
            settings.values.insert(0, 0.95);
            let mut edited = source;
            filter.apply(&settings, 0.0, 8, 8, &mut edited).unwrap();
            assert_ne!(
                edited, default_frame,
                "{id} must respond to a parameter edit"
            );
        }
    }
}
