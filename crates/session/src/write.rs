//! 写入编排：写前读回、快照、写、写后校验、审计。
//!
//! [D-13] 的四条纪律在这里落地：
//!
//! 1. **单点写**。D-28 增补受租约和独占事务约束的有限批次，逐项复用单点纪律。
//! 2. **写前读回**。写之前先把现值读一遍，落进快照，回滚才有依据。
//! 3. **写后校验**。读回与写入值不符即失败，并指出第一个差异字节。
//! 4. **留痕**。每次写入落一份快照文件与一条审计记录。
//!
//! 快照恢复与批次失败的逆序补偿独立。设备通信中断时不得承诺原子性。
//!
//! [D-13]: ../../../docs/decisions.md#d-13-信息源两档输入与写入安全

use std::path::{Path, PathBuf};
use std::time::Instant;

use openape_cal_core::{Address, ByteLen, Dataset, Entry, SourceMode, Symbol, Timestamp, Variable};
use openape_diag::{Domain, Fault, FaultCode, Severity};

use crate::audit::{AuditLog, AuditRecord};
use crate::engine::Session;
use crate::seq;

/// 写入上下文：审计日志、快照目录、发起人与输入档。
///
/// 会话本身只管协议，这些是"谁在什么模式下写"的信息，由外壳决定并传下来。
#[derive(Debug, Clone)]
pub struct WriteContext {
    audit: AuditLog,
    snapshot_dir: PathBuf,
    actor: String,
    mode: SourceMode,
}

impl WriteContext {
    /// 在 `root` 下准备日志与快照目录。
    pub fn open(root: &Path, actor: impl Into<String>, mode: SourceMode) -> Result<Self, Fault> {
        let audit = AuditLog::open(root)?;
        let snapshot_dir = root.join("snapshots");
        std::fs::create_dir_all(&snapshot_dir).map_err(|err| {
            snapshot_fault(format!(
                "快照目录 {} 建不出来：{err}",
                snapshot_dir.display()
            ))
        })?;
        Ok(Self {
            audit,
            snapshot_dir,
            actor: actor.into(),
            mode,
        })
    }

    /// 将批次审计与快照绑定到同一标识，不能含路径分隔符。
    pub fn tag_transaction(&mut self, id: &str) -> Result<(), Fault> {
        if id.is_empty()
            || id.len() > 96
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(snapshot_fault("写事务编号无效"));
        }
        self.audit.tag(id);
        Ok(())
    }

    /// 审计日志。
    pub fn audit(&self) -> &AuditLog {
        &self.audit
    }

    /// 快照目录。
    pub fn snapshot_dir(&self) -> &Path {
        &self.snapshot_dir
    }

    /// 发起人。
    pub fn actor(&self) -> &str {
        &self.actor
    }

    /// 输入档。
    pub fn mode(&self) -> SourceMode {
        self.mode
    }

    /// 换一个发起人。审计要记"谁"，而谁由每个请求带进来，不能在建上下文时
    /// 就固定下来。
    pub fn with_actor(&self, actor: impl Into<String>) -> Self {
        Self {
            actor: actor.into(),
            ..self.clone()
        }
    }
}

/// 一次写入的结果。
#[derive(Debug, Clone)]
pub struct Written {
    /// 写的哪个标定量。
    pub symbol: Symbol,
    /// 落在哪个地址。
    pub address: Address,
    /// 写前读到的字节。
    pub before: Vec<u8>,
    /// 写后读回的字节。
    pub after: Vec<u8>,
    /// 写前快照文件。
    pub snapshot: PathBuf,
    /// 审计记录。
    pub audit: AuditRecord,
    /// 量程结论。
    pub range: RangeVerdict,
}

/// 写入前的量程结论。
///
/// 仅 ELF 档拿不到 min/max，此时不校验，但要把"没校验"如实说出来——静默
/// 放行会让用户以为值被检查过。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RangeVerdict {
    /// 落在量程内。
    Within {
        /// 标量物理值，数组为逐项校验后的首元素。
        physical: f64,
        /// 下限。
        min: f64,
        /// 上限。
        max: f64,
    },
    /// 没有量程信息，未校验。界面上标 `[raw]`。
    Unchecked,
}

impl RangeVerdict {
    /// 是否做过校验。
    pub const fn checked(self) -> bool {
        matches!(self, Self::Within { .. })
    }
}

/// 事务未提交。未恢复列表包含任何无法确认恢复并记录审计的项目。
#[derive(Debug)]
pub struct BatchFailure {
    /// 首个失败的操作及原因。
    pub failure: String,
    /// 回滚失败项的名称、地址与错误。
    pub unrestored: Vec<String>,
}
impl BatchFailure {
    fn new(err: impl ToString) -> Self {
        Self {
            failure: err.to_string(),
            unrestored: Vec::new(),
        }
    }
}

impl Session {
    /// 在调用方持有的独占事务中执行。预检不碰 ECU，失败恢复包含可能只写入前缀的当前项。
    pub async fn write_batch(
        &mut self,
        writes: &[(Variable, Vec<u8>)],
        context: &WriteContext,
    ) -> Result<Vec<Written>, BatchFailure> {
        self.write_batch_with_recovery(writes, context, &mut Vec::new())
            .await
    }

    /// 与 write_batch 共用事务路径，逐项报告已核对的恢复结果。
    /// 依次记录原请求下标与是否回写。false 表示复查时原值未变。
    pub async fn write_batch_with_recovery(
        &mut self,
        writes: &[(Variable, Vec<u8>)],
        context: &WriteContext,
        recovered: &mut Vec<(usize, bool)>,
    ) -> Result<Vec<Written>, BatchFailure> {
        self.write_batch_timed(writes, context, recovered)
            .await
            .map(|(items, _)| items)
    }

    /// 返回成功批次最后一项回读核对完成的单调时刻，排除审计与 RPC 延迟。
    pub async fn write_batch_timed(
        &mut self,
        writes: &[(Variable, Vec<u8>)],
        context: &WriteContext,
        recovered: &mut Vec<(usize, bool)>,
    ) -> Result<(Vec<Written>, Instant), BatchFailure> {
        self.write_batch_with_originals(writes, context, recovered, None, &mut None)
            .await
    }

    /// 带审批基线的批写。写前读不符时只恢复此前已尝试的项，不覆盖外部改值。
    pub async fn write_batch_with_originals(
        &mut self,
        writes: &[(Variable, Vec<u8>)],
        context: &WriteContext,
        recovered: &mut Vec<(usize, bool)>,
        expected: Option<&[Vec<u8>]>,
        first_fault: &mut Option<Fault>,
    ) -> Result<(Vec<Written>, Instant), BatchFailure> {
        *first_fault = None;
        recovered.clear();
        if expected.is_some_and(|items| {
            items.len() != writes.len()
                || items
                    .iter()
                    .zip(writes)
                    .any(|(old, (_, new))| old.len() != new.len())
        }) {
            return Err(BatchFailure::new("审批原值与批次不匹配"));
        }
        if writes.is_empty() || writes.len() > 256 {
            return Err(BatchFailure::new("批次须包含 1 至 256 项"));
        }
        let mut spans = Vec::new();
        for (target, value) in writes {
            let start = u64::from(target.address().get());
            let end = start + value.len() as u64;
            if target.role() == Some(openape_cal_core::Role::Measurement)
                || target
                    .byte_len()
                    .is_none_or(|len| usize::from(len.get()) != value.len())
                || end > u64::from(u32::MAX) + 1
                || spans.iter().any(|&(a, b)| start < b && a < end)
            {
                return Err(BatchFailure::new(format!(
                    "{} 非法、只读或地址重叠",
                    target.address()
                )));
            }
            check_range(target, value).map_err(|fault| {
                let failure = BatchFailure::new(&fault);
                *first_fault = Some(fault);
                failure
            })?;
            spans.push((start, end));
        }
        let mut completed = Vec::new();
        let mut last_verified = None;
        let mut originals = Vec::new();
        for (index, (target, value)) in writes.iter().enumerate() {
            let address = target.address();
            let result: Result<(Written, Instant), Fault> = async {
                let len = target.byte_len().ok_or_else(|| write_fault("长度无效"))?;
                let before = self.read(address, len).await?;
                if expected.is_some_and(|items| items[index] != before) {
                    return Err(write_fault("标定原值已变化"));
                }
                originals.push((target, len, before.clone()));
                let written = self
                    .write_checked(target, value, context, Some(before))
                    .await?;
                Ok(written)
            }
            .await;
            match result {
                Ok((written, at)) => {
                    completed.push(written);
                    last_verified = Some(at);
                }
                Err(err) => {
                    let mut failure = BatchFailure::new(format!("{address}: {err}"));
                    *first_fault = Some(err);
                    for (index, (item, len, bytes)) in originals.into_iter().enumerate().rev() {
                        let addr = item.address();
                        let restored = async {
                            let current = self.read(addr, len).await?;
                            if current == bytes {
                                return Ok(false);
                            }
                            self.write_raw(addr, &bytes).await?;
                            let actual = self.read(addr, len).await?;
                            if actual != bytes {
                                return Err(restore_fault("回滚后读回不符"));
                            }
                            context.audit().append(&AuditRecord {
                                at: Timestamp::now(),
                                actor: format!("{} (回滚)", context.actor()),
                                symbol: item.symbol().clone(),
                                address: addr,
                                before: current,
                                after: actual,
                                mode: context.mode(),
                            })?;
                            Ok(true)
                        }
                        .await;
                        match restored {
                            Ok(changed) => recovered.push((index, changed)),
                            Err(e) => failure
                                .unrestored
                                .push(format!("{} @ {addr}: {e}", item.symbol())),
                        }
                    }
                    return Err(failure);
                }
            }
        }
        last_verified
            .map(|at| (completed, at))
            .ok_or_else(|| BatchFailure::new("批次缺少回读结果"))
    }

    /// 单点写：长度校验 → 写前读回 → 快照 → 写 → 读回 → 审计。
    ///
    /// 快照在写之前落盘：写到一半掉电或断线时，它是回滚的唯一依据，宁可多
    /// 留一份也不留隐患。
    pub async fn write_one(
        &mut self,
        target: &Variable,
        value: &[u8],
        context: &WriteContext,
    ) -> Result<Written, Fault> {
        self.write_checked(target, value, context, None)
            .await
            .map(|(written, _)| written)
    }

    async fn write_checked(
        &mut self,
        target: &Variable,
        value: &[u8],
        context: &WriteContext,
        original: Option<Vec<u8>>,
    ) -> Result<(Written, Instant), Fault> {
        let expected = target.byte_len().ok_or_else(|| {
            write_fault(format!("{} 的维度不合法，算不出字节长度", target.symbol()))
        })?;
        if value.len() != expected.get() as usize {
            return Err(write_fault(format!(
                "{} 是 {} 字节，给了 {} 字节",
                target.symbol(),
                expected.get(),
                value.len()
            )));
        }

        let address = target.address();
        let range = check_range(target, value)?;
        let before = match original {
            Some(bytes) => bytes,
            None => self.read(address, expected).await?,
        };
        #[expect(
            clippy::expect_used,
            reason = "上面刚校验过长度非零，Entry::new 只对空字节串报警"
        )]
        let entry = Entry::new(target.symbol().clone(), address, before.clone())
            .expect("字节长度已在上面校验过非零");
        let snapshot = Dataset::new(context.mode(), Timestamp::now(), vec![entry])
            .map_err(|err| snapshot_fault(err.to_string()))?;
        let snapshot_path = persist_tagged(
            context.snapshot_dir(),
            &snapshot,
            context.audit().transaction(),
        )?;

        self.write_raw(address, value).await?;
        let after = self.read(address, expected).await?;
        if after != value {
            return Err(write_fault("最终读回值不符"));
        }

        let verified_at = Instant::now();
        let audit = AuditRecord {
            at: Timestamp::now(),
            actor: context.actor().to_owned(),
            symbol: target.symbol().clone(),
            address,
            before: before.clone(),
            after: after.clone(),
            mode: context.mode(),
        };
        context.audit().append(&audit)?;

        Ok((
            Written {
                symbol: target.symbol().clone(),
                address,
                before,
                after,
                snapshot: snapshot_path,
                audit,
                range,
            },
            verified_at,
        ))
    }

    /// 回滚一份快照：把快照里的每条按单点写的路数写回去（含审计）。
    ///
    /// 只接受快照文件读出来的 dataset；这是安全路径，不是批量写入口。
    pub async fn restore_snapshot(
        &mut self,
        snapshot: &Dataset,
        context: &WriteContext,
    ) -> Result<Vec<Written>, Fault> {
        if snapshot.mode() != context.mode() {
            return Err(restore_fault(format!(
                "快照是{}档，当前是{}档，两档数值不可混写",
                snapshot.mode().label(),
                context.mode().label()
            )));
        }
        let mut written = Vec::with_capacity(snapshot.entries().len());
        for entry in snapshot.entries() {
            let len = u16::try_from(entry.raw().len())
                .ok()
                .and_then(ByteLen::new)
                .ok_or_else(|| restore_fault(format!("{} 的字节长度不合法", entry.symbol())))?;
            let before = self.read(entry.address(), len).await?;
            self.write_raw(entry.address(), entry.raw()).await?;
            let after = self.read(entry.address(), len).await?;
            let audit = AuditRecord {
                at: Timestamp::now(),
                actor: format!("{} (回滚)", context.actor()),
                symbol: entry.symbol().clone(),
                address: entry.address(),
                before,
                after,
                mode: context.mode(),
            };
            context.audit().append(&audit)?;
            written.push(Written {
                symbol: audit.symbol.clone(),
                address: audit.address,
                before: audit.before.clone(),
                after: audit.after.clone(),
                snapshot: context.snapshot_dir().to_path_buf(),
                audit,
                range: RangeVerdict::Unchecked,
            });
        }
        Ok(written)
    }
}

/// 写入前的量程校验。
///
/// 有 A2L 量程就按物理值判（越界即拒，报出 min/max 与实际值）；没有量程就
/// 如实返回"未校验"，由界面标 `[raw]`——仅 ELF 档本来就没有这一层语义。
fn check_range(target: &Variable, value: &[u8]) -> Result<RangeVerdict, Fault> {
    let semantics = target.semantics();
    if semantics.is_ascii() {
        if target.elem() != openape_cal_core::ElemType::U8
            || target.dims().len() != 1
            || target.elem_count() != value.len() as u64
        {
            return Err(range_fault("ASCII 标定量必须是完整的定长 U8 数组"));
        }
        let mut padding = false;
        for (index, &byte) in value.iter().enumerate() {
            if byte == 0 {
                padding = true;
            } else if padding || !(0x20..=0x7e).contains(&byte) {
                return Err(range_fault(format!(
                    "{} 第 {} 字节不是可打印 ASCII 或尾部零填充",
                    target.symbol(),
                    index + 1
                )));
            }
        }
    }
    let Some(range) = semantics.range() else {
        return Ok(RangeVerdict::Unchecked);
    };
    if target
        .byte_len()
        .is_none_or(|len| usize::from(len.get()) != value.len())
    {
        return Err(range_fault("标定量字节长度与形状不匹配"));
    }
    let mut first = None;
    for (index, bytes) in value
        .chunks_exact(usize::from(target.elem().width().get()))
        .enumerate()
    {
        let physical = openape_cal_core::value::to_physical(
            bytes,
            target.elem(),
            target.byte_order(),
            semantics,
        )
        .filter(|v| v.is_finite())
        .ok_or_else(|| range_fault(format!("{} 第 {} 个元素无效", target.symbol(), index + 1)))?;
        if !range.contains(physical) {
            return Err(range_fault(format!(
                "{} 第 {} 个值 {physical} 越界：量程 {min}..={max}",
                target.symbol(),
                index + 1,
                min = range.min(),
                max = range.max()
            ))
            .with_context("symbol", target.symbol().to_string())
            .with_context("field", format!("values[{index}]"))
            .with_context("expected", format!("{}..={}", range.min(), range.max()))
            .with_context("actual", physical.to_string())
            .with_context("physical", physical.to_string()));
        }
        first.get_or_insert(physical);
    }
    let physical = first.ok_or_else(|| range_fault("标定量为空"))?;
    Ok(RangeVerdict::Within {
        physical,
        min: range.min(),
        max: range.max(),
    })
}

/// 快照落盘。文件名带时刻与符号，同一次会话里不会互相覆盖。
pub fn persist_snapshot(dir: &Path, snapshot: &Dataset) -> Result<PathBuf, Fault> {
    persist_tagged(dir, snapshot, None)
}

fn persist_tagged(
    dir: &Path,
    snapshot: &Dataset,
    transaction: Option<&str>,
) -> Result<PathBuf, Fault> {
    let stamp = snapshot.taken_at().unix_ms();
    let prefix = transaction.map(|id| format!("{id}_")).unwrap_or_default();
    let label = snapshot
        .entries()
        .first()
        .map_or_else(|| "empty".to_owned(), |entry| sanitize(entry.symbol()));
    use std::io::Write as _;
    for index in 0..=u32::MAX {
        let suffix = if index == 0 {
            String::new()
        } else {
            format!("-{index}")
        };
        let path = dir.join(format!("{stamp}-{prefix}{label}{suffix}.json"));
        match std::fs::File::create_new(&path) {
            Ok(mut file) => {
                file.write_all(snapshot.to_json().as_bytes())
                    .map_err(|e| snapshot_fault(e.to_string()))?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(snapshot_fault(format!("{} 写不进去：{e}", path.display()))),
        }
    }
    Err(snapshot_fault("快照文件名耗尽"))
}

/// 从文件读回一份快照。
pub fn read_snapshot(path: &Path) -> Result<Dataset, Fault> {
    let text = std::fs::read_to_string(path)
        .map_err(|err| snapshot_fault(format!("{} 读不出来：{err}", path.display())))?;
    Dataset::from_json(&text).map_err(|err| snapshot_fault(err.to_string()))
}

fn sanitize(symbol: &Symbol) -> String {
    symbol
        .as_str()
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect()
}

fn fault(sequence: u32, message: impl Into<String>) -> Fault {
    #[expect(
        clippy::expect_used,
        reason = "本 crate 的 fault() 调用点只传 seq:: 常量表里的序号，运行期不参与"
    )]
    let code = FaultCode::new(Domain::Session, sequence).expect("序号常量在 1..=999 内");
    Fault::new(code, Severity::Error, message)
}

fn write_fault(message: impl Into<String>) -> Fault {
    fault(seq::WRITE_LEN, message).with_hint("检查该标定量的长度与维度来源")
}

fn snapshot_fault(message: impl Into<String>) -> Fault {
    fault(seq::SNAPSHOT, message).with_hint("确认快照目录可写")
}

fn restore_fault(message: impl Into<String>) -> Fault {
    fault(seq::RESTORE, message).with_hint("回滚只接受同档快照文件")
}

fn range_fault(message: impl Into<String>) -> Fault {
    fault(seq::RANGE, message).with_hint("按 A2L 的 min/max 调整写入值，或确认标定量的量程来源")
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::*;
    use crate::engine::SessionConfig;
    use async_trait::async_trait;
    use openape_bus::{Bus, BusCapabilities, BusError, CanFrame, CanId};
    use openape_cal_core::{ElemType, Range, Semantics, Symbol, VariableTree};
    use openape_xcp_proto::Response;

    fn symbol(name: &str) -> Symbol {
        Symbol::new(name).expect("测试符号合法")
    }

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "openape-write-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建临时目录");
        dir
    }

    struct ScriptedBus {
        inbound: Mutex<VecDeque<CanFrame>>,
        sent: Mutex<Vec<CanFrame>>,
    }

    impl ScriptedBus {
        fn new(responses: impl IntoIterator<Item = Response>) -> Self {
            let inbound = responses
                .into_iter()
                .map(|response| {
                    CanFrame::new(CanId::standard_const(0x601), response.encode())
                        .expect("测试响应不超过帧上限")
                })
                .collect();
            Self {
                inbound: Mutex::new(inbound),
                sent: Mutex::new(Vec::new()),
            }
        }

        fn sent_commands(&self) -> Vec<u8> {
            self.sent
                .lock()
                .expect("锁未中毒")
                .iter()
                .map(|frame| frame.data[0])
                .collect()
        }
    }

    #[async_trait]
    impl Bus for ScriptedBus {
        fn backend(&self) -> &'static str {
            "scripted"
        }

        fn channel(&self) -> &str {
            "scripted0"
        }

        fn capabilities(&self) -> BusCapabilities {
            BusCapabilities::CLASSIC_SOFT_TIMESTAMP
        }

        async fn send(&self, frame: CanFrame) -> Result<(), BusError> {
            self.sent.lock().expect("锁未中毒").push(frame);
            Ok(())
        }

        async fn recv(&self, timeout: Duration) -> Result<CanFrame, BusError> {
            self.inbound
                .lock()
                .expect("锁未中毒")
                .pop_front()
                .ok_or(BusError::Timeout {
                    waited_ms: timeout.as_millis() as u64,
                })
        }
    }

    fn ok(payload: Vec<u8>) -> Response {
        Response::Ok { payload }
    }

    fn connect_ok() -> Response {
        ok(vec![0x05, 0x00, 8, 8, 0, 1, 1])
    }

    fn write_dialog(before: &[u8], after: &[u8]) -> Vec<Response> {
        vec![
            connect_ok(),
            ok(before.to_vec()),
            ok(Vec::new()),
            ok(Vec::new()),
            ok(after.to_vec()),
            ok(after.to_vec()),
        ]
    }

    #[tokio::test]
    async fn write_one_reads_persists_writes_verifies_and_audits() {
        let dir = tempdir();
        let context =
            WriteContext::open(&dir, "cli:alice", SourceMode::WithA2l).expect("写入上下文");
        let bus = Arc::new(ScriptedBus::new(write_dialog(
            &[0x00, 0x00, 0x00, 0x00, 0x01],
            &[0x00, 0x00, 0x00, 0x00, 0x02],
        )));
        let mut session =
            Session::open_with_bus(SessionConfig::new("fake0"), bus.clone()).expect("会话能打开");
        session.connect(0).await.expect("从站能应答");
        let target = Variable::new(symbol("kp"), Address::new(0x1000), ElemType::U8)
            .with_dims(vec![5])
            .expect("维度非零");

        let written = session
            .write_one(&target, &[0x00, 0x00, 0x00, 0x00, 0x02], &context)
            .await
            .expect("写入应完成");

        assert_eq!(written.before, vec![0x00, 0x00, 0x00, 0x00, 0x01]);
        assert_eq!(written.after, vec![0x00, 0x00, 0x00, 0x00, 0x02]);
        assert_eq!(written.range, RangeVerdict::Unchecked);
        let snapshot = read_snapshot(&written.snapshot).expect("快照可读回");
        assert_eq!(snapshot.mode(), SourceMode::WithA2l);
        assert_eq!(snapshot.entries().len(), 1);
        assert_eq!(snapshot.entries()[0].address(), Address::new(0x1000));
        assert_eq!(snapshot.entries()[0].raw(), &[0x00, 0x00, 0x00, 0x00, 0x01]);
        assert_eq!(
            context.audit().records().expect("审计可读回"),
            vec![written.audit.clone()]
        );
        assert_eq!(
            bus.sent_commands(),
            vec![0xFF, 0xF4, 0xF6, 0xF0, 0xF4, 0xF4],
            "建链后应依次写前读、SET_MTA、DOWNLOAD、内置校验和写后读"
        );
    }

    #[tokio::test]
    async fn batch_external_change_preserves_conflicting_item_and_restores_prior_write() {
        let dir = tempdir();
        let context = WriteContext::open(&dir, "cli:alice", SourceMode::WithA2l).expect("上下文");
        let mut replies = write_dialog(&[1], &[2]);
        replies.extend([
            ok(vec![9]),
            ok(vec![2]),
            ok(vec![]),
            ok(vec![]),
            ok(vec![1]),
            ok(vec![1]),
        ]);
        let bus = Arc::new(ScriptedBus::new(replies));
        let mut session =
            Session::open_with_bus(SessionConfig::new("fake0"), bus.clone()).expect("会话");
        session.connect(0).await.expect("建链");
        let writes = [
            (
                Variable::new(symbol("a"), Address::new(0x1000), ElemType::U8),
                vec![2],
            ),
            (
                Variable::new(symbol("b"), Address::new(0x1001), ElemType::U8),
                vec![4],
            ),
        ];
        let mut recovered = Vec::new();
        let err = session
            .write_batch_with_originals(
                &writes,
                &context,
                &mut recovered,
                Some(&[vec![1], vec![3]]),
                &mut None,
            )
            .await
            .expect_err("第二项已被外部修改");
        assert!(err.failure.contains("原值已变化"));
        assert!(err.unrestored.is_empty());
        assert_eq!(recovered, [(0, true)]);
        assert_eq!(
            bus.sent_commands().iter().filter(|&&op| op == 0xf0).count(),
            2
        );
        let records = context.audit().records().expect("审计");
        assert_eq!(records.len(), 2);
        assert!(records.iter().all(|record| record.symbol == symbol("a")));
        assert_eq!(records[1].after, [1]);
    }

    #[tokio::test]
    async fn batch_preflight_rejects_invalid_size_and_length_without_io() {
        let dir = tempdir();
        let context =
            WriteContext::open(&dir, "cli:alice", SourceMode::WithA2l).expect("写入上下文");
        let bus = Arc::new(ScriptedBus::new(std::iter::empty()));
        let mut session =
            Session::open_with_bus(SessionConfig::new("fake0"), bus.clone()).expect("打开");
        let target = Variable::new(symbol("kp"), Address::new(0x1000), ElemType::U16);
        for writes in [
            vec![],
            vec![(target.clone(), vec![1, 2]); 257],
            vec![(target, vec![1])],
        ] {
            let error = session
                .write_batch(&writes, &context)
                .await
                .expect_err("无效批次");
            assert!(error.unrestored.is_empty());
        }
        assert!(bus.sent_commands().is_empty());
    }

    #[tokio::test]
    async fn changed_final_readback_cannot_be_audited_as_success() {
        let dir = tempdir();
        let context =
            WriteContext::open(&dir, "cli:alice", SourceMode::WithA2l).expect("写入上下文");
        let mut replies = write_dialog(&[0; 5], &[1; 5]);
        replies[5] = ok(vec![2; 5]);
        let bus = Arc::new(ScriptedBus::new(replies));
        let mut session = Session::open_with_bus(SessionConfig::new("fake0"), bus).expect("打开");
        session.connect(0).await.expect("连接");
        let target = Variable::new(symbol("kp"), Address::new(0x1000), ElemType::U8)
            .with_dims(vec![5])
            .expect("维度");
        let error = session
            .write_one(&target, &[1; 5], &context)
            .await
            .expect_err("最后读回不符");
        assert!(error.to_string().contains("最终读回值不符"));
        assert!(context.audit().records().expect("审计").is_empty());
    }

    #[tokio::test]
    async fn write_one_rejects_a_wrong_length_before_touching_the_bus() {
        let dir = tempdir();
        let context =
            WriteContext::open(&dir, "cli:alice", SourceMode::WithA2l).expect("写入上下文");
        let bus = Arc::new(ScriptedBus::new(std::iter::empty()));
        let mut session =
            Session::open_with_bus(SessionConfig::new("fake0"), bus.clone()).expect("会话能打开");
        let target = Variable::new(symbol("kp"), Address::new(0x1000), ElemType::U16);

        let error = session
            .write_one(&target, &[0x01], &context)
            .await
            .expect_err("长度不符必须拒绝");

        assert_eq!(
            error.code(),
            FaultCode::from_const(Domain::Session, seq::WRITE_LEN)
        );
        assert!(bus.sent_commands().is_empty());
    }

    #[tokio::test]
    async fn restore_rejects_a_snapshot_from_the_other_input_mode() {
        let dir = tempdir();
        let context =
            WriteContext::open(&dir, "cli:alice", SourceMode::WithA2l).expect("写入上下文");
        let snapshot = Dataset::new(
            SourceMode::ElfOnly,
            Timestamp::from_unix_ms(1),
            vec![Entry::new(symbol("kp"), Address::new(0x1000), vec![0, 1]).expect("非空")],
        )
        .expect("快照合法");
        let bus = Arc::new(ScriptedBus::new(std::iter::empty()));
        let mut session =
            Session::open_with_bus(SessionConfig::new("fake0"), bus.clone()).expect("会话能打开");

        let error = session
            .restore_snapshot(&snapshot, &context)
            .await
            .expect_err("不同输入档不能混写");

        assert_eq!(
            error.code(),
            FaultCode::from_const(Domain::Session, seq::RESTORE)
        );
        assert!(bus.sent_commands().is_empty());
    }

    #[tokio::test]
    async fn restore_snapshot_writes_each_entry_and_marks_the_rollback_actor() {
        let dir = tempdir();
        let context =
            WriteContext::open(&dir, "cli:alice", SourceMode::WithA2l).expect("写入上下文");
        let snapshot = Dataset::new(
            SourceMode::WithA2l,
            Timestamp::from_unix_ms(1),
            vec![
                Entry::new(symbol("kp"), Address::new(0x1000), vec![0, 0, 0, 0, 1]).expect("非空"),
            ],
        )
        .expect("快照合法");
        let bus = Arc::new(ScriptedBus::new(write_dialog(
            &[0x00, 0x00, 0x00, 0x00, 0x02],
            &[0x00, 0x00, 0x00, 0x00, 0x01],
        )));
        let mut session =
            Session::open_with_bus(SessionConfig::new("fake0"), bus.clone()).expect("会话能打开");
        session.connect(0).await.expect("从站能应答");

        let written = session
            .restore_snapshot(&snapshot, &context)
            .await
            .expect("回滚应完成");

        assert_eq!(written.len(), 1);
        assert_eq!(written[0].before, vec![0x00, 0x00, 0x00, 0x00, 0x02]);
        assert_eq!(written[0].after, vec![0x00, 0x00, 0x00, 0x00, 0x01]);
        assert_eq!(written[0].audit.actor, "cli:alice (回滚)");
        assert_eq!(
            written[0].snapshot.as_path(),
            context.snapshot_dir(),
            "回滚不另造快照，返回上下文快照目录"
        );
        assert_eq!(
            bus.sent_commands(),
            vec![0xFF, 0xF4, 0xF6, 0xF0, 0xF4, 0xF4]
        );
    }

    #[test]
    fn snapshot_file_name_carries_time_and_symbol() {
        let dir = tempdir();
        let dataset = Dataset::new(
            SourceMode::WithA2l,
            Timestamp::from_unix_ms(1234),
            vec![
                Entry::new(symbol("cal_gains.kp"), Address::new(0x1000), vec![1, 2]).expect("非空"),
            ],
        )
        .expect("合法");
        let path = persist_snapshot(&dir, &dataset).expect("能落盘");
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("1234-cal_gains_kp.json"),
            "文件名要能一眼看出时刻与对象"
        );
        let second = persist_snapshot(&dir, &dataset).expect("同毫秒再写");
        assert_ne!(path, second);
        assert_eq!(read_snapshot(&second).expect("第二份"), dataset);
        assert_eq!(read_snapshot(&path).expect("能读回"), dataset);
    }

    #[test]
    fn variable_byte_len_guards_the_write_length() {
        // 长度校验依赖 IR 算出的字节长度：2 个 i16 就是 4 字节。
        let variable = Variable::new(symbol("kp"), Address::new(0x1000), ElemType::I16)
            .with_dims(vec![2])
            .expect("维度合法");
        let tree = VariableTree::new(vec![variable.clone()]).expect("无重复");
        let target = tree.get(&symbol("kp")).expect("查得到");
        assert_eq!(target.byte_len().map(|len| len.get()), Some(4));
    }

    fn ranged(name: &str, semantics: Semantics) -> Variable {
        Variable::new(symbol(name), Address::new(0x1000), ElemType::U16).with_semantics(semantics)
    }

    #[test]
    fn ascii_rejects_controls_truncation_and_embedded_nuls_even_without_range() {
        let text = Variable::new(symbol("title"), Address::new(0x1000), ElemType::U8)
            .with_dims(vec![4])
            .expect("维度")
            .with_semantics(Semantics::none().with_ascii());
        for valid in [b"ABCD", b" A\0\0", b"\0\0\0\0"] {
            assert!(check_range(&text, valid).is_ok());
        }
        for invalid in [b"A\0BC".as_slice(), b"A\nBC", b"ABC", b"ABC\xff"] {
            assert!(check_range(&text, invalid).is_err());
        }
    }

    #[test]
    fn complete_array_is_checked_including_last_element() {
        let semantics = Semantics::none().with_range(Range::new(0.0, 100.0).expect("合法量程"));
        let target = ranged("map", semantics)
            .with_dims(vec![2, 2])
            .expect("形状");
        let mut bytes = [0, 1, 0, 2, 0, 3, 0, 100];
        assert_eq!(
            check_range(&target, &bytes).expect("逐项"),
            RangeVerdict::Within {
                physical: 1.,
                min: 0.,
                max: 100.
            }
        );
        bytes[7] = 101;
        assert!(
            check_range(&target, &bytes)
                .expect_err("末值越界")
                .to_string()
                .contains("第 4 个")
        );
        assert!(check_range(&target, &bytes[..6]).is_err());
    }

    #[test]
    fn value_inside_the_range_passes_and_reports_the_physical_value() {
        let semantics = Semantics::none().with_range(Range::new(0.0, 100.0).expect("合法量程"));
        let target = ranged("kp", semantics);
        let verdict = check_range(&target, &[0x00, 0x32]).expect("50 在量程内");
        assert_eq!(
            verdict,
            RangeVerdict::Within {
                physical: 50.0,
                min: 0.0,
                max: 100.0
            }
        );
        assert!(verdict.checked());
    }

    #[test]
    fn value_outside_the_range_names_min_max_and_the_value() {
        let semantics = Semantics::none().with_range(Range::new(0.0, 100.0).expect("合法量程"));
        let target = ranged("kp", semantics);
        let err = check_range(&target, &[0x00, 0xC8]).expect_err("200 越界");
        assert_eq!(
            err.code(),
            FaultCode::from_const(Domain::Session, seq::RANGE)
        );
        assert_eq!(err.context("field"), Some("values[0]"));
        assert_eq!(err.context("expected"), Some("0..=100"));
        assert_eq!(err.context("actual"), Some("200"));
        let message = err.to_string();
        assert!(message.contains("200"), "{message}");
        assert!(message.contains("0..=100"), "{message}");
        assert!(err.hint().is_some());
    }

    #[test]
    fn range_is_judged_on_the_physical_value_not_the_raw_one() {
        // 原始值 100，factor 0.5 → 物理值 50；量程按物理值判。
        let semantics = Semantics::none()
            .with_scale(openape_cal_core::Scale::Linear {
                factor: 0.5,
                offset: 0.0,
            })
            .with_range(Range::new(0.0, 60.0).expect("合法量程"));
        let target = ranged("kp", semantics);
        assert!(check_range(&target, &[0x00, 0x64]).is_ok());
        let err = check_range(&target, &[0x00, 0xC8]).expect_err("物理值 100 越界");
        assert!(err.to_string().contains("100"), "{err}");
    }

    #[test]
    fn without_a_range_the_check_is_reported_as_unchecked() {
        let target = ranged("kp", Semantics::none());
        let verdict = check_range(&target, &[0x00, 0xC8]).expect("没量程就不拦");
        assert_eq!(verdict, RangeVerdict::Unchecked, "仅 ELF 档标 [raw]");
        assert!(!verdict.checked());
    }

    #[test]
    fn unparsable_bytes_are_a_range_fault_not_a_silent_pass() {
        let semantics = Semantics::none().with_range(Range::new(0.0, 100.0).expect("合法量程"));
        let target = ranged("kp", semantics);
        let err = check_range(&target, &[0x00]).expect_err("1 字节解不成 u16");
        assert_eq!(
            err.code(),
            FaultCode::from_const(Domain::Session, seq::RANGE)
        );
    }
}
