//! 仅供工作台人工核对。不能从请求反序列化票据，不执行写入、续租或重试。
mod latch;
mod proof;
mod rejected;
pub(super) use rejected::capture;
#[cfg(test)]
mod tests;
use super::{Error, Pending, RunWatch, Store, Template, digest};
use crate::{
    archive::ExperimentArchive,
    assist_transaction::ConfigTransactionBinding,
    editor::{Action, Editor},
    package::read_limited,
};
pub use latch::{Emergency, latched};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn require(ok: bool) -> Result<(), Error> {
    if ok { Ok(()) } else { Err(Error::Quarantined) }
}

pub(super) fn lock(dir: &Path) -> Result<File, Error> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("workflow.review.lock"))
        .map_err(|_| Error::Storage)?;
    file.lock().map_err(|_| Error::Storage)?;
    Ok(file)
}

fn append(dir: &Path, detail: Value) -> Result<(), Error> {
    let path = dir.join("workflow.review.jsonl");
    if let Ok(m) = fs::symlink_metadata(&path) {
        require(m.is_file())?;
    }
    let line = json!({"at_ms":super::evidence::now_ms(),"actor":"human:desktop","evidence":detail});
    let mut f = File::options()
        .append(true)
        .create(true)
        .open(path)
        .map_err(|_| Error::Storage)?;
    writeln!(f, "{line}")
        .and_then(|()| f.sync_all())
        .map_err(|_| Error::Storage)
}

/// 只用于控制入口显示。损坏或不可读也按闭锁处理。
pub fn pending(dir: &Path) -> bool {
    !matches!(fs::symlink_metadata(dir.join("workflow.pending")),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
}

#[derive(PartialEq, Eq)]
struct Evidence {
    emergency: Option<String>,
    held: Option<String>,
    dir: PathBuf,
    port: u16,
    binding: ConfigTransactionBinding,
    marker: Option<Pending>,
    task: String,
    report_hash: String,
    proof_hash: String,
    readback_hash: Option<String>,
    summary: String,
}

/// 工作台展示的两阶段核对票。用于签收已发生的结果，不授权任何新事务。
pub struct Review {
    data: Evidence,
    at: Instant,
}

/// 仅可在再次查询且证据完全一致后取得。确认时再比对持久标记。
pub struct Verified(Review);

fn canonical_operation(report: &Value, id: u64) -> bool {
    let expected = id.to_string();
    report["operation"].as_str() == Some(expected.as_str())
}
fn load(dir: &Path, id: &str) -> Result<Value, Error> {
    require(
        id.len() == 32
            && id
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
    )?;
    let path = dir.join(format!("workflow-{id}"));
    let archive = ExperimentArchive::open(&path).map_err(|_| Error::Archive)?;
    let b = &archive
        .file("report/workflow.json")
        .ok_or(Error::Archive)?
        .bytes;
    require(b.len() <= 1024 * 1024)?;
    let v: Value = serde_json::from_slice(b).map_err(|_| Error::Archive)?;
    require(
        v["schema_version"] == 1
            && v["task"] == id
            && canonical_operation(
                &v,
                u64::from_str_radix(&id[16..], 16).map_err(|_| Error::Archive)?,
            ),
    )?;
    Ok(v)
}

async fn history(store: &Store, r: &Value, task: &str) -> Result<(), Error> {
    let page = store
        .history()
        .page(openape_proto::TaskQuery {
            task: task.into(),
            before: 0,
        })
        .await
        .map_err(|_| Error::Storage)?;
    let steps = r["steps"].as_array().ok_or(Error::Archive)?;
    require(!page.history_loss && !steps.is_empty() && page.events.len() == steps.len())?;
    for (i, (mut event, expected)) in page.events.into_iter().rev().zip(steps).enumerate() {
        require(
            event.task == task
                && event.method == "Workflow/Run"
                && event.step == i as u64 + 1
                && !event.incomplete
                && r["operation"] == event.request,
        )?;
        event.seq = 0;
        require(serde_json::to_value(event).map_err(|_| Error::Storage)? == *expected)?;
    }
    Ok(())
}

fn unsent(
    r: &Value,
    marker: Option<&Pending>,
    names: &[&str],
    mut order: Vec<&str>,
) -> Result<(), Error> {
    let min = order.len();
    order.extend(["triggered", "measured", "intent_shown", "authorized"]);
    require(
        marker.is_none()
            && names.len() > min
            && order.starts_with(&names[..names.len() - 1])
            && matches!(names.last().copied(), Some("denied" | "failed"))
            && r["outcome"]["halted"].as_str().is_some_and(|s| {
                matches!(
                    s,
                    "denied" | "failed" | "timeout" | "invalid_input" | "takeover" | "disconnected"
                )
            }),
    )?;
    Ok(())
}
#[derive(Debug, PartialEq, Eq)]
enum Disposition {
    Unsent,
    Committed,
    Rejected,
}
fn unknown_marker(r: &Value, m: &Pending) -> Result<(), Error> {
    require(
        r["write"] == "unknown"
            && r["outcome"]["halted"] == "unknown"
            && canonical_operation(r, m.operation)
            && r["task"] == m.task
            && r["template_sha256"] == m.fingerprint
            && r.get("rejection").is_none(),
    )?;
    Ok(())
}
fn phases(r: &Value, marker: Option<&Pending>) -> Result<Disposition, Error> {
    let steps = r["steps"].as_array().ok_or(Error::Archive)?;
    let names = steps
        .iter()
        .map(|v| v["phase"].as_str().unwrap_or_default())
        .collect::<Vec<_>>();
    let mut order = vec!["received"];
    if names.get(1) == Some(&"mcp_requested") {
        order.push("mcp_requested");
    }
    if r["write"] == "not_sent" {
        unsent(r, marker, &names, order)?;
        return Ok(Disposition::Unsent);
    }
    order.extend([
        "triggered",
        "measured",
        "intent_shown",
        "authorized",
        "execute",
    ]);
    if r["write"] == "rejected" {
        order.extend(["rejected", "failed"]);
        require(marker.is_none() && names == order)?;
        rejected::diagnostic(r)?;
        return Ok(Disposition::Rejected);
    }
    if let Some(m) = marker {
        unknown_marker(r, m)?;
        order.push("unknown");
    } else {
        require(r["write"] == "committed")?;
        order.push("readback");
        if names.get(order.len()) == Some(&"measure_after") {
            order.push("measure_after");
        }
        require(
            names.starts_with(&order)
                && names.len() == order.len() + 1
                && matches!(names.last().copied(), Some("denied" | "failed" | "done")),
        )?;
        return Ok(Disposition::Committed);
    }
    require(names == order)?;
    Ok(Disposition::Committed)
}

fn disk(dir: &Path, r: &Value, id: &str) -> Result<proof::Proof, Error> {
    let read = |name: &str| {
        read_limited(&dir.join(name), 64 << 20, "核查账本").map_err(|_| Error::Storage)
    };
    proof::verify(&read("write-tx.jsonl")?, &read("write-audit.jsonl")?, r, id)
}

async fn read_device(
    port: u16,
    t: &Template,
    report: &Value,
    p: &proof::Proof,
    binding: &ConfigTransactionBinding,
) -> Result<(), Error> {
    let mut editor = Editor::new(port);
    editor
        .acquire_workflow()
        .await
        .map_err(|_| Error::Baseline)?;
    let result = async {
        proof::live(port, report, p).await?;
        editor
            .run(Action::Read(t.symbol.clone()))
            .await
            .map_err(|_| Error::Baseline)?;
        let value = editor.draft(&t.symbol).ok_or(Error::Baseline)?;
        let raw = editor
            .review_original(&t.symbol, binding)
            .ok_or(Error::Baseline)?;
        require(
            editor.workflow_owner().is_some()
                && value.0.is_empty()
                && value.1 == [t.target]
                && openape_cal_core::hex::encode(raw) == p.after,
        )
    }
    .await;
    editor
        .release_workflow()
        .await
        .map_err(|_| Error::Quarantined)?;
    result
}

fn review_task(
    dir: &Path,
    watch: Option<&RunWatch>,
    marker: Option<&Pending>,
) -> Result<String, Error> {
    let id = match watch {
        Some(w) => {
            require(
                w.terminal()
                    && w.progress().released == Some(true)
                    && w.progress().archived == Some(true),
            )?;
            w.run_id()
        }
        None => marker
            .map(|m| m.task.clone())
            .or(latch::held_task(dir)?)
            .ok_or(Error::Quarantined)?,
    };
    require(latch::held_task(dir)?.is_none_or(|held| held == id))?;
    Ok(id)
}
fn verify_generation(r: &Value, binding: &ConfigTransactionBinding) -> Result<(), Error> {
    require(
        r["generation"]["instance"].is_u64()
            && r["generation"]["epoch"].is_u64()
            && binding.expected_epoch.is_some()
            && r["generation"]["revision"] == binding.expected_revision,
    )?;
    if r["generation"]["instance"]
        == u64::from_str_radix(&digest(&binding.instance_id)[..16], 16)
            .map_err(|_| Error::Baseline)?
    {
        require(r["generation"]["epoch"].as_u64() == binding.expected_epoch)?;
    }
    Ok(())
}
fn review_template(r: &Value, watch: Option<&RunWatch>) -> Result<Template, Error> {
    let mut t: Template =
        serde_json::from_value(r["template"].clone()).map_err(|_| Error::Archive)?;
    t.restore_parameters(
        serde_json::from_value(r["exact"]["parameters"].clone()).map_err(|_| Error::Archive)?,
    )?;
    require(
        t.channel == "primary"
            && r["template_sha256"] == t.fingerprint()?
            && r["script"] == r["template"]["script"],
    )?;
    if let Some(w) = watch {
        require(
            r["write"] == json!(w.progress().write) && r["outcome"] == json!(w.progress().phase),
        )?;
    }
    Ok(t)
}
async fn inspect_result(
    sent: Disposition,
    dir: &Path,
    id: &str,
    port: u16,
    r: &Value,
    t: &Template,
    binding: &ConfigTransactionBinding,
) -> Result<(String, String, Option<String>), Error> {
    Ok(match sent {
        Disposition::Committed => {
            let p = disk(dir, r, id)?;
            read_device(port, t, r, &p, binding).await?;
            let summary = format!(
                "运行 {id} · {} · {} → {} · 批次 {} · 已提交，独立读回相符",
                t.symbol, t.expected, t.target, p.tx
            );
            (p.digest, summary, None)
        }
        Disposition::Rejected => rejected::inspect(dir, port, r, t, id, binding).await?,
        Disposition::Unsent => (
            String::new(),
            format!("运行 {id} · 未到下发步骤，历史与停止归档一致"),
            None,
        ),
    })
}
impl Review {
    /// 重启后仅接受本机持久占位。无占位时只能核对仍在内存中的已关闭会话。
    pub async fn inspect(dir: PathBuf, port: u16, watch: Option<&RunWatch>) -> Result<Self, Error> {
        let store = Store::open(&dir)?;
        let marker = store.pending()?;
        let emergency = latch::stamp(&dir)?;
        let id = review_task(&dir, watch, marker.as_ref())?;
        let binding = ConfigTransactionBinding::capture(port)
            .await
            .map_err(|_| Error::Baseline)?;
        let r = load(&dir, &id)?;
        verify_generation(&r, &binding)?;
        history(&store, &r, &id).await?;
        let sent = phases(&r, marker.as_ref())?;
        let t = review_template(&r, watch)?;
        let (proof_hash, summary, readback_hash) =
            inspect_result(sent, &dir, &id, port, &r, &t, &binding).await?;
        require(
            binding
                == ConfigTransactionBinding::capture(port)
                    .await
                    .map_err(|_| Error::Baseline)?
                && store.pending()? == marker,
        )?;
        Ok(Self {
            data: Evidence {
                held: latch::held_task(&dir)?,
                dir,
                port,
                binding,
                emergency,
                marker,
                task: id,
                report_hash: digest(&r.to_string()),
                proof_hash,
                readback_hash,
                summary,
            },
            at: Instant::now(),
        })
    }

    /// 不展示凭据、原始地址或文件路径。
    pub fn summary(&self) -> &str {
        &self.data.summary
    }

    /// 人工确认后重新申请本机双权只读核验。过期、换端或换版都不能沿用。
    pub async fn recheck(self, port: u16, watch: Option<&RunWatch>) -> Result<Verified, Error> {
        require(self.data.port == port && self.at.elapsed() < Duration::from_secs(60))?;
        let fresh = Self::inspect(self.data.dir.clone(), port, watch).await?;
        require(self.data == fresh.data && self.at.elapsed() < Duration::from_secs(60))?;
        Ok(Verified(fresh))
    }
}

fn validate_receipt(d: &Evidence) -> Result<(), Error> {
    require(latch::held_task(&d.dir)? == d.held)?;
    let r = load(&d.dir, &d.task)?;
    require(digest(&r.to_string()) == d.report_hash)?;
    if r["write"] == "rejected" {
        require(rejected::verify(&d.dir, &r, &d.task)? == d.proof_hash)?;
    } else if !d.proof_hash.is_empty() {
        require(disk(&d.dir, &r, &d.task)?.digest == d.proof_hash)?;
    }
    Ok(())
}
impl Verified {
    /// 在工作台重新核对代次之后消费一次。先写独立核查记录，原审计、原未知终态均不改。
    pub fn acknowledge(self) -> Result<(), Error> {
        let d = self.0.data;
        let _lock = lock(&d.dir)?;
        require(self.0.at.elapsed() < Duration::from_secs(3))?;
        let store = Store::open(&d.dir)?;
        require(store.pending()? == d.marker && latch::stamp(&d.dir)? == d.emergency)?;
        validate_receipt(&d)?;
        require(self.0.at.elapsed() < Duration::from_secs(3))?;
        append(
            &d.dir,
            json!({"action":"review","task":d.task,"proof":d.proof_hash,"report":d.report_hash}),
        )?;
        latch::reviewed(&d.dir, &d.task)?;
        if let Some(marker) = &d.marker {
            store.clear(marker)?;
        }
        Ok(())
    }
}
