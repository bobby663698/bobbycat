// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! The editor window as a program: what a desktop or an iPhone launches.
//! Everything is in the library; see `lib.rs`.

// Hide the console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod launch;
#[cfg(windows)]
mod windows_voice;

use launch::Launch;

fn main() -> Result<(), slint::PlatformError> {
    // First of all, so that even `--version` says where it crashed if it
    // does: v0.2.7-rc.4's Windows on ARM build died there with nothing
    // but an exit code (#326). It writes to standard error until the log
    // opens, and to both after.
    concat_host::crash::catch();
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--transcribe-srt")) {
        return transcribe_srt::run(std::env::args_os().skip(2))
            .map_err(slint::PlatformError::Other);
    }
    #[cfg(windows)]
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--migrate-installed-data"))
        && std::env::args_os().len() == 2
    {
        concat_host::AppDirs::locate().map_err(slint::PlatformError::Other)?;
        return Ok(());
    }
    // Generated effect thumbnails can be rebuilt; this never clears projects,
    // downloaded models, logs, or a live startup marker.
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--clear-card-cache"))
        && std::env::args_os().len() == 2
    {
        let dirs = concat_host::AppDirs::locate().map_err(slint::PlatformError::Other)?;
        let folder = dirs.runtime_folder("cards");
        let removed = concat_host::cards::clear_generated(&folder)
            .map_err(|err| slint::PlatformError::Other(err.to_string()))?;
        println!("BobbyCat card cache: removed {removed} files");
        return Ok(());
    }
    let launch = launch::parse(std::env::args_os().skip(1));
    // Before the log, the GPU and the window: all this proves is that the
    // executable and the libraries it links were loaded, and it should
    // prove nothing else. A write that fails - a closed pipe, a GUI build
    // with no standard output - is not a reason to panic.
    if launch == Ok(Launch::Version) {
        use std::io::Write;
        let _ = writeln!(std::io::stdout(), "bobbycat {}", env!("CARGO_PKG_VERSION"));
        #[cfg(windows)]
        {
            let install = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf));
            let config = std::env::var_os("APPDATA")
                .map(std::path::PathBuf::from)
                .map(|p| p.join(concat_host::dirs::IDENTIFIER));
            let local = std::env::var_os("LOCALAPPDATA")
                .map(std::path::PathBuf::from)
                .map(|p| p.join(concat_host::dirs::IDENTIFIER));
            let portable = install
                .as_ref()
                .map(|p| p.join("portable"))
                .filter(|p| p.is_dir());
            let installed = install
                .as_ref()
                .is_some_and(|p| p.join("unins000.exe").is_file());
            let runtime = if installed {
                local.as_ref().or(config.as_ref())
            } else {
                portable.as_ref().or(local.as_ref()).or(config.as_ref())
            };
            let _ = writeln!(
                std::io::stderr(),
                "diagnostics: install={install:?} logs={:?} pid={} port=none config={:?} localData={local:?}",
                runtime.map(|p| p.join("logs")),
                std::process::id(),
                if installed
                    && local
                        .as_ref()
                        .is_some_and(|path| path.join(".installed-portable-config").is_file())
                {
                    local.as_ref()
                } else if installed {
                    config.as_ref()
                } else {
                    portable.as_ref().or(config.as_ref())
                }
            );
        }
        return Ok(());
    }
    // The API's contract, for a client generator or the docs: no log, no
    // GPU, nothing on standard output but the document.
    if matches!(launch, Ok(Launch::Schema | Launch::McpSchema)) {
        use std::io::Write;
        let schema = if launch == Ok(Launch::McpSchema) {
            serde_json::json!({ "tools": concat_mcp::tools::Toolbox::new().list() })
        } else {
            concat_api::contract_schema()
        };
        let text = serde_json::to_string_pretty(&schema)
            .map_err(|error| slint::PlatformError::Other(error.to_string()))?;
        let _ = writeln!(std::io::stdout(), "{text}");
        return Ok(());
    }
    // Before the log and the window too: what this proves is that whisper's
    // CPU kernels load on this CPU, and nothing else should be in the way.
    if launch == Ok(Launch::WhisperCpu) {
        use std::io::Write;
        let cpu = concat_speech::transcribe::cpu_backend().map_err(slint::PlatformError::Other)?;
        let _ = writeln!(std::io::stdout(), "whisper runs on {cpu}");
        return Ok(());
    }
    // Register only the executable that serves --worker export, never a
    // library host or test harness. Both the window API and MCP use it.
    #[cfg(windows)]
    if matches!(
        &launch,
        Ok(Launch::Normal(_) | Launch::Software | Launch::Mcp(_))
    ) {
        // Even a failed lookup must keep API exports out of the editor.
        concat_host::export_apart::serve_from(std::env::current_exe().unwrap_or_default());
    }
    // An agent's MCP server: no window, no GPU, and standard output kept
    // for the protocol alone. The engine's log goes to standard error,
    // which the agent's client shows; not to a file, where every agent
    // session would push one of the window's own logs out of the folder.
    if let Ok(Launch::Mcp(mode)) = launch {
        #[cfg(windows)]
        concat_speech::tts::set_system_voice(Box::new(windows_voice::speak));
        let mode = mode
            .or_else(|| {
                std::env::var("CONCAT_MCP_MODE")
                    .ok()
                    .and_then(|word| concat_mcp::Mode::parse(&word))
            })
            .unwrap_or_default();
        let _ = concat_host::logs::open_console(None);
        return concat_mcp::run(mode).map_err(|error| {
            log::error!("api: the MCP server for an agent stopped: {error}; BobbyCat exits");
            slint::PlatformError::Other(error)
        });
    }
    // Risky work in a process of its own: the export runs on a device this
    // helper opens, so a driver that crashes takes only this process down,
    // not the editor. Log to standard error, answers on standard output.
    if let Ok(Launch::Worker(job)) = &launch {
        let _ = concat_host::logs::open_console(None);
        let table = [concat_worker::entry::<concat_host::export_apart::Export>()];
        std::process::exit(concat_worker::serve(&table, job));
    }
    // A desktop's console is its standard error, which a packaged build
    // has wired to nowhere; hence the file underneath it.
    concat::open_logging(None);
    #[cfg(windows)]
    concat_speech::tts::set_system_voice(Box::new(windows_voice::speak));
    // A failure here is the one this binary would otherwise swallow: with
    // no console, the runtime's "Error: ..." on standard error is lost.
    // https://github.com/bobby663698/bobbycat/issues/135
    let launch = launch
        .map_err(slint::PlatformError::Other)
        .inspect_err(concat::report_startup_failure)?;
    match launch {
        Launch::Normal(project) => {
            concat::run_with_project(project).inspect_err(concat::report_startup_failure)
        }
        Launch::Software => {
            concat::draw_in_software();
            concat::run_with_project(None).inspect_err(concat::report_startup_failure)
        }
        // Logged and returned, never put up in a dialog: a smoke run is a
        // machine's, and a modal box with nobody to press OK would hang it
        // rather than fail it. Returning the error exits non-zero.
        Launch::Smoke => concat::smoke().inspect_err(|error| {
            log::error!("smoke: could not start: {error}");
        }),
        Launch::SmokeExport(clip) => concat::smoke_export(clip).inspect_err(|error| {
            log::error!("smoke: could not start: {error}");
        }),
        // Answered above, before the log was opened.
        Launch::Version
        | Launch::Schema
        | Launch::McpSchema
        | Launch::WhisperCpu
        | Launch::Mcp(_)
        | Launch::Worker(_) => Ok(()),
    }
}

mod transcribe_srt;
