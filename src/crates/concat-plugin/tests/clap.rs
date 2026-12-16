// SPDX-License-Identifier: AGPL-3.0-or-later
//! Loads a repository-owned CLAP fixture through the real native ABI.
#![cfg(any(unix, windows))]

use std::path::Path;
use std::process::Command;

use concat_plugin::clap::{Module, Settings, candidates};

#[test]
#[ignore = "requires gcc to build a repository-owned CLAP fixture"]
fn pinned_stereo_gain_is_discovered_processed_bypassed_and_reopened() {
    let dir = tempfile::tempdir().unwrap();
    let plugin = dir.path().join("gain.clap");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/clap_gain.c");
    let mut compile = Command::new("gcc");
    compile.arg(if cfg!(target_os = "macos") {
        "-dynamiclib"
    } else {
        "-shared"
    });
    if cfg!(unix) {
        compile.arg("-fPIC");
    }
    assert!(
        compile
            .arg(fixture)
            .arg("-o")
            .arg(&plugin)
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(dir.path().join("ignore.dll"), []).unwrap();

    let candidates = candidates(dir.path()).unwrap();
    assert_eq!(candidates, [plugin.canonicalize().unwrap()]);

    let id = "org.bobbycat.fixture.gain";
    let mut settings = Settings {
        plugin_id: id.into(),
        parameters: [(29, 0.5)].into(),
        bypass: false,
    };
    let encoded = serde_json::to_string(&settings).unwrap();
    let input = vec![[0.25, -0.5]; 2301];
    {
        let module = unsafe { Module::open(dir.path(), &plugin) }.unwrap();
        assert_eq!(module.descriptors().unwrap()[0].id, id);
        let parameters = module.parameters(id).unwrap();
        assert_eq!((parameters[0].id, parameters[0].default), (29, 1.0));
        assert_eq!(
            module.process_stereo(&settings, 48_000, &input).unwrap(),
            vec![[0.125, -0.25]; 2301]
        );

        settings.bypass = true;
        assert_eq!(
            module.process_stereo(&settings, 48_000, &input).unwrap(),
            input
        );
        settings.bypass = false;
        settings.parameters.insert(29, 10.0);
        assert!(
            module
                .process_stereo(&settings, 48_000, &input)
                .unwrap_err()
                .contains("range")
        );
    }
    let reopened = unsafe { Module::open(dir.path(), &plugin) }.unwrap();
    let saved = serde_json::from_str(&encoded).unwrap();
    assert_eq!(
        reopened.process_stereo(&saved, 48_000, &input).unwrap(),
        vec![[0.125, -0.25]; 2301]
    );
    let elsewhere = tempfile::tempdir().unwrap();
    assert!(unsafe { Module::open(elsewhere.path(), &plugin) }.is_err());
}
