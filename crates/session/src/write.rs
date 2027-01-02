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
    expires_at: Option<Instant>,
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
            expires_at: None,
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

    /// 绑定服务端已校验的归属与期限。调用方须持续持有租约簿锁直到核验或恢复结束。
    pub fn with_lease(&self, lease: &crate::LeaseView) -> Self {
        Self {
            actor: lease.audit_label(),
            expires_at: Some(lease.expires_at()),
            ..self.clone()
        }
    }

    fn check_dispatch(&self, now: Instant) -> Result<(), Fault> {
        if self.expires_at.is_some_and(|deadline| now >= deadline) {
            return Err(fault(seq::LEASE_EXPIRED, "写权租约已过期，未下发本项"));
        }
        Ok(())
    }

    /// 换一个发起人。审计要记"谁"，而谁由每个请求带进来，不能在建上下文时
    /// 就固定下来。
    pub fn with_actor(&self, actor: impl Into<String>) -> Self {
        // 仅本地未绑定上下文允许外部署名，服务端授权后始终使用租约持有者。
        if self.expires_at.is_some() {
            return self.clone();
        }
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

fn invalid_span(target: &Variable) -> BatchFailure {
    BatchFailure::new(format!("{} 非法、只读或地址重叠", target.address()))
}

// 原始字节与目标绑定，只有通过长度、地址、角色和量程预检的项才能进入快照阶段。
struct PreparedWrite<'a> {
    target: &'a Variable,
    value: &'a [u8],
    len: ByteLen,
    range: RangeVerdict,
}

struct SnapshottedWrite<'a> {
    item: PreparedWrite<'a>,
    before: Vec<u8>,
    snapshot_path: PathBuf,
}

/// 切页前复用单点写预检。实际写入时仍需重新检查期限。
pub(super) fn validate_page_write(
    target: &Variable,
    value: &[u8],
    context: &WriteContext,
) -> Result<(), Fault> {
    PreparedWrite::new(target, value)?;
    context.check_dispatch(Instant::now())
}

impl<'a> PreparedWrite<'a> {
    fn new(target: &'a Variable, value: &'a [u8]) -> Result<Self, Fault> {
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
        if target.role() == Some(openape_cal_core::Role::Measurement)
            || address
                .get()
                .checked_add(u32::from(expected.get()) - 1)
                .is_none()
        {
            return Err(write_fault("只读目标或地址越界"));
        }
        let range = check_range(target, value)?;
        Ok(Self {
            target,
            value,
            len: expected,
            range,
        })
    }

    fn snapshot(
        self,
        context: &WriteContext,
        before: Vec<u8>,
    ) -> Result<SnapshottedWrite<'a>, Fault> {
        let target = self.target;
        let address = target.address();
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

        Ok(SnapshottedWrite {
            item: self,
            before,
            snapshot_path,
        })
    }
}

fn validate_batch_shape(
    writes: &[(Variable, Vec<u8>)],
    expected: Option<&[Vec<u8>]>,
) -> Result<(), BatchFailure> {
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
    Ok(())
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
        validate_batch_shape(writes, expected)?;
        let mut spans = Vec::new();
        let mut prepared = Vec::with_capacity(writes.len());
        for (target, value) in writes {
            let start = u64::from(target.address().get());
            let end = start + value.len() as u64;
            if spans.iter().any(|&(a, b)| start < b && a < end) {
                return Err(invalid_span(target));
            }
            let item = PreparedWrite::new(target, value).map_err(|fault| {
                if fault.code() == FaultCode::from_const(Domain::Session, seq::WRITE_LEN) {
                    return invalid_span(target);
                }
                let failure = BatchFailure::new(&fault);
                *first_fault = Some(fault);
                failure
            })?;
            prepared.push(item);
            spans.push((start, end));
        }
        let mut completed = Vec::new();
        let mut last_verified = None;
        let mut originals = Vec::new();
        for (index, item) in prepared.into_iter().enumerate() {
            let target = item.target;
            let address = target.address();
            let result: Result<(Written, Instant), Fault> = async {
                context.check_dispatch(Instant::now())?;
                let len = item.len;
                let before = self.read(address, len).await?;
                if expected.is_some_and(|items| items[index] != before) {
                    return Err(write_fault("标定原值已变化"));
                }
                let staged = item.snapshot(context, before)?;
                context.check_dispatch(Instant::now())?;
                let original = staged.before.clone();
                self.write_checked(staged, context, || originals.push((target, len, original)))
                    .await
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
        self.write_one_observed(target, value, context, || {}).await
    }

    /// 在快照、定位与期限复核都通过、即将提交首个修改帧时通知事务所有者。
    /// 回调只标记边界，读回和审计仍在本方法返回之前完成。
    pub async fn write_one_observed(
        &mut self,
        target: &Variable,
        value: &[u8],
        context: &WriteContext,
        dispatched: impl FnOnce(),
    ) -> Result<Written, Fault> {
        let item = PreparedWrite::new(target, value)?;
        context.check_dispatch(Instant::now())?;
        let before = self.read(target.address(), item.len).await?;
        let staged = item.snapshot(context, before)?;
        context.check_dispatch(Instant::now())?;
        self.write_checked(staged, context, dispatched)
            .await
            .map(|(written, _)| written)
    }

    /// 主动写入和人工快照恢复共用最后的准入边界。批次内部补偿属于已开始的事务。
    async fn download_verified(
        &mut self,
        address: Address,
        value: &[u8],
        expected: ByteLen,
        context: &WriteContext,
        dispatched: impl FnOnce(),
    ) -> Result<Vec<u8>, Fault> {
        let pending = self.prepare_write(address, value).await?;
        // SET_MTA 可能跨越截止点。运行时时钟即使暂停，也不能延长租约。
        let now = Instant::now().max(tokio::time::Instant::now().into_std());
        context.check_dispatch(now)?;
        dispatched();
        pending.dispatch().await?;
        let after = self.read(address, expected).await?;
        if after != value {
            return Err(Fault::new(
                FaultCode::from_const(Domain::Xcp, openape_xcp::connection::seq::VERIFY),
                Severity::Error,
                "最终读回值不符",
            ));
        }

        Ok(after)
    }

    async fn write_checked(
        &mut self,
        staged: SnapshottedWrite<'_>,
        context: &WriteContext,
        dispatched: impl FnOnce(),
    ) -> Result<(Written, Instant), Fault> {
        let SnapshottedWrite {
            item,
            before,
            snapshot_path,
        } = staged;
        let PreparedWrite {
            target,
            value,
            len: expected,
            range,
        } = item;
        let address = target.address();
        let after = self
            .download_verified(address, value, expected, context, dispatched)
            .await?;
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
        // 整份快照先校验。后续条目越界时，前面的条目也不能已经写入。
        let mut checked = Vec::with_capacity(snapshot.entries().len());
        for entry in snapshot.entries() {
            let len =
                openape_xcp::connection::checked_write_len(entry.address(), entry.raw().len())
                    .map_err(|err| {
                        restore_fault(format!("{}：{}", entry.symbol(), err.message()))
                    })?;
            checked.push((entry, len));
        }
        let mut written = Vec::with_capacity(checked.len());
        for (entry, len) in checked {
            context.check_dispatch(Instant::now())?;
            let before = self.read(entry.address(), len).await?;
            let after = self
                .download_verified(entry.address(), entry.raw(), len, context, || {})
                .await?;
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
mod tests;
