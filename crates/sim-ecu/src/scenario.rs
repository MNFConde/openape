//! 确定性模拟场景：固定样本、命令事件轨迹与故障触发点。
//!
//! 场景只描述相对正常行为最小的偏差：内存样本在装配时写入活动页，故障按
//! 命令码与出现次数命中。每次命中都记入事件轨迹，测试可同时断言输出的
//! 字节、主站错误码以及从站命令序列。

use openape_xcp_proto::{CommandCode, ErrorCode};

/// 一份可重复执行的从站场景。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SimScenario {
    samples: Vec<(u32, Vec<u8>)>,
    faults: Vec<FaultPoint>,
}

impl SimScenario {
    /// 空场景：固定样本为空，不注入故障。
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加一段固定内存样本。装配场景时写入当前活动页。
    pub fn with_sample(mut self, address: u32, data: impl Into<Vec<u8>>) -> Self {
        self.samples.push((address, data.into()));
        self
    }

    /// 追加一个故障触发点。多个触发点按配置顺序匹配，同一命令最多命中一个。
    pub fn with_fault(mut self, fault: FaultPoint) -> Self {
        self.faults.push(fault);
        self
    }

    pub(crate) fn samples(&self) -> &[(u32, Vec<u8>)] {
        &self.samples
    }

    pub(crate) fn into_runtime(self) -> ScenarioRuntime {
        ScenarioRuntime::new(self.faults)
    }
}

/// 一次故障注入的触发规则。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaultPoint {
    /// 要命中的命令码。
    pub command: CommandCode,
    /// 先放过的同命令次数；`0` 表示第一次出现就命中。
    pub skip: usize,
    /// 连续命中的同命令次数；`usize::MAX` 表示持续命中。
    pub count: usize,
    /// 命中后执行的动作。
    pub action: ScenarioFault,
}

impl FaultPoint {
    /// 只命中一次。
    pub const fn once(command: CommandCode, skip: usize, action: ScenarioFault) -> Self {
        Self {
            command,
            skip,
            count: 1,
            action,
        }
    }

    /// 从第 `skip + 1` 次出现起连续命中 `count` 次；`count == 0` 时不命中。
    pub const fn times(
        command: CommandCode,
        skip: usize,
        count: usize,
        action: ScenarioFault,
    ) -> Self {
        Self {
            command,
            skip,
            count,
            action,
        }
    }

    /// 从第 `skip + 1` 次出现起一直命中到场景结束。
    pub const fn always(command: CommandCode, skip: usize, action: ScenarioFault) -> Self {
        Self {
            command,
            skip,
            count: usize::MAX,
            action,
        }
    }
}

/// 故障触发点执行的动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScenarioFault {
    /// 不回响应，主站按重发配置走到超时。
    DropResponse,
    /// 立即断链：释放从站会话资源，并在下一次 `CONNECT` 前不再响应。
    ///
    /// 触发动作的命令本身也不回包，因此主站看到的是超时或总线失败。
    Disconnect,
    /// 作废已发种子并保持未解锁，返回指定从站错误码。
    ///
    /// 通常配置在 `UNLOCK` 命令上，用于模拟 ECU 拒绝正确密钥。
    RejectUnlock(ErrorCode),
    /// 对 `DOWNLOAD` / `SHORT_DOWNLOAD` 只写入数据前缀再返回错误。
    ///
    /// `accepted` 是实际提交的字节数，`error` 是随后返回的从站错误码。写入
    /// 失败后传输地址不前进，与正常写成功路径区分开。
    PartialWrite {
        /// 实际写入的字节数，从命令数据开头截取。
        accepted: usize,
        /// 前缀写入后返回的错误码。
        error: ErrorCode,
    },
    /// 正常处理读命令后篡改响应载荷的一个字节。
    ///
    /// 用于模拟 ECU 接受写入但读回镜像、裁剪或损坏了数据；主站写后校验应
    /// 报读回不一致。`offset` 是已剥 PID 的响应载荷内偏移。
    MismatchRead {
        /// 响应载荷中的字节偏移。
        offset: usize,
        /// 与该字节异或的值。
        xor: u8,
    },
}

/// 场景执行后的单条响应结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScenarioOutcome {
    /// 从站返回正响应。
    Ok,
    /// 从站返回错误码原值。
    Error(u8),
    /// 命中 `DropResponse`，没有回包。
    Dropped,
    /// 连接已断，直到下一次 `CONNECT`。
    Disconnected,
}

/// 场景轨迹中的一条命令事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScenarioEvent {
    /// 收到的命令码。
    pub command: CommandCode,
    /// 该命令的处理结果。
    pub outcome: ScenarioOutcome,
}

#[derive(Debug)]
struct FaultState {
    point: FaultPoint,
    seen: usize,
    fired: usize,
}

#[derive(Debug)]
pub(crate) struct ScenarioRuntime {
    faults: Vec<FaultState>,
    events: Vec<ScenarioEvent>,
    link_down: bool,
}

impl ScenarioRuntime {
    fn new(faults: Vec<FaultPoint>) -> Self {
        let faults = faults
            .into_iter()
            .map(|point| FaultState {
                point,
                seen: 0,
                fired: 0,
            })
            .collect();
        Self {
            faults,
            events: Vec::new(),
            link_down: false,
        }
    }

    pub(crate) fn events(&self) -> &[ScenarioEvent] {
        &self.events
    }

    pub(crate) fn link_down(&self) -> bool {
        self.link_down
    }

    pub(crate) fn disconnect(&mut self) {
        self.link_down = true;
    }

    pub(crate) fn reconnect(&mut self) {
        self.link_down = false;
    }

    pub(crate) fn record(&mut self, command: CommandCode, outcome: ScenarioOutcome) {
        self.events.push(ScenarioEvent { command, outcome });
    }

    pub(crate) fn next_fault(&mut self, command: CommandCode) -> Option<ScenarioFault> {
        let mut chosen = None;
        for state in &mut self.faults {
            if state.point.command != command {
                continue;
            }
            state.seen = state.seen.saturating_add(1);
            if chosen.is_none() && state.seen > state.point.skip && state.fired < state.point.count
            {
                state.fired = state.fired.saturating_add(1);
                chosen = Some(state.point.action);
            }
        }
        chosen
    }
}
