//! 标定写入、标定页与数据集命令。
//!
//! 遵守 D-18 的纪律：一条命令一次自足事务。批写仅经 daemon，
//! 输出双模、退出码按故障域分段。
//!
//! 写入报告一定包含三样：写前值、量程结论、写后值。少任何一样，用户都无法
//! 判断"这次写发生了什么"——写前与写后值相同也是一种信息（地址可能写错）。

use std::path::{Path, PathBuf};

use openape_cal_core::{
    Dataset, Difference, SourceMode, Symbol, Variable, VariableTree, diff, hex,
};
use openape_diag::{Diagnostic, Domain, Fault, FaultCode, Severity, Target};
use openape_session::{Session, WriteContext, read_snapshot};

use crate::commands::{connect_daemon, daemon_status_fault, session_config};
use crate::lease::{with_cli_lease, with_lease_metadata};
use crate::output::render;
use crate::usage_fault;

/// 直连时的会话参数。
#[derive(Debug, Clone)]
pub struct SessionOptions {
    /// CAN 通道。
    pub channel: String,
    /// 命令帧标识符。
    pub tx_id: u32,
    /// 响应帧标识符。
    pub rx_id: u32,
    /// 单次等待响应毫秒数。
    pub timeout_ms: u64,
}

/// 一条 `write` 命令的参数。
#[derive(Debug, Clone)]
pub struct WriteOptions {
    /// 会话参数；经 daemon 时只用到通道以外的部分。
    pub session: SessionOptions,
    /// 符号名。没有符号时按地址写 raw。
    pub symbol: Option<String>,
    /// 地址。有符号时用作一致性校验。
    pub address: Option<u32>,
    /// 原样字节（十六进制）。
    pub data: Option<String>,
    /// 物理值，按变量的元素类型与换算编码。
    pub value: Option<f64>,
    /// ELF 描述文件。
    pub elf: Option<PathBuf>,
    /// A2L 描述文件。给了它才算带语义档。
    pub a2l: Option<PathBuf>,
    /// 审计与快照目录。
    pub state_dir: PathBuf,
    /// 谁写入的，进审计。
    pub actor: String,
}

/// 写入报告。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WriteReport {
    /// 通道名。
    pub channel: String,
    /// 写的哪个标定量。
    pub symbol: String,
    /// 落在哪个地址。
    pub address: String,
    /// 写前读到的字节，空格分隔的十六进制。
    pub before_hex: String,
    /// 写后读回的字节。
    pub after_hex: String,
    /// 写前快照文件路径。
    pub snapshot_path: String,
    /// 是否做过量程校验。`false` 时界面标 `[raw]`。
    pub range_checked: bool,
    /// 量程下限，未校验时为空。
    pub range_min: Option<f64>,
    /// 量程上限，未校验时为空。
    pub range_max: Option<f64>,
    /// 本次写入的物理值，未校验时为空。
    pub physical: Option<f64>,
    /// 审计时刻（ISO-8601 UTC）。
    pub audited_at: String,
}

impl WriteReport {
    /// 人类可读形态：写前值、量程结论、写后值、留痕位置，四行都不可省。
    pub fn to_human(&self) -> String {
        let range = if self.range_checked {
            format!(
                "量程 {}..={} 通过（物理值 {}）",
                self.range_min.unwrap_or_default(),
                self.range_max.unwrap_or_default(),
                self.physical.unwrap_or_default()
            )
        } else {
            "[raw] 无量程信息，未校验".to_owned()
        };
        format!(
            "写入 {} {}（{}）\n  写前 {}\n  {}\n  写后 {}\n  快照 {}\n  审计 {}",
            self.symbol,
            self.address,
            self.channel,
            self.before_hex,
            range,
            self.after_hex,
            self.snapshot_path,
            self.audited_at
        )
    }
}

/// 一条差异的对外形状。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DifferenceRow {
    /// 符号名。
    pub symbol: String,
    /// 地址。
    pub address: String,
    /// 左侧字节；空串表示左侧没有这条。
    pub left_hex: String,
    /// 右侧字节；空串表示右侧没有这条。
    pub right_hex: String,
}

impl DifferenceRow {
    fn of(difference: &Difference) -> Self {
        Self {
            symbol: difference.symbol().to_string(),
            address: difference.address().to_string(),
            left_hex: difference.left().map_or_else(String::new, hex_spaced),
            right_hex: difference.right().map_or_else(String::new, hex_spaced),
        }
    }
}

/// 描述文件里的变量树与输入档。两者同源，不分开解析。
fn descriptors(options: &WriteOptions) -> (Option<VariableTree>, SourceMode) {
    match openape_assembly::load_variables(options.elf.as_deref(), options.a2l.as_deref()) {
        Some(loaded) => (loaded.tree, loaded.mode),
        None => (None, SourceMode::ElfOnly),
    }
}

fn invalid_field(
    variable: &Variable,
    field: &str,
    expected: String,
    actual: String,
    message: String,
) -> Fault {
    let fault = usage_fault(message);
    let diagnostic = Diagnostic::new(fault.code(), fault.severity(), fault.message())
        .with_target(Target::variable(variable.symbol().to_string()).with_field(field))
        .with_expectation(expected, actual)
        .with_execution(openape_diag::ExecutionState::Rejected)
        .with_suggestion("请核对当前描述文件中的目标地址、长度、类型与换算")
        .with_retry(openape_diag::RetryCondition::after_condition(
            "修正参数并重新核对目标后提交",
        ));
    crate::lease::attach_diagnostic_fields(fault, &diagnostic)
}

/// 把用户给的值变成字节与目标变量。
fn resolve(
    tree: Option<&VariableTree>,
    options: &WriteOptions,
) -> Result<(Variable, Vec<u8>), Fault> {
    let named = match options.symbol.as_deref() {
        Some(name) => {
            let symbol = Symbol::new(name.trim())
                .ok_or_else(|| usage_fault(format!("符号 {name:?} 不合法")))?;
            let tree = tree
                .ok_or_else(|| usage_fault("按符号写需要描述文件：给 --elf 或 --a2l".to_owned()))?;
            Some(
                tree.get(&symbol)
                    .cloned()
                    .ok_or_else(|| usage_fault(format!("描述文件里没有 {symbol}")))?,
            )
        }
        None => None,
    };

    let (data, address) = match (&options.data, options.value) {
        (Some(text), None) => {
            let data = parse_hex_bytes(text)?;
            let address = options
                .address
                .or_else(|| named.as_ref().map(|variable| variable.address().get()))
                .ok_or_else(|| usage_fault("没有 --symbol 时必须给 --address".to_owned()))?;
            (data, address)
        }
        (None, Some(value)) => {
            let variable = named.as_ref().ok_or_else(|| {
                usage_fault("给 --value 需要 --symbol 与描述文件：按地址猜类型等于猜".to_owned())
            })?;
            let data = openape_cal_core::value::from_physical(
                value,
                variable.elem(),
                variable.byte_order(),
                variable.semantics(),
            )
            .ok_or_else(|| {
                invalid_field(
                    variable,
                    "values[0]",
                    format!("可按 {:?} 及当前换算编码的物理值", variable.elem()),
                    value.to_string(),
                    format!(
                        "{value} 编不成 {} 的字节：超出类型范围或换算不可逆",
                        variable.symbol()
                    ),
                )
            })?;
            (data, variable.address().get())
        }
        (Some(_), Some(_)) => {
            return Err(usage_fault(
                "--data 与 --value 只能给一个：给两个无法判断以哪个为准".to_owned(),
            ));
        }
        (None, None) => {
            return Err(usage_fault(
                "要么给 --value（按符号编码），要么给 --data（原样字节）".to_owned(),
            ));
        }
    };
    if data.is_empty() {
        return Err(usage_fault(
            "写入数据为空：写 0 字节不会改变任何东西".to_owned(),
        ));
    }

    let target = match named {
        Some(variable) => {
            if let Some(address) = options.address
                && address != variable.address().get()
            {
                return Err(invalid_field(
                    &variable,
                    "address",
                    variable.address().to_string(),
                    format!("0x{address:08x}"),
                    format!(
                        "{} 的首地址是 {}，与 --address 0x{address:08x} 不符",
                        variable.symbol(),
                        variable.address()
                    ),
                ));
            }
            if variable.byte_len().map(|len| len.get() as usize) != Some(data.len()) {
                return Err(invalid_field(
                    &variable,
                    "len",
                    variable
                        .byte_len()
                        .map_or_else(|| "合法字节长度".into(), |len| len.get().to_string()),
                    data.len().to_string(),
                    format!(
                        "{} 是 {:?} 字节，给了 {} 字节",
                        variable.symbol(),
                        variable.byte_len().map(|len| len.get()),
                        data.len()
                    ),
                ));
            }
            variable
        }
        None => raw_variable(address, data.len())?,
    };
    Ok((target, data))
}

fn raw_variable(address: u32, len: usize) -> Result<Variable, Fault> {
    let symbol = Symbol::new("raw").ok_or_else(|| usage_fault("符号不合法".to_owned()))?;
    let dims = u32::try_from(len).map_err(|_| usage_fault("写入长度过大".to_owned()))?;
    Variable::new(
        symbol,
        openape_cal_core::Address::new(address),
        openape_cal_core::ElemType::U8,
    )
    .with_dims(vec![dims])
    .ok_or_else(|| usage_fault("写入长度不合法".to_owned()))
}

/// `write`：直连设备单点写。
pub async fn write_direct(options: &WriteOptions, json: bool) -> Result<String, Fault> {
    let (tree, mode) = descriptors(options);
    let (target, data) = resolve(tree.as_ref(), options)?;
    let config = session_config(
        &options.session.channel,
        options.session.tx_id,
        options.session.rx_id,
        options.session.timeout_ms,
    )?;
    let mut session = openape_assembly::backend::open_session(config)?;
    session.connect(0).await?;
    let context = WriteContext::open(&options.state_dir, &options.actor, mode)?;
    let written = session.write_one(&target, &data, &context).await;
    let channel = session.channel().to_owned();
    session.disconnect().await.ok();
    let written = written.map_err(direct_write_fault)?;
    let (range_checked, min, max, physical) = match written.range {
        openape_session::RangeVerdict::Within { physical, min, max } => {
            (true, Some(min), Some(max), Some(physical))
        }
        openape_session::RangeVerdict::Unchecked => (false, None, None, None),
    };
    let report = WriteReport {
        channel,
        symbol: written.symbol.to_string(),
        address: written.address.to_string(),
        before_hex: hex_spaced(&written.before),
        after_hex: hex_spaced(&written.after),
        snapshot_path: written.snapshot.display().to_string(),
        range_checked,
        range_min: min,
        range_max: max,
        physical,
        audited_at: written.audit.at.to_string(),
    };
    let human = report.to_human();
    render(json, &report, || human)
}

fn direct_write_fault(fault: Fault) -> Fault {
    let code = fault.code();
    let source = Diagnostic::from_fault(&fault);
    let mut diagnostic = if code == FaultCode::from_const(Domain::Session, 15) {
        Diagnostic::out_of_range(
            code,
            fault.severity(),
            fault.message(),
            source
                .target()
                .cloned()
                .unwrap_or_else(|| Target::session("write")),
            fault
                .context("expected")
                .unwrap_or("对象定义的有效范围")
                .into(),
            fault
                .context("actual")
                .or_else(|| fault.context("physical"))
                .unwrap_or("无效物理值")
                .into(),
        )
    } else if code == FaultCode::from_const(Domain::Xcp, 1) {
        Diagnostic::timeout(
            code,
            fault.severity(),
            fault.message(),
            source.target().cloned().or_else(|| {
                fault
                    .context("command")
                    .map(|command| Target::session("xcp").with_field(command))
            }),
            fault
                .context("actual")
                .unwrap_or("等待响应超时，未收到确定回执"),
        )
    } else {
        return fault;
    };
    diagnostic = diagnostic.with_causes(source.causes().iter().cloned());
    for suggestion in source.suggestions() {
        diagnostic = diagnostic.with_suggestion(suggestion.clone());
    }
    for (key, value) in source.details() {
        diagnostic = diagnostic.with_detail(source.detail_level(), key, || value.clone());
    }
    crate::lease::attach_diagnostic_fields(fault, &diagnostic)
}

fn batch_request(actor: &str, items: &[String]) -> Result<openape_proto::BatchWriteRequest, Fault> {
    if !(1..=256).contains(&items.len()) || actor.trim().is_empty() {
        return Err(usage_fault(
            "批次须包含 1 至 256 项且审计署名不能为空".into(),
        ));
    }
    let mut symbols = std::collections::HashSet::new();
    let mut addresses = std::collections::HashSet::new();
    let mut writes = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let invalid = || usage_fault(format!("第 {} 项应为 符号@地址=有限物理值", index + 1));
        let (location, value) = item.rsplit_once('=').ok_or_else(invalid)?;
        let (symbol, address) = location.rsplit_once('@').ok_or_else(invalid)?;
        let symbol = Symbol::new(symbol.trim()).ok_or_else(invalid)?.to_string();
        let address = match address
            .strip_prefix("0x")
            .or_else(|| address.strip_prefix("0X"))
        {
            Some(hex) => u32::from_str_radix(hex, 16),
            None => address.parse::<u32>(),
        }
        .map_err(|_| invalid())?;
        let value = value
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(invalid)?;
        if !symbols.insert(symbol.clone()) || !addresses.insert(address) {
            return Err(usage_fault(format!(
                "第 {} 项重复指定了符号或地址",
                index + 1
            )));
        }
        writes.push(openape_proto::WriteRequest {
            symbol,
            address: format!("0x{address:08x}"),
            value: Some(value),
            actor: actor.to_owned(),
            ..Default::default()
        });
    }
    Ok(openape_proto::BatchWriteRequest { writes })
}

fn unconfirmed_batch(reference: &str) -> Fault {
    let diagnostic = Diagnostic::timeout(
        FaultCode::from_const(Domain::Xcp, 1),
        Severity::Error,
        "批量写入未取得可信回执，禁止直接重发",
        Some(Target::session(reference).with_field("write_batch")),
        "请求是否生效尚未确认",
    )
    .with_detail(openape_diag::DetailLevel::Summary, "batch_no", || {
        reference.to_owned()
    });
    crate::lease::attach_diagnostic_fields(
        Fault::new(
            diagnostic.code(),
            diagnostic.severity(),
            diagnostic.message(),
        ),
        &diagnostic,
    )
}

/// 经 daemon 申请一次短租约，提交整批具名物理值。绝不拆成单次写入或自动重试。
pub async fn write_batch_via_daemon(
    url: &str,
    actor: &str,
    items: &[String],
    json: bool,
) -> Result<String, Fault> {
    let batch = batch_request(actor, items)?;
    let expected = batch
        .writes
        .iter()
        .map(|w| (w.symbol.clone(), w.address.clone()))
        .collect::<Vec<_>>();
    let channel = crate::commands::daemon_channel(url).await?;
    let mut lease = openape_proto::write_lease_client::WriteLeaseClient::new(channel.clone());
    let mut client = openape_proto::calibration_client::CalibrationClient::new(channel);
    let response = with_cli_lease(&mut lease, actor, |token| async move {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let reference = format!("{:x}-{stamp:x}", std::process::id());
        let mut request = with_lease_metadata(batch, &token)?;
        request.metadata_mut().insert(
            openape_proto::CORRELATION_HEADER,
            reference
                .parse()
                .map_err(|_| usage_fault("批次核查码无效".into()))?,
        );
        let confirmed_or_unknown = |fault: Fault| {
            if crate::lease::carried_diagnostic(&fault).is_some() {
                fault
            } else {
                unconfirmed_batch(&reference)
            }
        };
        let response = client
            .write_batch(request)
            .await
            .map_err(daemon_status_fault)
            .map_err(confirmed_or_unknown)?;
        let outcome = response.get_ref();
        if outcome.committed
            && (outcome.written.len() != expected.len()
                || outcome
                    .written
                    .iter()
                    .zip(&expected)
                    .any(|(row, (symbol, address))| {
                        &row.symbol != symbol || &row.address != address
                    })
                || !outcome.unrestored.is_empty()
                || !outcome.failure.is_empty())
        {
            return Err(unconfirmed_batch(&reference));
        }
        crate::commands::daemon_batch_result(response).map_err(confirmed_or_unknown)
    })
    .await?;
    let receipt = response.into_inner();
    render(json, &receipt, || {
        let mut lines = vec![format!("批量提交成功，共 {} 项", receipt.written.len())];
        for row in &receipt.written {
            lines.push(format!(
                "{} {}: {} -> {} @ {}",
                row.symbol, row.address, row.before_hex, row.after_hex, row.audited_at
            ));
        }
        lines.join("\n")
    })
}

/// `write`：经 daemon 代写。
pub async fn write_via_daemon(
    url: &str,
    options: &WriteOptions,
    json: bool,
) -> Result<String, Fault> {
    let (tree, _) = descriptors(options);
    let (target, data) = resolve(tree.as_ref(), options)?;
    let request = openape_proto::WriteRequest {
        address: target.address().to_string(),
        len: u32::try_from(data.len()).unwrap_or(u32::MAX),
        data_hex: hex::encode(&data),
        symbol: options.symbol.clone().unwrap_or_default(),
        actor: options.actor.clone(),
        value: None,
    };
    let mut clients = connect_daemon(url).await?;
    let lease = &mut clients.lease;
    let write = &mut clients.write;
    let response = with_cli_lease(lease, &options.actor, move |token| async move {
        let request = with_lease_metadata(request, &token)?;
        write
            .write_memory(request)
            .await
            .map_err(daemon_status_fault)
            .map(tonic::Response::into_inner)
    })
    .await?;
    let range = response.range;
    let report = WriteReport {
        channel: response.channel,
        symbol: response.symbol,
        address: response.address,
        before_hex: response.before_hex,
        after_hex: response.after_hex,
        snapshot_path: response.snapshot_path,
        range_checked: response.range_checked,
        range_min: range.as_ref().map(|range| range.min),
        range_max: range.as_ref().map(|range| range.max),
        physical: range.map(|range| range.physical),
        audited_at: response.audited_at,
    };
    let human = report.to_human();
    render(json, &report, || human)
}

/// `page get`。
pub async fn page_get(
    options: &SessionOptions,
    url: Option<&str>,
    json: bool,
) -> Result<String, Fault> {
    let (channel, page) = match url {
        Some(url) => {
            let mut clients = connect_daemon(url).await?;
            let response = clients
                .write
                .get_cal_page(openape_proto::Empty {})
                .await
                .map_err(daemon_status_fault)?
                .into_inner();
            (
                response.channel,
                u8::try_from(response.page).unwrap_or(u8::MAX),
            )
        }
        None => {
            let mut session = open_direct(options).await?;
            let page = session.cal_page().await?;
            let channel = session.channel().to_owned();
            session.disconnect().await.ok();
            (channel, page)
        }
    };
    render_page(json, &channel, page)
}

/// `page set`。
pub async fn page_set(
    options: &SessionOptions,
    url: Option<&str>,
    page: u8,
    json: bool,
) -> Result<String, Fault> {
    let (channel, actual) = match url {
        Some(url) => {
            let mut clients = connect_daemon(url).await?;
            let lease = &mut clients.lease;
            let write = &mut clients.write;
            let response = with_cli_lease(lease, "cli", move |token| async move {
                let request = with_lease_metadata(
                    openape_proto::SetCalPageRequest {
                        page: u32::from(page),
                    },
                    &token,
                )?;
                write
                    .set_cal_page(request)
                    .await
                    .map_err(daemon_status_fault)
                    .map(tonic::Response::into_inner)
            })
            .await?;
            (
                response.channel,
                u8::try_from(response.page).unwrap_or(u8::MAX),
            )
        }
        None => {
            let mut session = open_direct(options).await?;
            session.set_cal_page(page).await?;
            let actual = session.cal_page().await?;
            let channel = session.channel().to_owned();
            session.disconnect().await.ok();
            (channel, actual)
        }
    };
    render_page(json, &channel, actual)
}

/// `page diff`：只列有差异的地址。
pub async fn page_diff(
    options: &WriteOptions,
    url: Option<&str>,
    reference: u8,
    working: u8,
    json: bool,
) -> Result<String, Fault> {
    let (tree, mode) = descriptors(options);
    let differences: Vec<DifferenceRow> = match url {
        Some(url) => {
            let mut clients = connect_daemon(url).await?;
            let request = openape_proto::PageDiffRequest {
                reference_page: u32::from(reference),
                working_page: u32::from(working),
            };
            let lease = &mut clients.lease;
            let write = &mut clients.write;
            let response = with_cli_lease(lease, &options.actor, move |token| async move {
                let request = with_lease_metadata(request, &token)?;
                write
                    .diff_pages(request)
                    .await
                    .map_err(daemon_status_fault)
                    .map(tonic::Response::into_inner)
            })
            .await?;
            response
                .differences
                .iter()
                .map(|difference| DifferenceRow {
                    symbol: difference.symbol.clone(),
                    address: difference.address.clone(),
                    left_hex: difference.reference_hex.clone(),
                    right_hex: difference.working_hex.clone(),
                })
                .collect()
        }
        None => {
            let tree = tree
                .ok_or_else(|| usage_fault("页对比需要描述文件：给 --elf 或 --a2l".to_owned()))?;
            let mut session = open_direct(&options.session).await?;
            let differences = session.diff_pages(&tree, reference, working, mode).await?;
            session.disconnect().await.ok();
            differences.iter().map(DifferenceRow::of).collect()
        }
    };
    render_diff(
        json,
        &format!("页 {reference} 与页 {working}"),
        &format!("页 {reference}"),
        &format!("页 {working}"),
        &differences,
    )
}

/// `dataset diff`：比较两份 dataset 文件。
pub fn dataset_diff(left: &Path, right: &Path, json: bool) -> Result<String, Fault> {
    let left_dataset = load_dataset(left)?;
    let right_dataset = load_dataset(right)?;
    let differences = diff(&left_dataset, &right_dataset).map_err(|err| {
        usage_fault(err.to_string()).with_hint("两档 dataset（仅 ELF 与带 A2L）不可混比")
    })?;
    let rows: Vec<DifferenceRow> = differences.iter().map(DifferenceRow::of).collect();
    render_diff(
        json,
        &format!("{} 与 {}", left.display(), right.display()),
        &left.display().to_string(),
        &right.display().to_string(),
        &rows,
    )
}

/// `dataset restore`：把快照逐项写回 ECU，同样留痕。
pub async fn dataset_restore(
    snapshot: &Path,
    options: &WriteOptions,
    json: bool,
) -> Result<String, Fault> {
    let dataset = read_snapshot(snapshot)?;
    let (_, mode) = descriptors(options);
    if dataset.mode() != mode {
        return Err(usage_fault(format!(
            "快照是{}档，当前是{}档：两档数值不可混写",
            dataset.mode().label(),
            mode.label()
        )));
    }
    let config = session_config(
        &options.session.channel,
        options.session.tx_id,
        options.session.rx_id,
        options.session.timeout_ms,
    )?;
    let mut session = openape_assembly::backend::open_session(config)?;
    session.connect(0).await?;
    let context = WriteContext::open(&options.state_dir, &options.actor, mode)?;
    let written = session.restore_snapshot(&dataset, &context).await?;
    let channel = session.channel().to_owned();
    session.disconnect().await.ok();

    #[derive(serde::Serialize)]
    struct RestoreReport {
        channel: String,
        snapshot: String,
        restored: usize,
        rows: Vec<String>,
    }
    let rows: Vec<String> = written
        .iter()
        .map(|entry| {
            format!(
                "  {} {} → {}",
                entry.address,
                hex_spaced(&entry.before),
                hex_spaced(&entry.after)
            )
        })
        .collect();
    let human = format!(
        "{channel} 已按 {} 回滚 {} 项\n{}",
        snapshot.display(),
        written.len(),
        rows.join("\n")
    );
    render(
        json,
        &RestoreReport {
            channel,
            snapshot: snapshot.display().to_string(),
            restored: written.len(),
            rows,
        },
        || human,
    )
}

/// 页号报告的双模渲染。
fn render_page(json: bool, channel: &str, page: u8) -> Result<String, Fault> {
    #[derive(serde::Serialize)]
    struct PageReport<'a> {
        channel: &'a str,
        page: u8,
    }
    render(json, &PageReport { channel, page }, || {
        format!("{channel} 当前标定页 {page}")
    })
}

/// 差异报告的双模渲染。空差异要说清"两侧一致"，不是"没查"。
fn render_diff(
    json: bool,
    subject: &str,
    left_label: &str,
    right_label: &str,
    rows: &[DifferenceRow],
) -> Result<String, Fault> {
    #[derive(serde::Serialize)]
    struct DiffReport<'a> {
        subject: &'a str,
        left: &'a str,
        right: &'a str,
        differences: &'a [DifferenceRow],
    }
    render(
        json,
        &DiffReport {
            subject,
            left: left_label,
            right: right_label,
            differences: rows,
        },
        || {
            if rows.is_empty() {
                return format!("{subject} 一致，无差异");
            }
            let mut out = format!("{subject} 差异 {} 处", rows.len());
            for row in rows {
                out.push_str(&format!(
                    "\n  {} {} 左={} 右={}",
                    row.address, row.symbol, row.left_hex, row.right_hex
                ));
            }
            out
        },
    )
}

fn open_session_from(options: &SessionOptions) -> Result<Session, Fault> {
    let config = session_config(
        &options.channel,
        options.tx_id,
        options.rx_id,
        options.timeout_ms,
    )?;
    openape_assembly::backend::open_session(config)
}

async fn open_direct(options: &SessionOptions) -> Result<Session, Fault> {
    let mut session = open_session_from(options)?;
    session.connect(0).await?;
    Ok(session)
}

fn load_dataset(path: &Path) -> Result<Dataset, Fault> {
    let text = std::fs::read_to_string(path)
        .map_err(|err| usage_fault(format!("读不了 {}：{err}", path.display())))?;
    Dataset::from_json(&text).map_err(|err| usage_fault(err.to_string()))
}

fn parse_hex_bytes(text: &str) -> Result<Vec<u8>, Fault> {
    let compact: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    hex::decode(&compact).ok_or_else(|| usage_fault(format!("{text:?} 不是十六进制字节串")))
}

fn hex_spaced(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod write_tests {
    use super::*;
    use openape_diag::{ExecutionState, RecoveryState};

    #[test]
    fn direct_write_preserves_range_and_timeout_states_in_both_formats() {
        let range = Fault::new(
            FaultCode::from_const(Domain::Session, 15),
            Severity::Error,
            "越界",
        )
        .with_context("symbol", "gain")
        .with_context("field", "values[0]")
        .with_context("expected", "0..=1")
        .with_context("actual", "2");
        let timeout = Fault::new(
            FaultCode::from_const(Domain::Xcp, 1),
            Severity::Error,
            "写入超时",
        )
        .with_context("command", "DOWNLOAD");
        for (fault, execution, recovery, retry, field) in [
            (
                range,
                ExecutionState::Rejected,
                RecoveryState::NotRequired,
                "after_condition",
                "values[0]",
            ),
            (
                timeout,
                ExecutionState::Unknown,
                RecoveryState::Unknown,
                "after_verification",
                "DOWNLOAD",
            ),
        ] {
            let mapped = direct_write_fault(fault);
            let diagnostic: Diagnostic =
                serde_json::from_str(&crate::output::render_fault(&mapped, true)).expect("JSON");
            assert_eq!(
                crate::output::render_fault(&mapped, false),
                diagnostic.to_string()
            );
            assert_eq!(diagnostic.execution(), execution);
            assert_eq!(diagnostic.recovery(), recovery);
            assert_eq!(diagnostic.retry().kind(), retry);
            assert_eq!(diagnostic.target().and_then(Target::field), Some(field));
            assert!(diagnostic.expected().is_some() && diagnostic.actual().is_some());
            assert!(!diagnostic.auto_retry_allowed());
        }
    }

    #[test]
    fn invalid_local_field_is_rejected_with_target_and_expectations() {
        let variable = raw_variable(0x1000, 2).expect("目标");
        let fault = invalid_field(&variable, "len", "2".into(), "1".into(), "长度不符".into());
        let diagnostic = crate::lease::carried_diagnostic(&fault).expect("诊断");
        assert_eq!(diagnostic.target().and_then(Target::field), Some("len"));
        assert_eq!(diagnostic.execution(), ExecutionState::Rejected);
        assert_eq!(
            diagnostic.expected().map(ToString::to_string).as_deref(),
            Some("2")
        );
        assert_eq!(
            diagnostic.actual().map(ToString::to_string).as_deref(),
            Some("1")
        );
        assert!(!diagnostic.auto_retry_allowed());
    }

    #[test]
    fn invalid_batch_is_rejected_before_any_lease_request() {
        for items in [
            vec![],
            vec!["gain=1"],
            vec!["gain@0x10=NaN"],
            vec!["gain@0x10=inf"],
            vec!["gain@0x10=1", "gain@0x20=2"],
            vec!["gain@0x10=1", "bias@16=2"],
            vec!["gain@0x10=1"; 257],
        ] {
            let items = items.into_iter().map(str::to_owned).collect::<Vec<_>>();
            assert!(batch_request("operator", &items).is_err());
        }
    }
}
