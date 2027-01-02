use super::{Error, Run, TaskEvent};
use crate::{
    analysis::{self, Alignment, Chart, Recording, Series},
    archive::{ExperimentArchive, ExperimentEvent, ExperimentInfo},
};
use openape_history::History;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

/// 持久化的写前核查记录。只展示身份，不包含可重放的参数或令牌。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pending {
    /// 任务时间线编号。
    pub task: String,
    /// 人工审批操作号。
    pub operation: u64,
    /// 已批准的模板摘要。
    pub fingerprint: String,
}

/// 按本机设备状态目录共用的持久隔离点，原有任务库可直接重开。
pub struct Store {
    history: History,
    path: PathBuf,
}

impl Store {
    /// 目录由受信任的桌面宿主选定，不能来自工具参数。
    pub fn open(dir: &Path) -> Result<Self, Error> {
        Ok(Self {
            history: History::open(dir).map_err(|_| Error::Storage)?,
            path: dir.join("workflow.pending"),
        })
    }

    /// 复用分页接口查询，缺口标记不可作为成功证明。
    pub fn history(&self) -> &History {
        &self.history
    }

    /// 只读核查。损坏、非普通文件或无法读取时保持隔离。
    pub fn pending(&self) -> Result<Option<Pending>, Error> {
        match fs::symlink_metadata(&self.path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(m) if m.is_file() && m.len() <= 1024 => {}
            _ => return Err(Error::Quarantined),
        }
        let bytes = fs::read(&self.path).map_err(|_| Error::Quarantined)?;
        let p: Pending = serde_json::from_slice(&bytes).map_err(|_| Error::Quarantined)?;
        if !openape_proto::valid_task_id(&p.task)
            || p.fingerprint.len() != 64
            || !p.fingerprint.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(Error::Quarantined);
        }
        Ok(Some(p))
    }

    pub(super) fn ensure_clear(&self) -> Result<(), Error> {
        if super::review::latched(self.path.parent().ok_or(Error::Storage)?)
            || self.pending()?.is_some()
        {
            return Err(Error::Quarantined);
        }
        Ok(())
    }

    pub(super) fn reserve(&self, p: &Pending) -> Result<(), Error> {
        let _guard = super::review::lock(self.path.parent().ok_or(Error::Storage)?)?;
        self.ensure_clear()?;
        let bytes = serde_json::to_vec(p).map_err(|_| Error::Storage)?;
        let mut file = fs::File::create_new(&self.path).map_err(|_| Error::Quarantined)?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|_| Error::Storage)
    }

    pub(super) fn clear(&self, p: &Pending) -> Result<(), Error> {
        if self.pending()?.as_ref() != Some(p) {
            return Err(Error::Quarantined);
        }
        fs::remove_file(&self.path).map_err(|_| Error::Quarantined)
    }
}

impl Run<'_> {
    pub(super) fn pending(&self) -> Pending {
        Pending {
            task: self.task.clone(),
            operation: self.intent.operation.get(),
            fingerprint: self.fingerprint.clone(),
        }
    }

    pub(super) fn record(&mut self, phase: &str) {
        let event = TaskEvent {
            task: self.task.clone(),
            step: self.history.len() as u64 + 1,
            phase: phase.into(),
            unix_ms: now_ms(),
            elapsed_us: u64::try_from(self.started.elapsed().as_micros()).unwrap_or(u64::MAX),
            request: self.intent.operation.get().to_string(),
            diagnostic: self
                .diagnostic
                .map(|code| code.to_string())
                .unwrap_or_default(),
            source: crate::history::source_name(self.intent.actor.source).into(),
            method: "Workflow/Run".into(),
            summary: format!(
                "revision={} write={:?} phase={:?}",
                self.template.revision, self.write, self.phase
            ),
            ..Default::default()
        };
        self.store.history.append(event.clone());
        self.history.push(event);
    }

    /// 只读结果。包含可复算的窗口、输入版本与判定，不包含身份凭据或设备原始回执。
    pub fn report(&self) -> Result<serde_json::Value, Error> {
        if !self.closed() {
            return Err(Error::Phase);
        }
        let generation = self.intent.binding.generation;
        let (before, after) = self.means();
        let mut report = serde_json::json!({
            "schema_version":1,"task":self.task,"operation":self.intent.operation.get().to_string(),
            "template":self.template,"template_sha256":self.fingerprint,
            "generation":{"instance":generation.instance,"epoch":generation.epoch,"revision":generation.revision},
            "script":self.template.script,
            "baseline_sha256":self.baseline,
            "owner_sha256":super::digest(&self.intent.binding.write_owner),
            "exact":super::replay::Exact::capture(self,before,after),
            "stable_from_us":self.window.stable,"triggered_us":self.window.triggered,
            "before":self.window.before,"after":self.window.after,"before_mean":before,"after_mean":after,
            "write":self.write,"outcome":self.phase,"steps":self.history
        });
        if self.write == super::WriteState::Rejected {
            // 归档仍可展示拒写。缺少可复核的凭据时，绝不能凭状态签收。
            let receipt = self
                .store
                .path
                .parent()
                .and_then(|dir| super::review::capture(dir, &report, &self.task).ok());
            report["rejection"] = receipt.unwrap_or(serde_json::Value::Null);
        }
        Ok(report)
    }

    /// 原子导出已有试验归档格式。导出失败只能重做归档，不能重做写入。
    pub fn archive(&self, info: ExperimentInfo, destination: &Path) -> Result<(), Error> {
        let report = self.report()?;
        let info = info
            .with_identifier(&self.task)
            .with_version("workflow", &self.fingerprint)
            .with_version("project", &self.template.project_version);
        let info = if let Some(pin) = &self.template.script {
            info.with_version("script-source", &pin.source)
                .with_version("script-artifact", &pin.artifact)
                .with_version("script-mapping", &pin.mapping)
                .with_version("script-generation", pin.generation.to_string())
        } else {
            info
        };
        let mut archive = ExperimentArchive::new(info).map_err(|_| Error::Archive)?;
        for step in &self.history {
            let mut event = ExperimentEvent::new(step.elapsed_us, &step.phase);
            event.source = step.source.clone();
            event.target = self.task.clone();
            event.detail = step.summary.clone();
            archive.add_event(event).map_err(|_| Error::Archive)?;
        }
        archive
            .add_report(
                "workflow.json",
                serde_json::to_vec_pretty(&report).map_err(|_| Error::Archive)?,
            )
            .map_err(|_| Error::Archive)?;
        let mut csv = String::from("window,time_us,value\n");
        let mut recordings = Vec::new();
        for (name, window) in [
            ("before", &self.window.before),
            ("after", &self.window.after),
        ] {
            if window.is_empty() {
                continue;
            }
            for (time, value) in window {
                csv.push_str(&format!("{name},{time},{value}\n"));
            }
            recordings.push(Recording {
                name: name.into(),
                series: vec![Series::new(&self.template.signal, "", window.clone())],
                event_us: None,
            });
        }
        archive
            .add_report("report.csv", csv.into_bytes())
            .map_err(|_| Error::Archive)?;
        if !recordings.is_empty() {
            let overlay = analysis::overlay(
                &recordings,
                Alignment::Start,
                Some(self.template.max_gap_us),
            )
            .map_err(|_| Error::Archive)?;
            archive
                .add_report(
                    "comparison.svg",
                    Chart::Overlay(overlay).to_svg().into_bytes(),
                )
                .map_err(|_| Error::Archive)?;
        }
        archive.export(destination).map_err(|_| Error::Archive)
    }
}
