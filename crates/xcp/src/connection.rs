//! XCP 连接抽象。这是三道屏蔽墙的第二道：上层只认本 trait，
//! 传输介质（CAN 现在、以太网后补）差异收在实现里。

use std::sync::Arc;

use async_trait::async_trait;
use openape_cal_core::quirk::Quirks;
use openape_cal_core::{Address, ByteLen};
use openape_diag::{Domain, Fault, FaultCode, Severity};

use crate::daq::DaqListSpec;

/// 建链后从站报告的会话参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectInfo {
    /// 资源位。
    pub resource: u8,
    /// 通信模式基本字节（bit0 为字节序）。
    pub comm_mode_basic: u8,
    /// 从站能接收的单帧上限。
    pub max_cto: u16,
    /// 从站能发送的单帧上限。
    pub max_dto: u16,
    /// 协议版本。CAN 上传不进去时为 `None`，不臆造默认值。
    pub protocol_version: Option<(u8, u8)>,
    /// 传输层版本。同上。
    pub transport_version: Option<(u8, u8)>,
}

/// 会话状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionStatus {
    /// 是否已建立会话。
    pub running: bool,
    /// 保护状态字节。
    pub protection: u8,
}

/// 一个事件通道（GET_DAQ_EVENT_INFO）。
///
/// DAQ 按事件出帧：配一条 DAQ 之前要先知道事件号。从站自己登记的事件
/// 号 master 无法推算，只能查询。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaqEvent {
    /// 事件号。
    pub index: u16,
    /// 事件属性字节（bit2 支持 DAQ）。
    pub properties: u8,
    /// 该事件最多可挂的 DAQ list 数。
    pub max_daq_lists: u8,
    /// 周期数与单位（time_cycle 为 0 表示 sporadic）。
    pub time_cycle: u8,
    /// 时间单位（ASAM 编码：0=1ns，3=1µs，6=1ms）。
    pub time_unit: u8,
    /// 名字。从站登记时用的标识，形如 `mainloop`。
    pub name: String,
}

/// 已完成定位、尚未发送首个数据帧的写操作。丢弃即取消，独占借用防止定位被覆盖。
#[must_use]
pub struct PendingDownload<'a>(
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), Fault>> + Send + 'a>>,
);

impl<'a> PendingDownload<'a> {
    /// 交给构造器的任务须从首次修改开始，不能再异步等待定位。
    pub fn new(task: impl std::future::Future<Output = Result<(), Fault>> + Send + 'a) -> Self {
        Self(Box::pin(task))
    }

    /// 仅在调用方完成最后一次准入检查后执行一次。
    pub async fn dispatch(self) -> Result<(), Fault> {
        self.0.await
    }
}

/// 一条 XCP 连接。
///
/// 上层只经 `dyn` 使用本 trait：设备可以是 XCP-on-CAN 主站，也可以是原生
/// 说协议的设备，两者都不向上暴露具体类型。
#[async_trait]
pub trait XcpConnection: Send + Sync {
    /// 建链前换上对端怪癖声明（D-30）。
    ///
    /// 上层在第一条命令之前注入；实现要么真的按同一份声明解释响应，要么
    /// 显式拒绝，不得收下之后默默忽略。
    fn set_quirks(&mut self, quirks: Arc<dyn Quirks>);

    /// 校验一批 DAQ 列表能否下发，且不发送任何帧。
    ///
    /// 运行时重配先用它挡掉本地可判定的错误，保证校验失败时旧采集不被
    /// `FREE_DAQ` 破坏。空列表合法，用于清空从站上的 DAQ 配置。没有 DAQ
    /// 能力的实现必须报错，不得以默认成功掩盖能力缺失。
    fn validate_daq(&self, lists: &[DaqListSpec]) -> Result<(), Fault>;

    /// 建立会话。
    async fn connect(&mut self, mode: u8) -> Result<ConnectInfo, Fault>;

    /// 结束会话。
    async fn disconnect(&mut self) -> Result<(), Fault>;

    /// 查会话状态。
    async fn status(&mut self) -> Result<SessionStatus, Fault>;

    /// 读一段内存。按地址短读，不动传输地址。
    async fn read(&mut self, address: Address, len: ByteLen) -> Result<Vec<u8>, Fault>;

    /// 写一段内存：短写或按单帧容量分块，写完读回校验。
    ///
    /// 读回不一致即失败——写入是本软件唯一会改变 ECU 状态的操作，静默成功
    /// 比报错危险得多。
    async fn write(&mut self, address: Address, data: &[u8]) -> Result<(), Fault>;

    /// 默认实现适用于直接写入的驱动。需要异步定位的驱动必须覆盖此方法，
    /// 先完成所有不改数据的等待，再交还尚未启动的下载任务。
    async fn prepare_write<'a>(
        &'a mut self,
        address: Address,
        data: &'a [u8],
    ) -> Result<PendingDownload<'a>, Fault> {
        checked_write_len(address, data.len())?;
        Ok(PendingDownload::new(async move {
            self.write(address, data).await
        }))
    }

    /// 取当前标定页号。
    async fn cal_page(&mut self) -> Result<u8, Fault>;

    /// 切标定页，并读回确认切换生效。
    async fn set_cal_page(&mut self, page: u8) -> Result<(), Fault>;

    /// 完成资源保护解锁（GET_SEED → 算密钥 → UNLOCK）。
    async fn unlock(&mut self) -> Result<(), Fault>;

    /// 列出从站登记的事件通道。
    ///
    /// 先 GET_DAQ_PROCESSOR_INFO 拿事件总数，再逐个 GET_DAQ_EVENT_INFO。
    /// 从站不支持事件查询（可选命令）时报错并给指引——上层仍可手动指定
    /// 事件号配 DAQ。
    async fn daq_events(&mut self) -> Result<Vec<DaqEvent>, Fault>;

    /// 是否能独立停止并改配一条列表，默认原生驱动不支持。
    fn supports_list_switch(&self) -> bool {
        false
    }

    /// 只改变指定列表的事件，保留 ODT 与其余列表。失败由会话恢复。
    async fn switch_list(
        &mut self,
        _index: u16,
        _spec: &DaqListSpec,
        _first: u8,
    ) -> Result<(), Fault> {
        Err(fault(
            seq::DAQ,
            Severity::Error,
            "该驱动不支持独立切换 DAQ 事件",
        ))
    }

    /// 配置并启动 DAQ，返回把 DTO 切回信号的布局。
    ///
    /// 走完 FREE_DAQ → 分配 → 写条目 → 设模式 → 启停，成功后从站开始按事件
    /// 通道周期发帧。失败时从站可能停在半配置状态，调用方应重新配置而不是
    /// 接着用。
    async fn configure_daq(
        &mut self,
        lists: &[crate::daq::DaqListSpec],
    ) -> Result<crate::daq::DaqLayout, Fault>;
}

/// XCP 域的故障序号。集中在此，避免各处散落魔法数字。
pub mod seq {
    /// 等待从站响应超时。
    pub const TIMEOUT: u32 = 1;
    /// 响应与请求对不上。
    pub const PROTOCOL: u32 = 2;
    /// 从站返回错误码。
    pub const SLAVE_ERROR: u32 = 3;
    /// 帧编解码失败。
    pub const CODEC: u32 = 4;
    /// 会话尚未建立。
    pub const NOT_CONNECTED: u32 = 5;
    /// 底层总线出错。
    pub const BUS: u32 = 6;
    /// 读长度超出单帧能力。
    pub const TOO_LONG: u32 = 7;
    /// DAQ 配置被拒或从站不支持。
    pub const DAQ: u32 = 8;
    /// 写入参数本身不合法（空写、超长）。
    pub const WRITE: u32 = 9;
    /// 写后读回与写入值不一致。
    pub const VERIFY: u32 = 10;
    /// 标定页号不被接受或切换未生效。
    pub const PAGE: u32 = 11;
    /// 解锁未通过。
    pub const UNLOCK: u32 = 12;
}

/// 写前确认整段可由一次逻辑读回校验，末字节允许恰好落在最大地址。
pub fn checked_write_len(address: Address, size: usize) -> Result<ByteLen, Fault> {
    if size == 0 {
        return Err(fault(
            seq::WRITE,
            Severity::Error,
            format!("写入 {address} 的长度为 0"),
        )
        .with_hint("写 0 字节不会改变任何东西，检查标定量的长度来源"));
    }
    let len = u16::try_from(size)
        .ok()
        .and_then(ByteLen::new)
        .ok_or_else(|| {
            fault(
                seq::WRITE,
                Severity::Error,
                format!("写入长度 {size} 字节，超出单次可读范围"),
            )
        })?;
    if address.checked_offset(u32::from(len.get()) - 1).is_none() {
        return Err(fault(
            seq::WRITE,
            Severity::Error,
            format!("写入 {address} 起 {size} 字节超出地址范围"),
        ));
    }
    Ok(len)
}

/// 构造一条 XCP 域故障。序号固定在 [`seq`] 的常量里，构造不会失败。
pub(crate) fn fault(sequence: u32, severity: Severity, message: impl Into<String>) -> Fault {
    #[expect(
        clippy::expect_used,
        reason = "本 crate 的 fault() 调用点只传 seq:: 常量表里的序号，运行期不参与"
    )]
    let code = FaultCode::new(Domain::Xcp, sequence).expect("序号常量在 1..=999 内");
    Fault::new(code, severity, message)
}
