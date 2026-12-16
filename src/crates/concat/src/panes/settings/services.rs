// SPDX-License-Identifier: AGPL-3.0-or-later
//! One optional external connector per purpose. Installation and consent are separate.
use std::{collections::BTreeMap, fs, io::Read, path::Path, time::Duration};

use serde::{Deserialize, Serialize};
use slint::{ModelRc, VecModel};

use crate::{host, platform, studio::Studio, ui::ServiceRow};

const PURPOSES: [(&str, &str, &str); 9] = [
    ("transcription", "转录", "Transcription"),
    ("speech", "配音", "Speech"),
    ("translation", "翻译", "Translation"),
    ("matting", "抠像", "Matting"),
    ("image", "图像", "Image"),
    ("video", "视频", "Video"),
    ("music", "音乐", "Music"),
    ("sound", "音效", "Sound"),
    ("search", "搜索", "Search"),
];

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Connector {
    purpose: String,
    provider: String,
    version: String,
    model: String,
    capabilities_url: String,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
struct Installed {
    connector: Connector,
    allowed: bool,
}

type Registry = BTreeMap<String, Installed>;

#[derive(Default)]
pub(super) struct Hub {
    entries: Registry,
    results: BTreeMap<String, String>,
    pending: BTreeMap<String, u64>,
    generation: u64,
    pub(super) notice: String,
}

fn read_profile(path: &Path) -> Result<Connector, String> {
    let mut data = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(16385).read_to_end(&mut data))
        .map_err(|e| e.to_string())?;
    if data.len() > 16384 {
        return Err("连接器配置过大".into());
    }
    let connector: Connector =
        serde_json::from_slice(&data).map_err(|_| "请选择 BobbyCat 连接器 JSON，不要写入密钥。")?;
    connector.check()?;
    Ok(connector)
}

impl Connector {
    fn check(&self) -> Result<(), String> {
        if !PURPOSES.iter().any(|(key, _, _)| *key == self.purpose)
            || [&self.provider, &self.version, &self.model]
                .iter()
                .any(|item| {
                    item.trim().is_empty() || item.len() > 128 || item.chars().any(char::is_control)
                })
        {
            return Err("请核对用途、服务商、版本和模型名称。".into());
        }
        let url = &self.capabilities_url;
        let authority = url
            .split_once("://")
            .map_or("", |(_, s)| s.split('/').next().unwrap_or(""));
        let local = authority.split_once(':').is_some_and(|(name, port)| {
            name == "127.0.0.1" && port.parse::<u16>().is_ok_and(|n| n > 0)
        });
        if authority.is_empty()
            || url.len() > 512
            || url.contains(['@', '?', '#', '\\'])
            || url.chars().any(|ch| ch.is_control() || ch.is_whitespace())
            || !(url.starts_with("https://") || local && url.starts_with("http://"))
        {
            return Err("请使用不含凭据和查询参数的 HTTPS 能力地址或本机测试地址。".into());
        }
        Ok(())
    }

    fn probe(&self) -> Result<(), String> {
        self.check()?;
        // Never send a project, a prompt or credentials. Do not follow redirects.
        let response = ureq::builder()
            .redirects(0)
            .timeout(Duration::from_secs(8))
            .build()
            .get(&self.capabilities_url)
            .call()
            .map_err(|err| match err {
                ureq::Error::Status(status, _) => format!("HTTP {status}"),
                _ => "网络连接失败".to_owned(),
            })?;
        if response.status() != 200 {
            return Err(format!("HTTP {}", response.status()));
        }
        let mut buf = Vec::new();
        response
            .into_reader()
            .take(65537)
            .read_to_end(&mut buf)
            .map_err(|_| "响应读取失败")?;
        if buf.len() > 65536 {
            return Err("能力清单过大".into());
        }
        let data: serde_json::Value =
            serde_json::from_slice(&buf).map_err(|_| "服务未返回 JSON")?;
        if data["services"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|row| row["purpose"] == self.purpose && row["model"] == self.model)
        }) {
            Ok(())
        } else {
            Err("服务未列出此用途与模型".into())
        }
    }
}

fn persist(path: &Path, entries: &Registry) -> Result<(), String> {
    let dir = path.parent().ok_or("连接器目录不存在")?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let staged = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    serde_json::to_writer_pretty(staged.as_file(), entries).map_err(|e| e.to_string())?;
    staged.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

impl Hub {
    pub(super) fn reload(&mut self, data: &Path) {
        let path = data.join("service-connectors.json");
        self.notice.clear();
        self.results.clear();
        self.pending.clear();
        self.entries.clear();
        if !path.exists() {
            return;
        }
        match fs::read(path)
            .ok()
            .and_then(|data| serde_json::from_slice::<Registry>(&data).ok())
        {
            Some(entries)
                if entries
                    .iter()
                    .all(|(k, v)| k == &v.connector.purpose && v.connector.check().is_ok()) =>
            {
                self.entries = entries;
            }
            _ => {
                self.notice =
                    "连接器配置损坏，保留原文件。请先修复 service-connectors.json。".into()
            }
        }
    }

    pub(super) fn rows(&self) -> ModelRc<ServiceRow> {
        let zh = crate::i18n::current() == "zh-Hans";
        ModelRc::new(VecModel::from(
            PURPOSES
                .iter()
                .map(|&(purpose, cn, en)| {
                    let entry = self.entries.get(purpose);
                    let info = entry
                        .map(|e| {
                            let c = &e.connector;
                            format!(
                                "{} · {} · {}\n{}",
                                c.provider, c.model, c.version, c.capabilities_url
                            )
                        })
                        .unwrap_or_else(|| {
                            if zh {
                                "未安装外部连接器"
                            } else {
                                "No connector"
                            }
                            .to_owned()
                        });
                    ServiceRow {
                        purpose: purpose.into(),
                        title: (if zh { cn } else { en }).into(),
                        info: info.into(),
                        installed: entry.is_some(),
                        allowed: entry.is_some_and(|i| i.allowed),
                        busy: self.pending.contains_key(purpose),
                        result: self
                            .results
                            .get(purpose)
                            .map(String::as_str)
                            .unwrap_or("")
                            .into(),
                    }
                })
                .collect::<Vec<_>>(),
        ))
    }

    fn edit(
        &mut self,
        data: &Path,
        purpose: &str,
        action: &str,
        profile: Option<Connector>,
    ) -> Result<(), String> {
        let path = data.join("service-connectors.json");
        let mut next = self.entries.clone();
        if path.exists() {
            let saved = fs::read(&path).map_err(|e| e.to_string())?;
            if !serde_json::from_slice::<Registry>(&saved).is_ok_and(|r| r == next) {
                return Err("配置可能已被修改，请重开设置检查。".into());
            }
        }
        match action {
            "install" => {
                let c = profile.ok_or("缺少配置")?;
                c.check()?;
                if c.purpose != purpose {
                    return Err("连接器与所选用途不符。".into());
                }
                next.insert(
                    purpose.to_owned(),
                    Installed {
                        connector: c,
                        allowed: false,
                    },
                );
            }
            "remove" => {
                next.remove(purpose);
            }
            "allow" | "revoke" => {
                next.get_mut(purpose).ok_or("请先安装连接器")?.allowed = action == "allow";
            }
            _ => return Err("未知操作".into()),
        }
        persist(&path, &next)?;
        self.entries = next;
        self.pending.remove(purpose);
        self.results.remove(purpose);
        Ok(())
    }

    pub(super) fn action(&mut self, studio: &Studio, key: String, action: &str) {
        let data = studio.host.dirs.data.clone();
        self.notice.clear();
        if action == "install" {
            host::after_dialog(
                || {
                    platform::pick_files("选择连接器 JSON", Some(("BobbyCat", &["json"])))?
                        .into_iter()
                        .next()
                },
                move |studio, _, _, file| {
                    let hub = &mut studio.settings.services;
                    hub.notice = match read_profile(&file)
                        .and_then(|c| hub.edit(&data, &key, "install", Some(c)))
                    {
                        Ok(()) => "配置已保存。请核对地址后单独授权。".into(),
                        Err(err) => err,
                    };
                },
            );
        } else if action == "test" {
            let Some(entry) = self.entries.get(&key).filter(|e| e.allowed) else {
                return;
            };
            if self.pending.contains_key(&key) {
                return;
            }
            self.generation += 1;
            let id = self.generation;
            let connector = entry.connector.clone();
            self.pending.insert(key.clone(), id);
            self.results.remove(&key);
            host::spawn_long(
                move || connector.probe(),
                move |studio, _, _, result| {
                    let hub = &mut studio.settings.services;
                    if hub.pending.get(&key) != Some(&id) {
                        return;
                    }
                    hub.pending.remove(&key);
                    hub.results.insert(
                        key,
                        match result {
                            Ok(()) => "连接成功 · 已核对用途和模型".into(),
                            Err(err) => format!("连接失败 · {err}"),
                        },
                    );
                },
            );
        } else if let Err(err) = self.edit(&data, &key, action, None) {
            self.notice = err;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, net::TcpListener};

    fn sample(purpose: &str, url: &str) -> Connector {
        Connector {
            purpose: purpose.into(),
            provider: "本机".into(),
            version: "1".into(),
            model: "demo".into(),
            capabilities_url: url.into(),
        }
    }

    #[test]
    fn all_purposes_require_fresh_consent_on_update_and_survive_reopen() {
        let folder = tempfile::tempdir().unwrap();
        let mut hub = Hub::default();
        for (key, _, _) in PURPOSES {
            let mut profile = sample(key, "http://127.0.0.1:9100/services");
            hub.edit(folder.path(), key, "install", Some(profile.clone()))
                .unwrap();
            assert!(!hub.entries[key].allowed);
            hub.edit(folder.path(), key, "allow", None).unwrap();
            hub.reload(folder.path());
            assert!(hub.entries[key].allowed);
            profile.version = "2".into();
            hub.edit(folder.path(), key, "install", Some(profile))
                .unwrap();
            assert!(!hub.entries[key].allowed);
        }
        assert_eq!(hub.entries.len(), 9);
        for (key, _, _) in PURPOSES {
            hub.edit(folder.path(), key, "remove", None).unwrap();
        }
        hub.reload(folder.path());
        assert!(hub.entries.is_empty());
    }

    #[test]
    fn connector_requires_model_match_and_can_retry_each_purpose() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/capabilities", listener.local_addr().unwrap());
        let peer = std::thread::spawn(move || {
            for (key, _, _) in PURPOSES {
                for model in ["other", "demo"] {
                    let (mut socket, _) = listener.accept().unwrap();
                    let mut request = String::new();
                    for line in std::io::BufRead::lines(std::io::BufReader::new(&socket)) {
                        let line = line.unwrap();
                        if line.is_empty() {
                            break;
                        }
                        request.push_str(&line);
                    }
                    assert!(request.starts_with("GET /capabilities "));
                    assert!(!request.to_lowercase().contains("authorization:"));
                    let body =
                        serde_json::json!({"services":[{"purpose":key,"model":model}]}).to_string();
                    write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                    .unwrap();
                }
            }
        });
        for (key, _, _) in PURPOSES {
            let profile = sample(key, &url);
            assert!(profile.probe().unwrap_err().contains("未列出"));
            profile.probe().unwrap();
        }
        peer.join().unwrap();
    }

    #[test]
    fn connector_rejects_unknown_fields_and_does_not_clobber_corrupt_files() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("service-connectors.json");
        fs::write(&file, b"{").unwrap();
        let mut hub = Hub::default();
        hub.reload(folder.path());
        let good = sample("music", "https://example.org/services");
        assert!(
            hub.edit(folder.path(), "music", "install", Some(good.clone()))
                .is_err()
        );
        assert_eq!(fs::read(&file).unwrap(), b"{");
        let mut input = serde_json::to_value(good).unwrap();
        input["key"] = "forbidden".into();
        fs::write(&file, input.to_string()).unwrap();
        assert!(read_profile(&file).is_err());
        for url in [
            "http://example.org",
            "https://a@b",
            "https://host/?key=test",
            "file:///tmp",
        ] {
            assert!(sample("music", url).check().is_err());
        }
    }
}
