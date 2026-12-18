// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Where the app keeps what belongs to this machine rather than to a
//! project: the recents list, remembered settings, downloaded models.
//!
//! Two directories, named by the app identifier and following each
//! platform's convention for configuration and data. On macOS they are the
//! same folder. On an iPhone the settings are in the sandbox's
//! `Application Support` and the rest in its `Caches`. On Windows the
//! settings roam (`%APPDATA%`) and the models and caches stay on the
//! machine (`%LOCALAPPDATA%`), since gigabytes of model have no business
//! following a domain profile to every PC it logs into. On Linux they
//! follow the XDG split.
//!
//! Or one directory, chosen by the person running the app: a folder named
//! `portable` beside the executable holds both, and nothing is written
//! anywhere else on the machine. That is what makes the zip a portable
//! build - unpack it on a stick, make the folder, and the settings, recents
//! and models travel with it and leave with it.

use std::path::{Path, PathBuf};

/// The app identifier, which is also the folder name everywhere. Every
/// release so far has used it; a phone treats a new one as another app,
/// so it changes only with a domain of the project's own behind it.
pub const IDENTIFIER: &str = "com.bobbycat.editor";

/// The identifier builds of `main` used between 2026-10-26 and
/// 2026-11-04, never released. Those builds moved the folder to it and
/// left a link at the old name, which [`IDENTIFIER`] now finds again;
/// [`adopt`] moves the folder back where there is no link.
const FORMER_IDENTIFIER: &str = "org.standalones.concat";

/// The app's own directories on this machine.
#[derive(Clone, Debug)]
pub struct AppDirs {
    /// Small state: recents, remembered settings, the template library.
    pub config: PathBuf,
    /// Large state: downloaded models.
    pub data: PathBuf,
}

impl AppDirs {
    /// The platform's directories for this app, created lazily by whoever
    /// writes into them - or the `portable` folder beside the executable,
    /// when there is one.
    pub fn locate() -> Result<AppDirs, String> {
        let portable = portable_root();
        let installed = cfg!(windows) && installed_root();
        if !installed && let Some(portable) = &portable {
            return Ok(AppDirs::under(portable));
        }
        let convention = convention(std::env::consts::OS);
        if convention == Convention::Apple {
            let dirs = apple(&home()?, cfg!(target_os = "ios"));
            adopt(&dirs.config);
            adopt(&dirs.data);
            Ok(dirs)
        } else if convention == Convention::Windows {
            let config = std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .ok_or_else(|| "APPDATA is not set".to_owned())?
                .join(IDENTIFIER);
            let data = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .map_or_else(|| config.clone(), |base| base.join(IDENTIFIER));
            adopt(&config);
            adopt(&data);
            move_data(&config, &data);
            if installed {
                if let Some(portable) = portable {
                    migrate_installed_portable(&portable, &data)
                        .map_err(|err| format!("Could not migrate installed user data: {err}"))?;
                }
                if data.join(INSTALLED_CONFIG).is_file() {
                    return Ok(AppDirs::under(&data));
                }
            }
            Ok(AppDirs { config, data })
        } else {
            // Linux follows the XDG split. Android arrives here too: the
            // activity names both bases before the window starts, since an
            // app process there has no home directory to derive them from.
            let base = |variable: &str| {
                std::env::var_os(variable)
                    .map(PathBuf::from)
                    .filter(|path| path.is_absolute())
            };
            let config_base = match base("XDG_CONFIG_HOME") {
                Some(path) => path,
                None => home()?.join(".config"),
            };
            let data_base = match base("XDG_DATA_HOME") {
                Some(path) => path,
                None => home()?.join(".local").join("share"),
            };
            let dirs = AppDirs {
                config: config_base.join(IDENTIFIER),
                data: data_base.join(IDENTIFIER),
            };
            adopt(&dirs.config);
            adopt(&dirs.data);
            Ok(dirs)
        }
    }

    /// Generated runtime data belongs to LocalData for an Inno-installed
    /// editor, including upgrades from the legacy portable layout.
    /// An unpacked portable ZIP continues to keep its data beside the executable.
    pub fn runtime_folder(&self, name: &str) -> PathBuf {
        self.data.join(name)
    }

    /// Both directories under one root. For tests, and for anyone running
    /// a portable build out of a folder.
    pub fn under(root: &Path) -> AppDirs {
        AppDirs {
            config: root.to_path_buf(),
            data: root.to_path_buf(),
        }
    }

    /// Where what the user made and cannot download again is kept - the
    /// Audio page's own sounds, the voices they cloned: `data` everywhere
    /// but an iPhone, whose `data` is `Caches`, which the phone may empty
    /// when it runs short of space and does not back up. There it is
    /// `config`, `Application Support`, which it keeps.
    pub fn library(&self) -> PathBuf {
        if cfg!(target_os = "ios") {
            self.config.clone()
        } else {
            self.data.clone()
        }
    }
}

// Keep the old portable configuration active for upgraded desktop installs.
// Fresh installs retain their normal roaming configuration.
const INSTALLED_CONFIG: &str = ".installed-portable-config";

fn installed_root() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|app| app.join("unins000.exe").is_file()))
        .unwrap_or(false)
}

fn migrate_installed_portable(source: &Path, data: &Path) -> std::io::Result<()> {
    use std::fs;
    let entries = fs::read_dir(source)?.collect::<Result<Vec<_>, _>>()?;
    if entries.iter().any(|entry| {
        !matches!(
            entry.file_name().to_str(),
            Some("cards" | "logs" | "startup" | "updates" | "recents.lock" | "automation.json")
        )
    }) {
        fs::create_dir_all(data)?;
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(data.join(INSTALLED_CONFIG))?;
    }
    for entry in entries {
        let name = entry.file_name();
        // These are a downloaded installer and process-specific sidecars.
        // They are removed by the uninstaller, even if currently locked.
        if matches!(
            name.to_str(),
            Some("updates" | "recents.lock" | "automation.json")
        ) {
            continue;
        }
        let relative = Path::new(&name);
        migrate_entry(
            &entry.path(),
            &data.join(relative),
            &data.join("portable-migration-conflicts").join(relative),
        )?;
    }
    // The folder can still contain the disposable items listed above.
    let _ = fs::remove_dir(source);
    Ok(())
}

// Merge existing destination directories without overwriting any existing
// file. Conflicting legacy bytes are retained in a named recovery directory.
fn migrate_entry(source: &Path, destination: &Path, conflict: &Path) -> std::io::Result<()> {
    use std::fs;
    let ty = fs::symlink_metadata(source)?.file_type();
    if ty.is_symlink() {
        return Err(std::io::Error::other(
            "unexpected link in installed portable data",
        ));
    }
    if ty.is_dir() && (!destination.exists() || destination.is_dir()) {
        fs::create_dir_all(destination)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            migrate_entry(
                &entry.path(),
                &destination.join(entry.file_name()),
                &conflict.join(entry.file_name()),
            )?;
        }
        return fs::remove_dir(source);
    }
    let target = if destination.exists() {
        let mut target = conflict.to_path_buf();
        let mut suffix = 1;
        while target.exists() {
            target = conflict.with_file_name(format!(
                "{}.{}",
                conflict.file_name().unwrap().to_string_lossy(),
                suffix
            ));
            suffix += 1;
        }
        target
    } else {
        destination.to_owned()
    };
    if ty.is_dir() {
        return migrate_entry(source, &target, &target);
    }
    if !ty.is_file() {
        return Err(std::io::Error::other(
            "unexpected file type in installed portable data",
        ));
    }
    fs::create_dir_all(target.parent().unwrap())?;
    // Rename on the same volume; across volumes stage the complete copy
    // before removing the original.
    if fs::rename(source, &target).is_err() {
        let temporary = target.with_file_name(format!(
            ".{}.migration-{}",
            target.file_name().unwrap().to_string_lossy(),
            std::process::id()
        ));
        let result = (|| {
            let mut input = fs::File::open(source)?;
            let mut output = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)?;
            std::io::copy(&mut input, &mut output)?;
            output.sync_all()?;
            drop(output);
            fs::rename(&temporary, &target)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result?;
        fs::remove_file(source)?;
    }
    Ok(())
}

/// The folders under `data`, each named where it is made: models, caches
/// and logs. What is not listed is the settings', and stays in `config`.
const DATA_FOLDERS: [&str; 10] = [
    "cutout-models",  // concat-vision, models.rs
    "whisper-models", // concat-speech, transcribe.rs
    "tts-models",     // concat-speech, tts.rs
    "cards",          // concat, studio.rs
    "titles",         // titles.rs
    "updates",        // updates.rs
    "logs",           // logs.rs
    "audio",          // sounds.rs: the Audio page's own sounds; see `library`
    "voices",         // voices.rs: saved cloned voices; see `library`
    "sounds",         // sounds.rs: BobbyCat's sounds, downloaded on first use
];

/// Moves what an older build kept under `from` - Windows kept models and
/// settings in one roaming folder - into `to`, once: a folder already at
/// `to` is left alone. A rename, so nothing is copied when both are on one
/// volume, as %APPDATA% and %LOCALAPPDATA% are; a folder that will not move
/// stays behind, and is downloaded or rebuilt again where it is now looked
/// for.
fn move_data(from: &Path, to: &Path) {
    if from == to {
        return;
    }
    for name in DATA_FOLDERS {
        let (old, new) = (from.join(name), to.join(name));
        if old.is_dir() && !new.exists() {
            let _ = std::fs::create_dir_all(to);
            let _ = std::fs::rename(&old, &new);
        }
    }
}

/// Moves the folder the former identifier named, beside `folder`, to
/// `folder`, once: the settings, recents, models and the user's own sounds
/// and voices of every build before the rename, so an update does not
/// open on an empty app and fetch every model again. Nothing happens when
/// `folder` exists already or there is nothing to move.
///
/// A link is left where the old folder was, to the new one: a project
/// that took a sound from the Audio page or a saved voice holds its path,
/// under the old name, and finds it through the link. A symbolic link on
/// a Mac and on Linux, a directory junction on Windows, which needs no
/// rights a symbolic link would. A folder that will not move - another
/// volume, something holding it open - is left where it is, and the app
/// starts afresh beside it rather than not at all.
fn adopt(folder: &Path) {
    let (Some(parent), Some(name)) = (folder.parent(), folder.file_name()) else {
        return;
    };
    if name != IDENTIFIER || folder.exists() {
        return;
    }
    let former = parent.join(FORMER_IDENTIFIER);
    if !former.is_dir() || former.is_symlink() {
        return;
    }
    if let Err(error) = std::fs::rename(&former, folder) {
        log::warn!(
            "could not move {} to {}: {error}",
            former.display(),
            folder.display()
        );
        return;
    }
    if let Err(error) = link(folder, &former) {
        log::warn!("could not leave a link at {}: {error}", former.display());
    }
}

#[cfg(unix)]
fn link(target: &Path, at: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, at)
}

#[cfg(windows)]
fn link(target: &Path, at: &Path) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    /// No console window flashing up behind the app's for it.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(at)
        .arg(target)
        .creation_flags(CREATE_NO_WINDOW)
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "mklink /J answered {status}"
        )))
    }
}

#[cfg(not(any(unix, windows)))]
fn link(_target: &Path, _at: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Which platform's rule names the directories.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Convention {
    /// `~/Library/Application Support`, both directories in one.
    Apple,
    /// `%APPDATA%` for the settings, `%LOCALAPPDATA%` for the rest.
    Windows,
    /// The XDG bases, or their defaults under the home directory.
    Xdg,
}

/// The convention for `os`, as `std::env::consts::OS` names it.
///
/// An iPhone is Apple's, as a Mac is: its `HOME` is the app's sandbox,
/// where `Library` is the app's own and the top of the container is not a
/// place the app may make folders. It used to fall through to the XDG branch, and the
/// settings, the recents and the log went to `~/.config` and
/// `~/.local/share`. https://github.com/bobby663698/bobbycat/issues/299
fn convention(os: &str) -> Convention {
    match os {
        "macos" | "ios" => Convention::Apple,
        "windows" => Convention::Windows,
        _ => Convention::Xdg,
    }
}

/// Apple's directories under `home`. A Mac keeps both in one folder in
/// `Application Support`. An iPhone keeps the settings there and the rest -
/// models, caches, logs, every one of them made again or downloaded again
/// when missing - in `Caches`, which the phone does not back up to iCloud
/// and may empty when it runs short of space.
fn apple(home: &Path, phone: bool) -> AppDirs {
    let library = home.join("Library");
    let config = library.join("Application Support").join(IDENTIFIER);
    let data = if phone {
        library.join("Caches").join(IDENTIFIER)
    } else {
        config.clone()
    };
    AppDirs { config, data }
}

/// The `portable` folder beside the executable, when someone has made one.
/// A folder rather than a marker file, because it *is* where everything
/// then goes, and its presence is the whole of the switch: no flag, no
/// setting, nothing to remember. A phone's executable has no such
/// neighbour, and the desktop's never has one unless a person put it there.
fn portable_root() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let folder = exe.parent()?.join("portable");
    folder.is_dir().then_some(folder)
}

fn home() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| "could not locate the home directory".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_directories_are_named_by_the_identifier() {
        let dirs = AppDirs::locate().expect("locates");
        assert!(dirs.config.ends_with(IDENTIFIER));
        assert!(dirs.data.ends_with(IDENTIFIER));
        assert!(dirs.config.is_absolute());
    }

    /// A Mac and an iPhone keep their directories where Apple says to;
    /// Android and Linux take the XDG bases.
    #[test]
    fn an_iphone_follows_apples_convention() {
        assert_eq!(convention("ios"), Convention::Apple);
        assert_eq!(convention("macos"), Convention::Apple);
        assert_eq!(convention("windows"), Convention::Windows);
        assert_eq!(convention("android"), Convention::Xdg);
        assert_eq!(convention("linux"), Convention::Xdg);
    }

    #[test]
    fn a_mac_keeps_one_folder_and_an_iphone_caches_the_rest() {
        let home = Path::new("/home");
        let mac = apple(home, false);
        let support = home
            .join("Library")
            .join("Application Support")
            .join(IDENTIFIER);
        assert_eq!((&mac.config, &mac.data), (&support, &support));
        let phone = apple(home, true);
        assert_eq!(phone.config, support);
        assert_eq!(
            phone.data,
            home.join("Library").join("Caches").join(IDENTIFIER)
        );
    }

    /// A folder under the former identifier moves to the new name with
    /// everything in it, once, and its old path still reaches it.
    #[test]
    fn the_former_identifiers_folder_is_adopted() {
        let root = std::env::temp_dir().join(format!("concat-adopt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let former = root.join(FORMER_IDENTIFIER);
        std::fs::create_dir_all(former.join("voices")).unwrap();
        std::fs::write(former.join("settings.json"), b"{}").unwrap();
        std::fs::write(former.join("voices").join("me.wav"), b"voice").unwrap();

        let folder = root.join(IDENTIFIER);
        adopt(&folder);
        assert!(folder.join("settings.json").is_file());
        assert!(folder.join("voices").join("me.wav").is_file());
        // A project's path under the old name still finds the file.
        assert_eq!(
            std::fs::read(former.join("voices").join("me.wav")).unwrap(),
            b"voice"
        );

        // Run again, nothing changes; and a folder already there is left be.
        adopt(&folder);
        assert!(folder.join("settings.json").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn installed_portable_migration_preserves_conflicts_and_user_data() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("portable");
        let data = root.path().join("local");
        for folder in [&source, &data] {
            std::fs::create_dir_all(folder.join("titles")).unwrap();
        }
        std::fs::write(source.join("settings.json"), b"settings").unwrap();
        std::fs::write(source.join("titles/a"), b"old").unwrap();
        std::fs::write(source.join("titles/b"), b"unique").unwrap();
        std::fs::write(data.join("titles/a"), b"existing").unwrap();
        std::fs::write(source.join("recents.lock"), b"").unwrap();
        migrate_installed_portable(&source, &data).unwrap();
        assert!(data.join(INSTALLED_CONFIG).is_file());
        assert_eq!(
            std::fs::read(data.join("settings.json")).unwrap(),
            b"settings"
        );
        assert_eq!(std::fs::read(data.join("titles/a")).unwrap(), b"existing");
        assert_eq!(std::fs::read(data.join("titles/b")).unwrap(), b"unique");
        assert_eq!(
            std::fs::read(data.join("portable-migration-conflicts/titles/a")).unwrap(),
            b"old"
        );
        assert!(source.join("recents.lock").is_file());
        migrate_installed_portable(&source, &data).unwrap();
    }

    /// An older layout's models move to the new home once, and the settings
    /// beside them stay where they were.
    #[test]
    fn the_models_move_and_the_settings_stay() {
        let root = std::env::temp_dir().join(format!("concat-dirs-{}", std::process::id()));
        let (roaming, local) = (root.join("roaming"), root.join("local"));
        std::fs::create_dir_all(roaming.join("whisper-models")).unwrap();
        std::fs::write(roaming.join("whisper-models").join("base.bin"), b"model").unwrap();
        std::fs::write(roaming.join("settings.json"), b"{}").unwrap();

        move_data(&roaming, &local);
        assert!(local.join("whisper-models").join("base.bin").is_file());
        assert!(!roaming.join("whisper-models").exists());
        assert!(roaming.join("settings.json").is_file());
        assert!(!local.join("settings.json").exists());

        // A second run finds them moved and changes nothing.
        move_data(&roaming, &local);
        assert!(local.join("whisper-models").join("base.bin").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }
}
