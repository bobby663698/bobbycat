// SPDX-License-Identifier: AGPL-3.0-or-later
//! A list names cuts on the current timeline. The export form owns all
//! paths, settings and codecs. No row may supply an input or output path.

use std::io::Read;
use std::path::{Path, PathBuf};

use concat_project::{DocumentSettings, Project, shorts};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    ExportPlan,
    export_queue::{output_identity, same_output},
    file_name, quality,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cut {
    name: String,
    start: f64,
    end: f64,
}

impl Cut {
    fn checked(value: Value) -> Result<Self, String> {
        let mut cut: Self = serde_json::from_value(value).map_err(|e| e.to_string())?;
        let name = file_name(&cut.name).ok_or("名称不能为空或包含路径")?;
        let stem = name
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        let device_number = stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|n| {
                matches!(
                    n,
                    "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            });
        if name.ends_with('.')
            || name.starts_with('.')
            || name.encode_utf16().count() > 100
            || matches!(
                stem.as_str(),
                "CON" | "AUX" | "NUL" | "PRN" | "CONIN$" | "CONOUT$"
            )
            || device_number
        {
            return Err("请使用普通文件名".into());
        }
        if !cut.start.is_finite() || !cut.end.is_finite() || cut.start < 0. || cut.start >= cut.end
        {
            return Err("区间必须满足 0 ≤ 开始秒数 < 结束秒数".into());
        }
        cut.name = name;
        Ok(cut)
    }
}

pub(super) struct Prepared {
    pub plan: ExportPlan,
    pub directory: PathBuf,
    pub destination: PathBuf,
    pub name: String,
}

pub(super) struct Batch {
    pub rows: Vec<Prepared>,
    pub notice: String,
}

fn parse(path: &Path) -> Result<Vec<Value>, String> {
    const LIMIT: u64 = 256 * 1024;
    let mut data = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(LIMIT + 1).read_to_end(&mut data))
        .map_err(|e| e.to_string())?;
    if data.len() as u64 > LIMIT {
        return Err("清单请控制在 256 KB 内".into());
    }
    let list: Vec<Value> =
        serde_json::from_slice(data.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&data))
            .map_err(|e| format!("清单应为 JSON 数组 · {e}"))?;
    if !(1..=64).contains(&list.len()) {
        return Err("每批可处理 1–64 条，请分批导入".into());
    }
    Ok(list)
}

pub(super) fn prepare(
    path: &Path,
    template: ExportPlan,
    base: Project,
    settings: DocumentSettings,
    mut reserved: Vec<PathBuf>,
) -> Result<Batch, String> {
    let entries = parse(path)?;
    let folder = Path::new(&template.spec.output)
        .parent()
        .ok_or("请选择导出目录")?;
    let canonical = folder
        .canonicalize()
        .map_err(|e| format!("请选择已存在的导出目录 · {e}"))?;
    if !folder.is_dir()
        || canonical.starts_with(template.folder.canonicalize().map_err(|e| e.to_string())?)
    {
        return Err("请在原工程以外选择一个已有的导出目录".into());
    }
    let mut manifest = Vec::new();
    let mut rows = Vec::new();
    let mut first_failure = None;
    for (i, row) in entries.into_iter().enumerate() {
        let prepared = (|| -> Result<Prepared, String> {
            let cut = Cut::checked(row)?;
            let output = folder.join(format!("{}.{}", cut.name, template.spec.codec.container()));
            let destination = output_identity(&output);
            if reserved.iter().any(|p| same_output(p, &destination))
                || output.try_exists().map_err(|e| e.to_string())?
            {
                return Err(format!("{} 已存在或已在队列，不重复导出", cut.name));
            }
            let span = shorts::Span {
                start: cut.start,
                end: cut.end,
            };
            let saved = crate::short_project::extract(
                &base,
                &template.project,
                shorts::Selection::Range(span),
            )
            .map_err(|e| e.to_string())?;
            // Save the user's override layer independently, but render the
            // projected view exactly as it appeared when the list was chosen.
            let view = shorts::extract(
                &template.project,
                &template.project.active_timeline_id,
                shorts::Selection::Range(span),
            )
            .map_err(|e| e.to_string())?;
            let directory = folder.join(format!("项目-{}", cut.name));
            crate::short_project::save(&saved, &template.folder, &directory, settings.clone())?;
            let mut plan = template.clone();
            plan.project = view.project;
            plan.spec.output = output.to_string_lossy().into_owned();
            reserved.push(destination.clone());
            Ok(Prepared {
                plan,
                directory,
                destination,
                name: format!("{} · {:.2}–{:.2} 秒", cut.name, cut.start, cut.end),
            })
        })();
        match prepared {
            Ok(item) => {
                manifest.push(json!({"row":i+1,"cut":item.name,"project":item.directory,
                                      "output":item.plan.spec.output,"status":"pending"}));
                rows.push(item);
            }
            Err(error) => {
                first_failure.get_or_insert_with(|| format!("第 {} 条 · {error}", i + 1));
                manifest.push(json!({"row":i+1,"status":"failed","error":error}));
            }
        }
    }
    let log = quality::record(folder, "BobbyCat-批量清单-", &manifest)
        .unwrap_or_else(|e| format!("记录未保存 · {e}"));
    let mut notice = format!(
        "另存并加入队列 {} 条，未加入 {} 条 · {log}",
        rows.len(),
        manifest.len() - rows.len()
    );
    if let Some(error) = first_failure {
        notice.push_str(&format!("\n{error}"));
    }
    Ok(Batch { rows, notice })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_controls_neither_paths_nor_device_names() {
        for name in [
            "",
            ".",
            "..",
            "../film",
            r"..\film",
            "D:movie",
            "a/b",
            "AUX.txt",
            "NUL ",
            "con",
            "CoM1",
            "lpt³",
            "movie.",
            "a:b",
            "title\nmore",
        ] {
            assert!(
                Cut::checked(json!({"name":name,"start":0,"end":1})).is_err(),
                "{name}"
            );
        }
        assert!(Cut::checked(json!({"name":"film","start":0,"end":1,"path":"elsewhere"})).is_err());
    }

    #[test]
    fn malformed_middle_row_does_not_lose_other_projects_or_replace_them_on_retry() {
        let (_root, mut studio, _) = crate::studio::seeded_studio();
        let dir = tempfile::tempdir().unwrap();
        let mut pane = super::super::ExportPane::default();
        pane.folder = dir.path().to_string_lossy().into_owned();
        let plan = pane.plan(&mut studio).unwrap();
        let session = studio.session.as_ref().unwrap();
        let base = session.base_project().clone();
        let list = dir.path().join("jobs.json");
        let run = || {
            prepare(
                &list,
                plan.clone(),
                base.clone(),
                session.settings(),
                Vec::new(),
            )
            .unwrap()
        };
        let rows = |middle| {
            json!([
                {"name":"开场","start":0,"end":0.5},
                {"name":"中段","start":0,"end":middle},
                {"name":"尾声","start":0,"end":0.5}
            ])
        };
        std::fs::write(&list, rows(-0.5).to_string()).unwrap();
        let first = run();
        assert_eq!(first.rows.len(), 2, "{}", first.notice);
        assert!(first.rows.iter().all(|r| r.directory.is_dir()));
        assert!(first.notice.contains("第 2 条"));
        std::fs::write(&list, rows(0.5).to_string()).unwrap();
        let next = run();
        assert_eq!(next.rows.len(), 1, "{}", next.notice);
        assert!(next.rows[0].name.starts_with("中段"));
        assert_eq!(session.base_project(), &base);
    }
}
