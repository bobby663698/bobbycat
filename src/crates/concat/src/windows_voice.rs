// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

//! Use the same offline zh-CN WinRT adapter as the standalone narration tool.
//! The child receives neither a command built from text nor an output path.

use std::fs::File;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const SCRIPT: &str = include_str!("../../../../tools/Export-ChineseNarration.ps1");

pub fn speak(text: &str, file: Option<&Path>, speed: f32, voice: &str) -> Result<(), String> {
    if text.trim().is_empty() || text.contains('\0') || text.encode_utf16().count() > 3000 {
        return Err("每段旁白需要 1 至 3000 个有效字符。".into());
    }
    let shell = PathBuf::from(std::env::var_os("SystemRoot").ok_or("无法定位 Windows PowerShell")?)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let Some(file) = file else {
        return render(&shell, text, None, speed, voice);
    };
    if !file.is_absolute() || file.extension().is_none_or(|ext| ext != "wav") {
        return Err("请选择工程内的新 WAV 文件。".into());
    }
    let output = File::create_new(file).map_err(|e| format!("无法新建旁白文件：{e}"))?;
    let result = render(&shell, text, Some(output), speed, voice).and_then(|()| {
        let size = file.metadata().map_err(|e| e.to_string())?.len();
        if size <= 44 {
            return Err("系统没有返回有效的语音。".into());
        }
        Ok(())
    });
    if result.is_err() {
        let _ = std::fs::remove_file(file);
    }
    result
}

fn render(
    shell: &Path,
    text: &str,
    output: Option<File>,
    speed: f32,
    voice: &str,
) -> Result<(), String> {
    let mut child = Command::new(shell)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            SCRIPT,
        ])
        .env("BOBBYCAT_SPEECH_TEXT", text)
        .env("BOBBYCAT_SPEECH_SPEED", speed.to_string())
        .env("BOBBYCAT_SPEECH_VOICE", voice)
        .env(
            "BOBBYCAT_SPEECH_PREVIEW",
            if output.is_none() { "1" } else { "0" },
        )
        .stdin(Stdio::null())
        .stdout(output.map_or_else(Stdio::null, Stdio::from))
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()
        .map_err(|e| format!("无法启动 Windows PowerShell：{e}"))?;
    let deadline = Instant::now() + Duration::from_secs(70);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) if status.code() == Some(42) => {
                return Err(
                    "未找到简体中文语音，请先在 Windows 设置中安装中文（简体）语音包。".into(),
                );
            }
            Ok(Some(status)) if status.code() == Some(43) => {
                return Err(format!(
                    "未安装 Microsoft {voice}，请切换音色或安装中文（简体）语音包。"
                ));
            }
            Ok(Some(_)) => return Err("Windows 中文旁白生成失败，请检查系统语音组件。".into()),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("等待 Windows 中文旁白超时或进程异常。".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_narration_is_untouched() {
        let file = std::env::temp_dir().join(format!("bobbycat-voice-{}.wav", std::process::id()));
        let original = File::create_new(&file).unwrap();
        drop(original);
        assert!(speak("不能覆盖", Some(&file), 1.0, "system_default").is_err());
        assert_eq!(std::fs::metadata(&file).unwrap().len(), 0);
        std::fs::remove_file(file).unwrap();
    }
}
