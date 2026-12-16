// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! Windows file clipboard and attachment state for the Codex composer.

use crate::ui::{CodexAttachment, CodexChat};
use slint::{Model, ModelRc, VecModel};
use std::path::{Component, Path, PathBuf, Prefix};

// Explorer's OLE drag can suppress CursorMoved until after the drop. Sample
// the pointer at delivery and compare against Slint's logical panel bounds.
pub(crate) fn dropped(paths: &[PathBuf]) -> bool {
    use slint::ComponentHandle;
    use slint::winit_030::WinitWindowAccessor;

    #[repr(C)]
    struct Point { x: i32, y: i32 }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetCursorPos(point: *mut Point) -> i32;
    }

    let mut handled = false;
    crate::host::Shell::with(|shell, app| {
        let ui = app.global::<CodexChat>();
        let area = ui.get_drop_area();
        if area.width <= 0.0 || app.get_keyboard_modal_open() || shell.studio.borrow().on_start {
            return;
        }
        let window = app.window();
        let Some(Ok(origin)) = window.with_winit_window(|native| native.inner_position()) else {
            return;
        };
        let mut point = Point { x: 0, y: 0 };
        // SAFETY: the Win32 POINT is two signed 32-bit coordinates. The
        // pointer remains valid for the duration of this synchronous call.
        if unsafe { GetCursorPos(&mut point) } == 0 { return; }
        let x = (point.x - origin.x) as f32;
        let y = (point.y - origin.y) as f32;
        if in_panel(&area, x, y, window.scale_factor()) {
            // A duplicate file still belongs to chat, never to the media bin.
            handled = true;
            if !ui.get_switching() {
                add_files(&ui, paths.iter().cloned());
            }
        }
    });
    handled
}

fn in_panel(area: &crate::ui::ChatDropArea, x: f32, y: f32, scale: f32) -> bool {
    let (x, y) = (x / scale, y / scale);
    x >= area.left && x < area.left + area.width && y >= area.top && y < area.top + area.height
}

pub(crate) fn file_paths() -> Vec<PathBuf> {
    clipboard_win::get_clipboard(clipboard_win::formats::FileList).unwrap_or_default()
}

pub(crate) fn ime_composing(window: &slint::Window) -> bool {
    use slint::private_unstable_api::re_exports::{TextInput, WindowInner};

    WindowInner::from_pub(window).focus_item.borrow().upgrade()
        .and_then(|item| item.downcast::<TextInput>())
        .is_some_and(|input| {
            !TextInput::FIELD_OFFSETS.preedit_text().apply_pin(input.as_pin_ref()).get().is_empty()
        })
}

fn local_file(path: &Path) -> bool {
    path.is_absolute()
        && matches!(path.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_)))
        && !path.components().any(|part| part == Component::ParentDir)
        && path.file_name().is_some()
}

pub(crate) fn add_files(ui: &CodexChat<'_>, paths: impl IntoIterator<Item = PathBuf>) -> bool {
    let mut attachments: Vec<_> = ui.get_attachments().iter().collect();
    let count = attachments.len();
    for path in paths {
        let (Some(label), Some(name)) = (path.file_name().and_then(|name| name.to_str()), path.to_str())
        else { continue };
        if !local_file(&path) || attachments.iter().any(|file| file.path.as_str().eq_ignore_ascii_case(name)) {
            continue;
        }
        attachments.push(CodexAttachment { path: name.into(), label: label.into() });
    }
    if attachments.len() == count {
        return false;
    }
    ui.set_attachments(ModelRc::new(VecModel::from(attachments)));
    true
}

pub(crate) fn remove_file(ui: &CodexChat<'_>, index: i32) {
    let mut attachments: Vec<_> = ui.get_attachments().iter().collect();
    let Ok(index) = usize::try_from(index) else { return };
    if index < attachments.len() {
        attachments.remove(index);
        ui.set_attachments(ModelRc::new(VecModel::from(attachments)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_visible_panel_receives_a_drop() {
        let mut area = crate::ui::ChatDropArea { left: 224.0, top: 36.0, width: 300.0, height: 450.0 };
        for scale in [1.0, 1.25, 1.5] {
            assert!(in_panel(&area, 500.0 * scale, 470.0 * scale, scale));
        }
        assert!(!in_panel(&area, 223.0, 100.0, 1.0));
        assert!(!in_panel(&area, 524.0, 100.0, 1.0));
        assert!(!in_panel(&area, 250.0, 486.0, 1.0));
        area.width = 0.0;
        assert!(!in_panel(&area, 224.0, 100.0, 1.0));
    }

    #[test]
    fn unicode_attachment_paths_stay_local() {
        for file in [r"C:\素材\脚本.md", r"E:\视频\访谈.mov", r"D:\封面 图.png"] {
            assert!(local_file(Path::new(file)));
        }
        for file in [r"\\server\share\clip.mov", r"C:\素材\..\私有.md", "draft.md"] {
            assert!(!local_file(Path::new(file)));
        }
    }
}
