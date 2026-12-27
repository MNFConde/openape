//! XCP 从站模拟器。
//!
//! 内核自研（[D-12](../../../docs/decisions.md#d-12-xcp-on-can-从站自研)）：上游
//! xcp-lite 没有 CAN 传输层。命令处理是纯函数，收发在外层循环里，测试因此
//! 不必碰总线。

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::time::Duration;

use openape_bus::{Bus, CanFrame, CanId};
use openape_diag::{Domain, Fault, FaultCode, Metrics, Severity};
use openape_xcp_proto::{
    Command, CommandCode, ErrorCode, ExampleSeedKey, HeaderMode, Response, SeedKey, resource,
};

pub mod calibration;
pub mod daq;
pub mod scenario;

use daq::{DaqState, OdtEntry};
use scenario::ScenarioRuntime;
pub use scenario::{FaultPoint, ScenarioEvent, ScenarioFault, ScenarioOutcome, SimScenario};

/// 虚拟内存大小（64 KiB），够放标定页与观测量。
pub const MEM_SIZE: usize = 0x10000;

/// 标定页数。页 0 与页 1 各有一份独立内存。
pub const PAGE_COUNT: usize = 2;

/// 从站参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimEcuConfig {
    /// 命令帧标识符（从站监听）。
    pub command_id: CanId,
    /// 响应帧标识符（从站发送）。
    pub response_id: CanId,
    /// `sim-tick` 事件周期；`sim-slow` 为其 5 倍。DAQ list 按各自事件周期出帧。
    pub event_period: Duration,
    /// 出帧节拍的最大抖动：实际间隔落在 `period ± jitter`。
    pub jitter: Duration,
    /// 抖动用的伪随机种子。固定种子让"抖动"可复现，测试不靠运气。
    pub jitter_seed: u64,
}

impl SimEcuConfig {
    /// 与 M0-2 spike 一致的默认值。
    pub fn default_ids() -> Self {
        Self {
            command_id: CanId::standard_const(0x600),
            response_id: CanId::standard_const(0x601),
            event_period: Duration::from_millis(10),
            jitter: Duration::ZERO,
            jitter_seed: 0x5EED,
        }
    }
}

/// 一台虚拟 ECU。
#[derive(Debug)]
pub struct SimEcu {
    config: SimEcuConfig,
    /// 标定页内存：页 0 与页 1 各一份。分开存是页切换的唯一意义——若共用一块
    /// 内存，切页就只是换了个号码牌，页间对比也就无从谈起。
    pages: [Vec<u8>; PAGE_COUNT],
    /// 当前活动页。读写与 DAQ 都走这一页。
    page: usize,
    mta: u32,
    running: bool,
    daq: DaqState,
    /// 资源保护算法。`None` 表示不保护，是自研从站的默认形态。
    protection: Option<Arc<dyn SeedKey>>,
    /// 怪癖扩展点（D-06）。默认是全规范的空声明——没有怪的 ECU 不碰它。
    quirks: Box<dyn openape_cal_core::quirk::Quirks>,
    /// 确定性场景（M6-01）。未启用时只走纯协议状态机。
    scenario: Option<ScenarioRuntime>,
    /// 已发出、尚未用掉的种子。`None` 表示没取过或已被用掉。
    pending_seed: Option<Vec<u8>>,
    /// 取过几次种子。种子随次数变化，重放上一次的密钥不会成功。
    seed_counter: u32,
    /// 是否已解锁。
    unlocked: bool,
    /// UPLOAD 的旁路缓冲：GET_DAQ_EVENT_INFO 这类「MTA 指到主机内存对
    /// 象」的命令把对象放这里，下一次 UPLOAD 优先取它（XCP 允许 MTA 指
    /// 向设备内存之外的载体，参考实现也是这么回事件名的）。
    upload_override: Option<Vec<u8>>,
}

impl SimEcu {
    /// 新建，内存清零，不启用资源保护。
    pub fn new(config: SimEcuConfig) -> Self {
        Self {
            config,
            pages: [vec![0; MEM_SIZE], vec![0; MEM_SIZE]],
            page: 0,
            mta: 0,
            running: false,
            daq: DaqState::default(),
            protection: None,
            quirks: Box::new(openape_cal_core::quirk::QuirkConfig::default().quirks()),
            scenario: None,
            pending_seed: None,
            seed_counter: 0,
            unlocked: false,
            upload_override: None,
        }
    }

    /// 注入怪癖（M5-07）：把一份声明式配置填进从站行为。注入路径与
    /// master 侧消费同一份 [`openape_cal_core::quirk::QuirkConfig`]——
    /// 类 ECU 差异在两侧都只是配置，不改代码。
    pub fn with_quirks(mut self, config: openape_cal_core::quirk::QuirkConfig) -> Self {
        self.quirks = Box::new(config.quirks());
        self
    }

    /// 启用资源保护。解锁前写入一律被拒——这是真 ECU 的常态，缓冲器等由
    /// 调用方决定装哪个算法。
    pub fn with_protection(mut self, algorithm: Arc<dyn SeedKey>) -> Self {
        self.protection = Some(algorithm);
        self
    }

    /// 启用确定性场景：先写入固定样本，再按触发点注入故障。
    ///
    /// 固定样本只写当前活动页（初始为页 0），不覆盖其它页。场景事件轨迹通过
    /// [`Self::scenario_events`] 读取。
    pub fn with_scenario(mut self, scenario: SimScenario) -> Self {
        for (address, data) in scenario.samples() {
            let _ = self.write_memory(*address, data);
        }
        self.scenario = Some(scenario.into_runtime());
        self
    }

    /// 配置。
    pub fn config(&self) -> &SimEcuConfig {
        &self.config
    }

    /// 当前活动页的内存。
    fn memory(&self) -> &[u8] {
        &self.pages[self.page]
    }

    /// 预置内存内容，供测试与夹具初始化。写的是当前活动页。
    pub fn poke(&mut self, address: u32, data: &[u8]) {
        let _ = self.write_memory(address, data);
    }

    /// 读内存，测试断言用。读的是当前活动页。
    pub fn peek(&self, address: u32, len: usize) -> &[u8] {
        let start = address as usize;
        &self.memory()[start..start + len]
    }

    /// 场景记录到的命令事件序列；未启用场景时为空。
    pub fn scenario_events(&self) -> &[ScenarioEvent] {
        self.scenario.as_ref().map_or(&[], ScenarioRuntime::events)
    }

    /// 当前 XCP 会话是否已建立。
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// 受保护资源当前是否已解锁。
    pub fn is_unlocked(&self) -> bool {
        self.unlocked
    }

    /// 是否有已发出但尚未提交的解锁种子。
    pub fn has_pending_seed(&self) -> bool {
        self.pending_seed.is_some()
    }

    /// 是否有 DAQ list 正在发送。
    pub fn daq_running(&self) -> bool {
        self.daq.any_running()
    }

    /// 当前保留的 DAQ list 数量。
    pub fn daq_list_count(&self) -> usize {
        self.daq.list_count()
    }

    /// 推进一个 `sim-tick` 事件 tick，返回本 tick 要发的 DTO 与丢弃数。
    ///
    /// `sim-slow` 上的 list 每 5 个基础 tick 按预分频出帧。
    /// 越界的条目整帧丢弃而不是补零：补零会让 master 把 0 当成真值记进曲线，
    /// 比少一帧更难查。
    pub fn on_tick(&mut self) -> TickOutput {
        let response_id = self.config.response_id;
        let plans = self.daq.tick();
        let mut frames = Vec::with_capacity(plans.len());
        let mut dropped = 0;
        for plan in &plans {
            match self.dto_of(plan, response_id) {
                Some(frame) => frames.push(frame),
                None => dropped += 1,
            }
        }
        TickOutput { frames, dropped }
    }

    fn dto_of(&self, plan: &daq::FramePlan, id: CanId) -> Option<CanFrame> {
        let mut data = Vec::with_capacity(1 + plan.entries.len() * 4);
        data.push(plan.pid);
        let memory = self.memory();
        for entry in &plan.entries {
            let start = entry.address as usize;
            let end = start.checked_add(usize::from(entry.size))?;
            data.extend_from_slice(memory.get(start..end)?);
        }
        if self.quirks.pad_dtos() && data.len() < 8 {
            // 怪癖：DTO 补齐到 max_cto，缺的字节按配置填。master 按条目
            // 切载荷，填充落在条目区外，不影响解析。
            data.resize(8, self.quirks.dto_padding());
        }
        CanFrame::new(id, data)
    }

    /// 处理一整帧。byte0 就是命令码——CRO 没有 PID 前缀。
    pub fn handle(&mut self, frame: &[u8]) -> Response {
        match Command::decode(frame) {
            Err(_) => err(ErrorCode::CmdSyntax),
            Ok(command) => self.dispatch(command),
        }
    }

    /// 按配置的确定性场景处理一整帧。
    ///
    /// 未命中故障时与 [`Self::handle`] 等价；命中不回包的故障时返回 `None`。
    /// 总线服务循环使用这个入口，所以同一份场景既可直接驱动状态机，也可在
    /// vcan / UDP 上复现。
    pub fn handle_scenario(&mut self, frame: &[u8]) -> Option<Response> {
        let command = match Command::decode(frame) {
            Ok(command) => command,
            Err(_) => return Some(err(ErrorCode::CmdSyntax)),
        };
        let code = command.code();
        if code != CommandCode::Connect
            && self
                .scenario
                .as_ref()
                .is_some_and(ScenarioRuntime::link_down)
        {
            self.record_scenario_event(code, ScenarioOutcome::Disconnected);
            return None;
        }
        let fault = self
            .scenario
            .as_mut()
            .and_then(|scenario| scenario.next_fault(code));
        if let Some(action) = fault {
            return self.apply_scenario_fault(command, action);
        }
        if code == CommandCode::Connect
            && let Some(scenario) = self.scenario.as_mut()
        {
            scenario.reconnect();
        }
        let response = self.dispatch(command);
        self.record_scenario_response(code, &response);
        Some(response)
    }

    fn apply_scenario_fault(
        &mut self,
        command: Command,
        action: ScenarioFault,
    ) -> Option<Response> {
        let code = command.code();
        match action {
            ScenarioFault::DropResponse => {
                self.record_scenario_event(code, ScenarioOutcome::Dropped);
                None
            }
            ScenarioFault::Disconnect => {
                self.reset_session();
                if let Some(scenario) = self.scenario.as_mut() {
                    scenario.disconnect();
                }
                self.record_scenario_event(code, ScenarioOutcome::Disconnected);
                None
            }
            ScenarioFault::RejectUnlock(error) => {
                self.pending_seed = None;
                self.unlocked = false;
                self.record_scenario_event(code, ScenarioOutcome::Error(error as u8));
                Some(err(error))
            }
            ScenarioFault::PartialWrite { accepted, error } => {
                let response = self.partial_write(&command, accepted, error);
                self.record_scenario_response(code, &response);
                Some(response)
            }
            ScenarioFault::MismatchRead { offset, xor } => {
                let is_read = matches!(
                    &command,
                    Command::Upload { .. } | Command::ShortUpload { .. }
                );
                let mut response = self.dispatch(command);
                if is_read
                    && let Response::Ok { payload } = &mut response
                    && let Some(byte) = payload.get_mut(offset)
                {
                    *byte ^= xor;
                }
                self.record_scenario_response(code, &response);
                Some(response)
            }
        }
    }

    fn partial_write(&mut self, command: &Command, accepted: usize, error: ErrorCode) -> Response {
        let (address, data) = match command {
            Command::Download { data, .. } => {
                if let Err(code) = self.require_unlocked() {
                    return err(code);
                }
                (self.mta, data.as_slice())
            }
            Command::ShortDownload {
                address_extension,
                address,
                data,
                ..
            } => {
                if let Err(code) = self.require_unlocked() {
                    return err(code);
                }
                if *address_extension != 0 {
                    return err(ErrorCode::OutOfRange);
                }
                (*address, data.as_slice())
            }
            _ => return self.dispatch(command.clone()),
        };
        let prefix = &data[..accepted.min(data.len())];
        if self.write_memory(address, prefix) {
            err(error)
        } else {
            err(ErrorCode::OutOfRange)
        }
    }

    fn record_scenario_event(&mut self, command: CommandCode, outcome: ScenarioOutcome) {
        if let Some(scenario) = self.scenario.as_mut() {
            scenario.record(command, outcome);
        }
    }

    fn record_scenario_response(&mut self, command: CommandCode, response: &Response) {
        let outcome = match response {
            Response::Ok { .. } => ScenarioOutcome::Ok,
            Response::Err { code } => ScenarioOutcome::Error(*code),
        };
        self.record_scenario_event(command, outcome);
    }

    /// 按命令分派到各自的处理。圈复杂度等于从站支持的命令条数（当前 26 条），
    /// 与 master 侧的编解码同属刻意保留的协议分派，不再拆分。
    fn dispatch(&mut self, command: Command) -> Response {
        let code = command.code() as u8;
        match command {
            Command::Connect { .. } => {
                self.reset_session();
                self.running = true;
                // 标准 CONNECT 响应布局：resource、commMode、maxCto(byte)、
                // maxDto(LE word)、protocol 版本、transport 版本——PID 加
                // 7 字节参数正好一帧。版本报 major（1, 1），minor 归零。
                ok(
                    code,
                    vec![
                        resource::CAL_PAG | resource::DAQ,
                        0x00,
                        8,
                        8,
                        0x00,
                        0x01,
                        0x01,
                    ],
                )
            }
            Command::Disconnect => {
                self.reset_session();
                ok(code, vec![])
            }
            Command::GetStatus => {
                let session = u8::from(self.running);
                ok(code, vec![session, 0x00, 0x00, 0x00, 0x00, 0x00])
            }
            Command::Synch => ok(code, vec![]),
            Command::GetCommModeInfo => ok(code, vec![0x00, 0x00, 0x00, 0x00, 0x00, 0x01]),
            Command::SetMta {
                address_extension,
                address,
            } => {
                if address_extension != 0 {
                    return err(ErrorCode::OutOfRange);
                }
                self.upload_override = None;
                self.mta = address;
                ok(code, vec![])
            }
            Command::Upload { len } => {
                // 旁路缓冲优先：事件名这类主机内存对象不经模拟内存。
                let data = if let Some(override_data) = self.upload_override.take() {
                    if len as usize <= override_data.len() {
                        let (chunk, rest) = override_data.split_at(len.into());
                        if !rest.is_empty() {
                            self.upload_override = Some(rest.to_vec());
                        }
                        Some(chunk.to_vec())
                    } else {
                        None
                    }
                } else {
                    self.read_memory(self.mta, len)
                };
                let Some(data) = data else {
                    return err(ErrorCode::OutOfRange);
                };
                self.mta = self.mta.saturating_add(len as u32);
                ok(code, data)
            }
            Command::ShortUpload {
                len,
                address_extension,
                address,
            } => {
                if address_extension != 0 {
                    return err(ErrorCode::OutOfRange);
                }
                match self.read_memory(address, len) {
                    Some(data) => ok(code, data),
                    None => err(ErrorCode::OutOfRange),
                }
            }
            Command::Download { len: _, data } => {
                if let Err(error) = self.require_unlocked() {
                    return err(error);
                }
                if !self.write_memory(self.mta, &data) {
                    return err(ErrorCode::OutOfRange);
                }
                self.mta = self.mta.saturating_add(data.len() as u32);
                ok(code, vec![])
            }
            Command::ShortDownload {
                len: _,
                address_extension,
                address,
                data,
            } => {
                if let Err(error) = self.require_unlocked() {
                    return err(error);
                }
                if address_extension != 0 {
                    return err(ErrorCode::OutOfRange);
                }
                if self.write_memory(address, &data) {
                    ok(code, vec![])
                } else {
                    err(ErrorCode::OutOfRange)
                }
            }
            // pyXCP 取 response[2]（PID 与保留位之后），单字节标准响应它读不到第 3 字节。
            // 回显格式是怪癖点：标准带两个保留字节，短响应只回页号（M5-07）。
            Command::GetCalPage { .. } => {
                let response = match self.quirks.page_echo() {
                    openape_cal_core::quirk::PageEcho::Standard => {
                        vec![0x00, 0x00, self.page as u8]
                    }
                    openape_cal_core::quirk::PageEcho::Short => vec![self.page as u8],
                };
                ok(code, response)
            }
            Command::SetCalPage { page, segment, .. } => {
                if segment != 0 || page as usize >= PAGE_COUNT {
                    return err(ErrorCode::PageNotValid);
                }
                self.page = page as usize;
                ok(code, vec![])
            }
            Command::GetDaqProcessorInfo => ok(
                code,
                // properties=预分频与动态 DAQ、最多 4 条 list、最多 2 个事件通道
                vec![0x03, 4, 0x00, daq::EVENT_COUNT as u8, 0x00, 0x00],
            ),
            Command::GetDaqEventInfo { event } => {
                let Some(name) = daq::event_name(event) else {
                    return err(ErrorCode::OutOfRange);
                };
                // 名字不在响应帧里：放进 UPLOAD 旁路缓冲，master 随后
                // UPLOAD 按 name_length 取。
                self.upload_override = Some(name.as_bytes().to_vec());
                // properties=支持 DAQ、该事件最多 4 条 list、周期域暂不支持（全 0）
                ok(code, vec![0x04, 4, name.len() as u8, 0, 0, 0])
            }
            Command::GetDaqResolutionInfo => ok(
                code,
                // 条目粒度 1 字节、最大条目 7 字节；时间戳暂不支持（全 0）
                vec![1, 7, 0, 0, 0, 0],
            ),
            Command::FreeDaq => {
                self.daq.free();
                ok(code, vec![])
            }
            Command::AllocDaq { count } => reply(code, self.daq.alloc_lists(count)),
            Command::AllocOdt {
                daq_list,
                odt_count,
            } => reply(code, self.daq.alloc_odts(daq_list, odt_count)),
            Command::AllocOdtEntry {
                daq_list,
                odt,
                entries,
            } => reply(code, self.daq.alloc_entries(daq_list, odt, entries)),
            Command::SetDaqPtr {
                daq_list,
                odt,
                entry,
            } => reply(code, self.daq.set_ptr(daq_list, odt, entry)),
            Command::WriteDaq {
                bit_offset,
                size,
                address_extension,
                address,
            } => reply(
                code,
                self.daq.write_entry(OdtEntry {
                    bit_offset,
                    size,
                    address_extension,
                    address,
                }),
            ),
            Command::SetDaqListMode {
                mode: _,
                daq_list,
                event,
                prescaler,
                priority: _,
            } => reply(code, self.daq.set_mode(daq_list, event, prescaler)),
            Command::StartStopDaqList { mode, daq_list } => {
                match self.daq.start_stop_list(daq_list, mode == 1) {
                    // 响应唯一带值的地方：该 list 的首个绝对 ODT 编号
                    Ok(first) => ok(code, vec![first, 0x00]),
                    Err(error) => err(error),
                }
            }
            Command::StartStopSynch { mode } => {
                self.daq.start_stop_synch(mode == 1);
                ok(code, vec![])
            }
            Command::ClearDaqList { daq_list } => reply(code, self.daq.clear_list(daq_list)),
            Command::GetSeed { mode, resource } => self.get_seed(code, mode, resource),
            Command::Unlock { len, key } => self.unlock(code, len, &key),
        }
    }

    /// 没配保护算法就不能解锁，所以也不许写。
    fn require_unlocked(&self) -> Result<(), ErrorCode> {
        match (&self.protection, self.unlocked) {
            (Some(_), false) => Err(ErrorCode::AccessLocked),
            _ => Ok(()),
        }
    }

    /// 释放一次会话占用的状态；标定页内存不随会话释放，重连后仍可读。
    fn reset_session(&mut self) {
        self.running = false;
        self.mta = 0;
        self.daq.free();
        self.pending_seed = None;
        self.unlocked = false;
        self.upload_override = None;
    }

    /// 发种子。没结论保护算法时按可选命令缺席处理，不假装成功。
    fn get_seed(&mut self, code: u8, mode: u8, resource: u8) -> Response {
        if self.protection.is_none() {
            return err(ErrorCode::CmdUnknown);
        }
        if mode > 1 || resource.count_ones() != 1 {
            return err(ErrorCode::CmdSyntax);
        }
        if mode == 1 {
            // 种子一次发得完，续接请求没有剩余字节可给。
            return ok(code, vec![0x00]);
        }
        self.seed_counter = self.seed_counter.wrapping_add(1);
        let seed = ExampleSeedKey::seed(self.seed_counter);
        let mut payload = vec![seed.len() as u8];
        payload.extend_from_slice(&seed);
        self.pending_seed = Some(seed.to_vec());
        ok(code, payload)
    }

    /// 验密钥并置解锁位。密钥错就作废这一次的种子，必须重新取——留着它等于
    /// 给了无限次试错机会。
    fn unlock(&mut self, code: u8, len: u8, key: &[u8]) -> Response {
        let Some(algorithm) = self.protection.clone() else {
            return err(ErrorCode::CmdUnknown);
        };
        let Some(seed) = self.pending_seed.take() else {
            return err(ErrorCode::Sequence);
        };
        if len as usize != seed.len() || key != algorithm.key(&seed).as_slice() {
            return err(ErrorCode::AccessLocked);
        }
        self.unlocked = true;
        ok(code, vec![resource::CAL_PAG])
    }

    fn read_memory(&self, address: u32, len: u8) -> Option<Vec<u8>> {
        let start = address as usize;
        let end = start.checked_add(len as usize)?;
        let memory = self.memory();
        (end <= memory.len()).then(|| memory[start..end].to_vec())
    }

    /// 写当前活动页。越界整笔拒绝，不写半截——半截写入会让 master 的写后
    /// 读回对不上，却查不出是哪一半没写进去。
    fn write_memory(&mut self, address: u32, data: &[u8]) -> bool {
        let start = address as usize;
        let Some(end) = start.checked_add(data.len()) else {
            return false;
        };
        let page = &mut self.pages[self.page];
        if end > page.len() {
            return false;
        }
        page[start..end].copy_from_slice(data);
        true
    }
}

fn ok(_code: u8, payload: Vec<u8>) -> Response {
    // 响应不回显命令码，PID 之后直接是数据
    Response::Ok { payload }
}

/// 把状态机的结果翻成响应：成功回空正响应，失败回错误码。
fn reply(code: u8, result: Result<(), ErrorCode>) -> Response {
    match result {
        Ok(()) => ok(code, vec![]),
        Err(error) => err(error),
    }
}

fn err(code: ErrorCode) -> Response {
    Response::Err { code: code as u8 }
}

/// 一个事件 tick 的产出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TickOutput {
    /// 要发到总线上的 DTO。
    pub frames: Vec<CanFrame>,
    /// 因为地址越界被丢掉的帧数。
    pub dropped: usize,
}

/// 空闲时从站多久轮询一次。没有命令不是错误，继续等。
const IDLE_POLL: Duration = Duration::from_millis(200);

/// 在总线上跑从站，直到任务被取消。
pub async fn serve(ecu: SimEcu, bus: Arc<dyn Bus>) -> Result<(), Fault> {
    serve_with_metrics(ecu, bus, Arc::new(Metrics::new())).await
}

/// 同上，但由调用方提供指标收集器——测试要读丢帧数。
pub async fn serve_with_metrics(
    mut ecu: SimEcu,
    bus: Arc<dyn Bus>,
    metrics: Arc<Metrics>,
) -> Result<(), Fault> {
    let config = ecu.config.clone();
    let mut rng = Lcg::new(config.jitter_seed);
    let mut next_tick = tokio::time::Instant::now() + next_delay(&config, &mut rng);

    loop {
        tokio::select! {
            biased;
            received = bus.recv(IDLE_POLL) => {
                let frame = match received {
                    Ok(frame) => frame,
                    // 空闲轮询到期不是错误，接着等
                    Err(openape_bus::BusError::Timeout { .. }) => continue,
                    Err(err) => {
                        let fault = bus_fault(&err);
                        tracing::error!(target: "openape::sim", %fault, "从站收帧失败，退出");
                        return Err(fault);
                    }
                };
                let Some(outbound) = respond(&mut ecu, &config, &frame) else {
                    continue;
                };
                if let Err(err) = bus.send(outbound).await {
                    let fault = bus_fault(&err);
                    tracing::error!(target: "openape::sim", %fault, "从站发响应失败，退出");
                    return Err(fault);
                }
            }
            _ = tokio::time::sleep_until(next_tick) => {
                emit_daq(&mut ecu, &bus, &metrics).await;
                next_tick = tokio::time::Instant::now() + next_delay(&config, &mut rng);
            }
        }
    }
}

/// UDP 端点（M5-12）：XCP-on-Ethernet 的从站侧。
///
/// 命令走同一条 [`SimEcu::handle`] 状态机，DAQ 按同一套节拍出帧——
/// UDP 包里没有 CAN 标识符，命令响应与 DTO 同端口进出。DTO 发给最近
/// 一次命令的来源地址：XCP-on-Ethernet 的常规做法是从站回发到 master
/// 的源端口；还没收到过命令时出的帧没有去处，按丢帧处理。
///
/// 包头模式由调用方声明（[`HeaderMode`]）：对自研 master 用无头，对
/// XCPlite 这类默认带 CTR 头的对端用 `Headered`；头的编解码在
/// `xcp-proto` 一处，两侧共用。
pub async fn serve_udp(
    ecu: SimEcu,
    socket: Arc<tokio::net::UdpSocket>,
    metrics: Arc<Metrics>,
    mode: HeaderMode,
) -> Result<(), Fault> {
    serve_udp_scheduled(ecu, socket, metrics, mode, false).await
}

/// 性能夹具可选固定节拍。以计划时间为基准补发最多 32 拍，避免长期暂停后无限追赶。
pub async fn serve_udp_scheduled(
    mut ecu: SimEcu,
    socket: Arc<tokio::net::UdpSocket>,
    metrics: Arc<Metrics>,
    mode: HeaderMode,
    fixed_rate: bool,
) -> Result<(), Fault> {
    let config = ecu.config.clone();
    let mut rng = Lcg::new(config.jitter_seed);
    let mut next_tick = tokio::time::Instant::now() + next_delay(&config, &mut rng);
    let mut buffer = vec![0u8; 2048];
    let mut peer: Option<std::net::SocketAddr> = None;
    let mut counter: u16 = 0;
    loop {
        tokio::select! {
            biased;
            received = socket.recv_from(&mut buffer) => {
                let (count, source) = received.map_err(|err| {
                    udp_fault(format!("从站收包失败：{err}"))
                })?;
                peer = Some(source);
                let started = std::time::Instant::now();
                let message = mode
                    .unwrap(&buffer[..count])
                    .map_err(udp_fault)?;
                let Some(response) = ecu.handle_scenario(message) else { continue };
                counter = counter.wrapping_add(1);
                let packet = mode.wrap(&response.encode(), counter);
                socket
                    .send_to(&packet, source)
                    .await
                    .map_err(|err| udp_fault(format!("从站发响应失败：{err}")))?;
                // 每个处理过的命令记一次：M9-03.04 的"拒绝路径零设备调用"要一个
                // 可数的设备侧凭据，不能只看"值没变"。
                metrics.record_command_latency(started.elapsed());
            }
            _ = tokio::time::sleep_until(next_tick) => {
                let output = ecu.on_tick();
                if output.dropped > 0 {
                    metrics.record_dropped_frames(output.dropped as u64);
                }
                let Some(target) = peer else {
                    next_tick = tokio::time::Instant::now() + next_delay(&config, &mut rng);
                    metrics.record_dropped_frames(output.frames.len() as u64);
                    continue;
                };
                for frame in output.frames {
                    counter = counter.wrapping_add(1);
                    let packet = mode.wrap(&frame.data, counter);
                    match socket.send_to(&packet, target).await {
                        Ok(_) => metrics.record_daq_frames(1),
                        Err(err) => {
                            metrics.record_dropped_frames(1);
                            tracing::warn!(target: "openape::sim", %err, "DAQ 帧发不出去");
                        }
                    }
                }
                let now = tokio::time::Instant::now();
                let delay = next_delay(&config, &mut rng);
                next_tick = udp_deadline(next_tick, now, delay, fixed_rate);
            }
        }
    }
}

fn udp_deadline(
    planned: tokio::time::Instant,
    now: tokio::time::Instant,
    delay: Duration,
    fixed_rate: bool,
) -> tokio::time::Instant {
    if fixed_rate
        && !delay.is_zero()
        && now.saturating_duration_since(planned) <= delay.saturating_mul(32)
    {
        planned + delay
    } else {
        now + delay
    }
}

fn udp_fault(message: String) -> Fault {
    let code = FaultCode::from_const(Domain::Bus, 5);
    Fault::new(code, Severity::Error, message)
}

/// 发一轮 DAQ。单帧发不出去只计丢帧继续跑——DAQ 少一帧不致命，
/// 命令通道挂了才致命，两者不能同一种处理。
async fn emit_daq(ecu: &mut SimEcu, bus: &Arc<dyn Bus>, metrics: &Metrics) {
    let output = ecu.on_tick();
    if output.dropped > 0 {
        metrics.record_dropped_frames(output.dropped as u64);
        tracing::warn!(target: "openape::sim", dropped = output.dropped, "地址越界，丢掉 DAQ 帧");
    }
    for frame in output.frames {
        match bus.send(frame).await {
            Ok(()) => metrics.record_daq_frames(1),
            Err(err) => {
                metrics.record_dropped_frames(1);
                tracing::warn!(target: "openape::sim", %err, "DAQ 帧发不出去");
            }
        }
    }
}

/// 下一次出帧的间隔：`period ± jitter`。没有抖动时就是固定周期。
fn next_delay(config: &SimEcuConfig, rng: &mut Lcg) -> Duration {
    if config.jitter.is_zero() {
        return config.event_period;
    }
    let span = u64::try_from(config.jitter.as_nanos()).unwrap_or(0) * 2;
    let offset = if span == 0 {
        0
    } else {
        rng.next() % (span + 1)
    };
    config
        .event_period
        .saturating_sub(config.jitter)
        .saturating_add(Duration::from_nanos(offset))
}

/// 线性同余伪随机。只要"抖动可复现"，不需要统计质量。
struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
}

/// 给定一帧，决定要不要回、回什么。不是命令帧就返回 `None`。
///
/// 从站不处理别人的流量，也不该把命令标识符上的 DAQ DTO 当命令——那样会
/// 回环自激。
fn respond(ecu: &mut SimEcu, config: &SimEcuConfig, frame: &CanFrame) -> Option<CanFrame> {
    if frame.id != config.command_id {
        return None;
    }
    if frame.data.is_empty() {
        return None;
    }
    let response = ecu.handle_scenario(&frame.data)?;
    CanFrame::new(config.response_id, response.encode())
}

fn bus_fault(err: &openape_bus::BusError) -> Fault {
    let code = FaultCode::from_const(Domain::Session, 2);
    Fault::new(code, Severity::Error, format!("从站总线出错：{err}"))
        .with_hint("确认通道仍然存在（`probe bus`）")
}

#[cfg(test)]
mod tests {
    use super::*;
    use openape_xcp_proto::{CommandCode, MAX_CTO};

    fn ecu() -> SimEcu {
        SimEcu::new(SimEcuConfig::default_ids())
    }

    fn send(ecu: &mut SimEcu, command: Command) -> Response {
        let frame = command.encode().expect("测试命令都能编码");
        ecu.handle(&frame)
    }

    /// 怪癖注入改变 GET_CAL_PAGE 响应格式（M5-07）。无 vcan 的环境（CI
    /// 一部分机器）也要能跑这一层；总线级的复现在 tests/vcan_quirk.rs。
    #[test]
    fn injected_page_echo_changes_the_response_shape() {
        let mut plain = SimEcu::new(SimEcuConfig::default_ids());
        plain.poke(0x1000, &[0x11, 0x22]);
        let get_cal_page = || Command::GetCalPage {
            mode: 0,
            segment: 0,
        };
        assert_eq!(
            expect_ok(send(&mut plain, get_cal_page()), CommandCode::GetCalPage),
            vec![0x00, 0x00, 0],
            "无怪癖走标准格式"
        );

        let quirky = openape_cal_core::quirk::QuirkConfig::from_toml("page_echo = \"short\"\n")
            .expect("配置合法");
        let mut short = SimEcu::new(SimEcuConfig::default_ids()).with_quirks(quirky);
        assert_eq!(
            expect_ok(send(&mut short, get_cal_page()), CommandCode::GetCalPage),
            vec![0],
            "注入后只回页号"
        );
    }

    /// 期望正响应。`_command` 留作调用处可读性的标签：响应不再回显命令码，
    /// 这里无法校验"这是哪条命令的答复"。
    fn expect_ok(response: Response, _command: CommandCode) -> Vec<u8> {
        match response {
            Response::Ok { payload } => payload,
            other => panic!("期望正响应，实际 {other:?}"),
        }
    }

    #[test]
    fn next_delay_spans_the_whole_jitter_band() {
        let config = SimEcuConfig {
            event_period: Duration::from_millis(20),
            jitter: Duration::from_millis(5),
            jitter_seed: 7,
            ..SimEcuConfig::default_ids()
        };
        let mut rng = Lcg::new(config.jitter_seed);
        let mut low = u128::MAX;
        let mut high = 0u128;
        for _ in 0..64 {
            let delay = next_delay(&config, &mut rng).as_nanos();
            low = low.min(delay);
            high = high.max(delay);
        }
        assert!(
            low >= Duration::from_millis(15).as_nanos(),
            "下界是 period - jitter"
        );
        assert!(
            high > Duration::from_millis(22).as_nanos(),
            "上界要摸到 period + jitter 附近"
        );
        assert!(
            high <= Duration::from_millis(25).as_nanos(),
            "不该越过 period + jitter"
        );
    }

    #[test]
    fn fixed_rate_only_catches_up_within_the_burst_budget() {
        let tick = Duration::from_millis(1);
        let planned = tokio::time::Instant::now();
        let late = planned + tick * 32;
        assert_eq!(udp_deadline(planned, late, tick, true), planned + tick);
        assert_eq!(udp_deadline(planned, late, tick, false), late + tick);
        assert_eq!(
            udp_deadline(planned, late + tick, tick, true),
            late + tick * 2
        );
    }

    #[test]
    fn next_delay_without_jitter_is_constant() {
        let config = SimEcuConfig {
            event_period: Duration::from_millis(12),
            jitter: Duration::ZERO,
            ..SimEcuConfig::default_ids()
        };
        let mut rng = Lcg::new(1);
        for _ in 0..4 {
            assert_eq!(next_delay(&config, &mut rng), Duration::from_millis(12));
        }
    }

    #[test]
    fn daq_capability_reports_match_the_documented_shape() {
        let mut ecu = ecu();
        let processor = expect_ok(
            send(&mut ecu, Command::GetDaqProcessorInfo),
            CommandCode::GetDaqProcessorInfo,
        );
        assert_eq!(processor, vec![0x03, 4, 0x00, 2, 0x00, 0x00]);

        let resolution = expect_ok(
            send(&mut ecu, Command::GetDaqResolutionInfo),
            CommandCode::GetDaqResolutionInfo,
        );
        assert_eq!(
            resolution,
            vec![1, 7, 0, 0, 0, 0],
            "条目粒度 1 字节、上限 7 字节"
        );
    }

    #[test]
    fn daq_events_expose_tick_and_five_times_slow_names() {
        let mut ecu = ecu();
        for (event, expected) in [(0, "sim-tick"), (1, "sim-slow")] {
            let payload = expect_ok(
                send(&mut ecu, Command::GetDaqEventInfo { event }),
                CommandCode::GetDaqEventInfo,
            );
            assert_eq!(
                payload,
                vec![0x04, 4, expected.len() as u8, 0, 0, 0],
                "事件 {event} 的属性与名字长度"
            );
            let name = expect_ok(
                send(&mut ecu, Command::Upload { len: 8 }),
                CommandCode::Upload,
            );
            assert_eq!(name, expected.as_bytes(), "事件 {event} 的名字");
        }

        expect_ok(
            send(&mut ecu, Command::GetDaqEventInfo { event: 1 }),
            CommandCode::GetDaqEventInfo,
        );
        assert_eq!(
            send(&mut ecu, Command::GetDaqEventInfo { event: 2 }),
            err(ErrorCode::OutOfRange),
            "未知事件要拒绝"
        );
        let name = expect_ok(
            send(&mut ecu, Command::Upload { len: 8 }),
            CommandCode::Upload,
        );
        assert_eq!(name, b"sim-slow", "被拒的事件查询不能覆盖已登记的名字缓冲");
    }

    /// 配一条 list：一个 ODT、一个两字节条目，供 DAQ 命令用例复用。
    fn daily_configure(ecu: &mut SimEcu) {
        expect_ok(
            send(ecu, Command::AllocDaq { count: 1 }),
            CommandCode::AllocDaq,
        );
        expect_ok(
            send(
                ecu,
                Command::AllocOdt {
                    daq_list: 0,
                    odt_count: 1,
                },
            ),
            CommandCode::AllocOdt,
        );
        expect_ok(
            send(
                ecu,
                Command::AllocOdtEntry {
                    daq_list: 0,
                    odt: 0,
                    entries: 1,
                },
            ),
            CommandCode::AllocOdtEntry,
        );
        expect_ok(
            send(
                ecu,
                Command::SetDaqPtr {
                    daq_list: 0,
                    odt: 0,
                    entry: 0,
                },
            ),
            CommandCode::SetDaqPtr,
        );
        expect_ok(
            send(
                ecu,
                Command::WriteDaq {
                    bit_offset: 0,
                    size: 2,
                    address_extension: 0,
                    address: 0x1000,
                },
            ),
            CommandCode::WriteDaq,
        );
    }

    fn configure_single_odt(ecu: &mut SimEcu, daq_list: u16, address: u32) {
        expect_ok(
            send(
                ecu,
                Command::AllocOdt {
                    daq_list,
                    odt_count: 1,
                },
            ),
            CommandCode::AllocOdt,
        );
        expect_ok(
            send(
                ecu,
                Command::AllocOdtEntry {
                    daq_list,
                    odt: 0,
                    entries: 1,
                },
            ),
            CommandCode::AllocOdtEntry,
        );
        expect_ok(
            send(
                ecu,
                Command::SetDaqPtr {
                    daq_list,
                    odt: 0,
                    entry: 0,
                },
            ),
            CommandCode::SetDaqPtr,
        );
        expect_ok(
            send(
                ecu,
                Command::WriteDaq {
                    bit_offset: 0,
                    size: 2,
                    address_extension: 0,
                    address,
                },
            ),
            CommandCode::WriteDaq,
        );
    }

    fn set_list_mode(ecu: &mut SimEcu, daq_list: u16, event: u16, prescaler: u8) -> Response {
        send(
            ecu,
            Command::SetDaqListMode {
                mode: 0,
                daq_list,
                event,
                prescaler,
                priority: 0,
            },
        )
    }

    #[test]
    fn invalid_poll_and_address_change_preserve_pending_download_and_daq() {
        let mut ecu = ecu();
        daily_configure(&mut ecu);
        expect_ok(
            send(&mut ecu, Command::StartStopSynch { mode: 1 }),
            CommandCode::StartStopSynch,
        );
        ecu.poke(0x1000, &[1, 2]);
        expect_ok(
            send(
                &mut ecu,
                Command::SetMta {
                    address_extension: 0,
                    address: 0x1000,
                },
            ),
            CommandCode::SetMta,
        );
        for cmd in [
            Command::ShortUpload {
                len: 2,
                address_extension: 1,
                address: 0x1000,
            },
            Command::SetMta {
                address_extension: 1,
                address: 0x2000,
            },
        ] {
            assert_eq!(send(&mut ecu, cmd), err(ErrorCode::OutOfRange));
        }
        assert_eq!(ecu.on_tick().frames[0].data, [0, 1, 2]);
        expect_ok(
            send(
                &mut ecu,
                Command::Download {
                    len: 2,
                    data: vec![3, 4],
                },
            ),
            CommandCode::Download,
        );
        let read = send(
            &mut ecu,
            Command::ShortUpload {
                len: 2,
                address_extension: 0,
                address: 0x1000,
            },
        );
        assert_eq!(expect_ok(read, CommandCode::ShortUpload), [3, 4]);
        assert_eq!(ecu.on_tick().frames[0].data, [0, 3, 4]);
        assert_eq!(ecu.peek(0x2000, 2), [0, 0]);
    }

    #[test]
    fn start_stop_synch_drives_every_list() {
        let mut ecu = ecu();
        daily_configure(&mut ecu);
        expect_ok(
            send(&mut ecu, Command::StartStopSynch { mode: 1 }),
            CommandCode::StartStopSynch,
        );
        assert!(!ecu.on_tick().frames.is_empty(), "同步启动后应出帧");
        expect_ok(
            send(&mut ecu, Command::StartStopSynch { mode: 0 }),
            CommandCode::StartStopSynch,
        );
        assert!(ecu.on_tick().frames.is_empty(), "同步停止后不再出帧");
    }

    #[test]
    fn dual_events_emit_fast_and_slow_lists_on_their_own_cadence() {
        let mut ecu = ecu();
        expect_ok(
            send(&mut ecu, Command::AllocDaq { count: 2 }),
            CommandCode::AllocDaq,
        );
        configure_single_odt(&mut ecu, 0, 0x1000);
        configure_single_odt(&mut ecu, 1, 0x1002);
        ecu.poke(0x1000, &[0x11, 0x22]);
        ecu.poke(0x1002, &[0x33, 0x44]);
        expect_ok(
            set_list_mode(&mut ecu, 0, daq::EVENT_TICK, 1),
            CommandCode::SetDaqListMode,
        );
        expect_ok(
            set_list_mode(&mut ecu, 1, daq::EVENT_SLOW, 1),
            CommandCode::SetDaqListMode,
        );
        expect_ok(
            send(&mut ecu, Command::StartStopSynch { mode: 1 }),
            CommandCode::StartStopSynch,
        );

        let mut fast = Vec::new();
        let mut slow = Vec::new();
        for tick in 1..=10 {
            let output = ecu.on_tick();
            assert_eq!(output.dropped, 0);
            for frame in output.frames {
                match frame.data.first() {
                    Some(&0) => {
                        assert_eq!(frame.data, [0, 0x11, 0x22]);
                        fast.push(tick);
                    }
                    Some(&1) => {
                        assert_eq!(frame.data, [1, 0x33, 0x44]);
                        slow.push(tick);
                    }
                    other => panic!("意外的 DTO 帧：{other:?}"),
                }
            }
        }
        assert_eq!(
            fast,
            (1..=10).collect::<Vec<_>>(),
            "sim-tick 每个基础 tick 出帧"
        );
        assert_eq!(slow, vec![5, 10], "sim-slow 每 5 个基础 tick 出帧");
    }

    #[test]
    fn switching_event_resets_only_the_target_list_counter() {
        let mut ecu = ecu();
        expect_ok(
            send(&mut ecu, Command::AllocDaq { count: 2 }),
            CommandCode::AllocDaq,
        );
        configure_single_odt(&mut ecu, 0, 0x1000);
        configure_single_odt(&mut ecu, 1, 0x1002);
        ecu.poke(0x1000, &[1, 2]);
        ecu.poke(0x1002, &[3, 4]);
        expect_ok(
            set_list_mode(&mut ecu, 0, daq::EVENT_TICK, 2),
            CommandCode::SetDaqListMode,
        );
        expect_ok(
            set_list_mode(&mut ecu, 1, daq::EVENT_TICK, 1),
            CommandCode::SetDaqListMode,
        );
        expect_ok(
            send(&mut ecu, Command::StartStopSynch { mode: 1 }),
            CommandCode::StartStopSynch,
        );
        let first = ecu.on_tick();
        assert_eq!(
            first
                .frames
                .iter()
                .map(|frame| frame.data[0])
                .collect::<Vec<_>>(),
            vec![1],
            "list 0 还在预分频计数，list 1 立即出帧"
        );

        expect_ok(
            set_list_mode(&mut ecu, 0, daq::EVENT_SLOW, 1),
            CommandCode::SetDaqListMode,
        );
        let mut switched = Vec::new();
        for tick in 1..=5 {
            let pids: Vec<u8> = ecu
                .on_tick()
                .frames
                .iter()
                .map(|frame| frame.data[0])
                .collect();
            if pids.contains(&0) {
                switched.push(tick);
            }
            assert!(pids.contains(&1), "无关 list 仍按原节奏出帧");
        }
        assert_eq!(
            switched,
            vec![5],
            "切换后目标 list 从 0 计满 5 个基础 tick 才出帧"
        );
    }

    #[test]
    fn invalid_event_is_rejected_without_disturbing_other_lists() {
        let mut ecu = ecu();
        expect_ok(
            send(&mut ecu, Command::AllocDaq { count: 2 }),
            CommandCode::AllocDaq,
        );
        configure_single_odt(&mut ecu, 0, 0x1000);
        configure_single_odt(&mut ecu, 1, 0x1002);
        ecu.poke(0x1000, &[1, 2]);
        ecu.poke(0x1002, &[3, 4]);
        expect_ok(
            set_list_mode(&mut ecu, 0, daq::EVENT_SLOW, 1),
            CommandCode::SetDaqListMode,
        );
        expect_ok(
            set_list_mode(&mut ecu, 1, daq::EVENT_TICK, 1),
            CommandCode::SetDaqListMode,
        );
        expect_ok(
            send(&mut ecu, Command::StartStopSynch { mode: 1 }),
            CommandCode::StartStopSynch,
        );
        assert_eq!(
            ecu.on_tick()
                .frames
                .iter()
                .map(|frame| frame.data[0])
                .collect::<Vec<_>>(),
            vec![1],
            "首个 tick 只有快 list 出帧"
        );

        assert_eq!(
            set_list_mode(&mut ecu, 0, 9, 7),
            err(ErrorCode::OutOfRange),
            "未知事件要拒绝"
        );
        assert_eq!(
            set_list_mode(&mut ecu, 1, 2, 4),
            err(ErrorCode::OutOfRange),
            "另一条 list 的未知事件同样拒绝"
        );

        let mut fast = Vec::new();
        let mut slow = Vec::new();
        for tick in 2..=5 {
            for frame in ecu.on_tick().frames {
                match frame.data.first() {
                    Some(&0) => slow.push(tick),
                    Some(&1) => fast.push(tick),
                    other => panic!("意外的 DTO 帧：{other:?}"),
                }
            }
        }
        assert_eq!(fast, vec![2, 3, 4, 5], "快 list 不受非法事件影响");
        assert_eq!(slow, vec![5], "慢 list 仍按原节奏出帧");
    }

    #[test]
    fn download_may_fill_the_last_byte_but_not_pass_it() {
        let mut ecu = ecu();
        let last = (MEM_SIZE - 1) as u32;
        expect_ok(
            send(
                &mut ecu,
                Command::SetMta {
                    address_extension: 0,
                    address: last,
                },
            ),
            CommandCode::SetMta,
        );
        expect_ok(
            send(
                &mut ecu,
                Command::Download {
                    len: 1,
                    data: vec![0x5A],
                },
            ),
            CommandCode::Download,
        );
        assert_eq!(ecu.peek(last, 1), &[0x5A], "正好写满末尾要允许");

        expect_ok(
            send(
                &mut ecu,
                Command::SetMta {
                    address_extension: 0,
                    address: last,
                },
            ),
            CommandCode::SetMta,
        );
        let response = send(
            &mut ecu,
            Command::Download {
                len: 2,
                data: vec![0x11, 0x22],
            },
        );
        match response {
            Response::Err { code } => assert_eq!(code, ErrorCode::OutOfRange as u8),
            other => panic!("越过末尾要拒绝，实际 {other:?}"),
        }
    }

    #[test]
    fn short_upload_may_end_exactly_at_the_last_byte() {
        let mut ecu = ecu();
        let payload = expect_ok(
            send(
                &mut ecu,
                Command::ShortUpload {
                    len: 2,
                    address_extension: 0,
                    address: (MEM_SIZE - 2) as u32,
                },
            ),
            CommandCode::ShortUpload,
        );
        assert_eq!(payload.len(), 2, "读到内存末尾正好要允许");
    }

    #[test]
    fn connect_reports_resources_and_frame_limits() {
        let mut ecu = ecu();
        let payload = expect_ok(
            send(&mut ecu, Command::Connect { mode: 0 }),
            CommandCode::Connect,
        );
        assert_eq!(payload[0] & resource::DAQ, resource::DAQ);
        assert_eq!(payload[0] & resource::CAL_PAG, resource::CAL_PAG);
        assert_eq!(payload[2], 8, "maxCto（标准布局单字节）");
        assert_eq!(u16::from_le_bytes([payload[3], payload[4]]), 8, "maxDto");
        assert_eq!(payload.len(), 7, "标准布局共 7 字节参数（含两个版本字节）");
    }

    #[test]
    fn status_reflects_session_state() {
        let mut ecu = ecu();
        assert_eq!(
            expect_ok(send(&mut ecu, Command::GetStatus), CommandCode::GetStatus)[0],
            0
        );
        let _ = send(&mut ecu, Command::Connect { mode: 0 });
        assert_eq!(
            expect_ok(send(&mut ecu, Command::GetStatus), CommandCode::GetStatus)[0],
            1
        );
    }

    #[test]
    fn short_upload_reads_preseeded_memory() {
        let mut ecu = ecu();
        ecu.poke(0x1000, &[0xDE, 0xAD, 0xBE, 0xEF]);
        let payload = expect_ok(
            send(
                &mut ecu,
                Command::ShortUpload {
                    len: 4,
                    address_extension: 0,
                    address: 0x1000,
                },
            ),
            CommandCode::ShortUpload,
        );
        assert_eq!(payload, vec![0xDE, 0xAD, 0xBE, 0xEF]);
    }

    #[test]
    fn upload_advances_the_transfer_address() {
        let mut ecu = ecu();
        ecu.poke(0x1000, &[1, 2, 3, 4, 5, 6, 7, 8]);
        let _ = send(
            &mut ecu,
            Command::SetMta {
                address_extension: 0,
                address: 0x1000,
            },
        );
        let first = expect_ok(
            send(&mut ecu, Command::Upload { len: 6 }),
            CommandCode::Upload,
        );
        let second = expect_ok(
            send(&mut ecu, Command::Upload { len: 2 }),
            CommandCode::Upload,
        );
        assert_eq!([first, second].concat(), vec![1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn download_writes_memory_and_advances() {
        let mut ecu = ecu();
        let _ = send(
            &mut ecu,
            Command::SetMta {
                address_extension: 0,
                address: 0x2000,
            },
        );
        let _ = send(
            &mut ecu,
            Command::Download {
                len: 3,
                data: vec![0xAA, 0xBB, 0xCC],
            },
        );
        assert_eq!(ecu.peek(0x2000, 3), &[0xAA, 0xBB, 0xCC]);
        // 地址已自增到 0x2003。
        let _ = send(
            &mut ecu,
            Command::Download {
                len: 1,
                data: vec![0xDD],
            },
        );
        assert_eq!(ecu.peek(0x2003, 1), &[0xDD]);
    }

    #[test]
    fn out_of_range_read_is_refused_not_truncated() {
        let mut ecu = ecu();
        let response = send(
            &mut ecu,
            Command::ShortUpload {
                len: 4,
                address_extension: 0,
                address: (MEM_SIZE - 2) as u32,
            },
        );
        match response {
            Response::Err { code } => assert_eq!(code, ErrorCode::OutOfRange as u8),
            other => panic!("期望越界错误，实际 {other:?}"),
        }
    }

    #[test]
    fn calibration_page_switch_round_trips_and_rejects_bad_page() {
        let mut ecu = ecu();
        expect_ok(
            send(
                &mut ecu,
                Command::SetCalPage {
                    mode: 0,
                    segment: 0,
                    page: 1,
                },
            ),
            CommandCode::SetCalPage,
        );
        let payload = expect_ok(
            send(
                &mut ecu,
                Command::GetCalPage {
                    mode: 0,
                    segment: 0,
                },
            ),
            CommandCode::GetCalPage,
        );
        assert_eq!(
            payload,
            vec![0x00, 0x00, 1],
            "GET_CAL_PAGE 回 [保留, 保留, 页号]：pyXCP 取 response[2]"
        );

        let response = send(
            &mut ecu,
            Command::SetCalPage {
                mode: 0,
                segment: 0,
                page: 7,
            },
        );
        match response {
            Response::Err { code } => assert_eq!(code, ErrorCode::PageNotValid as u8),
            other => panic!("期望页号错误，实际 {other:?}"),
        }
    }

    #[test]
    fn every_response_fits_in_one_can_frame() {
        // 经典 CAN 一帧 8 字节；从站回超长响应会被总线层拒绝，
        // 现象是 master 一直等到超时。这里把每个命令的响应长度钉住。
        let commands = [
            Command::Connect { mode: 0 },
            Command::Disconnect,
            Command::GetStatus,
            Command::Synch,
            Command::GetCommModeInfo,
            Command::SetMta {
                address_extension: 0,
                address: 0x1000,
            },
            Command::ShortUpload {
                len: 6,
                address_extension: 0,
                address: 0x1000,
            },
            Command::Upload { len: 6 },
            Command::Download {
                len: 5,
                data: vec![0; 5],
            },
            Command::GetCalPage {
                mode: 0,
                segment: 0,
            },
            Command::SetCalPage {
                mode: 0,
                segment: 0,
                page: 1,
            },
        ];
        let mut ecu = ecu();
        ecu.poke(0x1000, &[0; 8]);
        for command in commands {
            let response = send(&mut ecu, command.clone());
            let frame = response.encode();
            assert!(
                frame.len() <= MAX_CTO,
                "{command:?} 的响应 {} 字节，超过一帧上限 {MAX_CTO}",
                frame.len()
            );
        }
    }

    #[test]
    fn short_download_writes_without_moving_the_transfer_address() {
        // 经典 CAN 一帧 8 字节装不下带数据的短写，所以这里手搓加宽帧——从站
        // 按 `len` 取数据，帧有多宽与它无关（CAN FD 上是常态）。
        let mut ecu = ecu();
        let _ = send(
            &mut ecu,
            Command::SetMta {
                address_extension: 0,
                address: 0x3000,
            },
        );
        expect_ok(
            ecu.handle(&[0xED, 2, 0, 0, 0x00, 0x20, 0x00, 0x00, 0x12, 0x34]),
            CommandCode::ShortDownload,
        );
        assert_eq!(ecu.peek(0x2000, 2), &[0x12, 0x34], "写到了短写地址");
        // 传输地址没动：接着 DOWNLOAD 应当落在 0x3000。
        let _ = send(
            &mut ecu,
            Command::Download {
                len: 1,
                data: vec![0x77],
            },
        );
        assert_eq!(ecu.peek(0x3000, 1), &[0x77], "短写不该动 MTA");
    }

    #[test]
    fn short_download_past_the_end_is_refused() {
        let mut ecu = ecu();
        // 地址 0xFFFE + 2 字节正好写满，再加一字节就出界。
        let last_two = [0xED, 2, 0, 0, 0xFE, 0xFF, 0x00, 0x00, 0x11, 0x22];
        expect_ok(ecu.handle(&last_two), CommandCode::ShortDownload);

        let past_end = [0xED, 2, 0, 0, 0xFF, 0xFF, 0x00, 0x00, 0x33, 0x44];
        match ecu.handle(&past_end) {
            Response::Err { code } => assert_eq!(code, ErrorCode::OutOfRange as u8),
            other => panic!("期望越界错误，实际 {other:?}"),
        }
        assert_eq!(ecu.peek((MEM_SIZE - 1) as u32, 1), &[0x22], "越界不写半截");
    }

    #[test]
    fn two_pages_do_not_leak_into_each_other() {
        let mut ecu = ecu();
        ecu.poke(0x1000, &[1, 2]);
        expect_ok(
            send(
                &mut ecu,
                Command::SetCalPage {
                    mode: 0,
                    segment: 0,
                    page: 1,
                },
            ),
            CommandCode::SetCalPage,
        );
        assert_eq!(ecu.peek(0x1000, 2), &[0, 0], "页 1 是另一份内存");

        ecu.poke(0x1000, &[9, 9]);
        expect_ok(
            send(
                &mut ecu,
                Command::SetCalPage {
                    mode: 0,
                    segment: 0,
                    page: 0,
                },
            ),
            CommandCode::SetCalPage,
        );
        assert_eq!(ecu.peek(0x1000, 2), &[1, 2], "切回页 0 不串扰");

        // 经总线的写入同样只落在活动页。
        expect_ok(
            send(
                &mut ecu,
                Command::SetMta {
                    address_extension: 0,
                    address: 0x1000,
                },
            ),
            CommandCode::SetMta,
        );
        expect_ok(
            send(
                &mut ecu,
                Command::Download {
                    len: 1,
                    data: vec![0x55],
                },
            ),
            CommandCode::Download,
        );
        assert_eq!(ecu.peek(0x1000, 1), &[0x55]);
        expect_ok(
            send(
                &mut ecu,
                Command::SetCalPage {
                    mode: 0,
                    segment: 0,
                    page: 1,
                },
            ),
            CommandCode::SetCalPage,
        );
        assert_eq!(ecu.peek(0x1000, 2), &[9, 9], "页 0 的写入不影响页 1");
    }

    /// 带保护的从站。示例算法与主站侧共用，解锁才算通过。
    fn protected_ecu() -> SimEcu {
        SimEcu::new(SimEcuConfig::default_ids()).with_protection(Arc::new(ExampleSeedKey))
    }

    /// 取一次种子并返回它。
    fn take_seed(ecu: &mut SimEcu) -> Vec<u8> {
        let payload = expect_ok(
            send(
                ecu,
                Command::GetSeed {
                    mode: 0,
                    resource: resource::CAL_PAG,
                },
            ),
            CommandCode::GetSeed,
        );
        assert_eq!(
            payload[0] as usize,
            payload.len() - 1,
            "响应首字节是种子长度"
        );
        payload[1..].to_vec()
    }

    fn write_probe(ecu: &mut SimEcu) -> Response {
        send(
            ecu,
            Command::Download {
                len: 2,
                data: vec![1, 2],
            },
        )
    }

    #[test]
    fn writes_are_refused_until_unlocked() {
        let mut ecu = protected_ecu();
        expect_ok(
            send(
                &mut ecu,
                Command::SetMta {
                    address_extension: 0,
                    address: 0x1000,
                },
            ),
            CommandCode::SetMta,
        );
        match write_probe(&mut ecu) {
            Response::Err { code } => assert_eq!(code, ErrorCode::AccessLocked as u8),
            other => panic!("未解锁的写入要被拒，实际 {other:?}"),
        }
        assert_eq!(ecu.peek(0x1000, 2), &[0, 0], "被拒的写入不该落字节");

        let seed = take_seed(&mut ecu);
        let key = ExampleSeedKey.key(&seed);
        let status = expect_ok(
            send(
                &mut ecu,
                Command::Unlock {
                    len: key.len() as u8,
                    key,
                },
            ),
            CommandCode::Unlock,
        );
        assert_eq!(status, vec![resource::CAL_PAG], "解锁后报标定页资源位");

        expect_ok(write_probe(&mut ecu), CommandCode::Download);
        assert_eq!(ecu.peek(0x1000, 2), &[1, 2], "解锁后写入生效");
    }

    #[test]
    fn a_wrong_key_spends_the_seed_and_keeps_the_slave_locked() {
        let mut ecu = protected_ecu();
        let seed = take_seed(&mut ecu);
        let wrong = vec![0u8; seed.len()];
        match send(
            &mut ecu,
            Command::Unlock {
                len: wrong.len() as u8,
                key: wrong,
            },
        ) {
            Response::Err { code } => assert_eq!(code, ErrorCode::AccessLocked as u8),
            other => panic!("错误密钥要被拒，实际 {other:?}"),
        }

        // 种子已作废：随后即便交上正确密钥也只是顺序错误，不能开门。
        let key = ExampleSeedKey.key(&seed);
        match send(
            &mut ecu,
            Command::Unlock {
                len: key.len() as u8,
                key,
            },
        ) {
            Response::Err { code } => assert_eq!(code, ErrorCode::Sequence as u8),
            other => panic!("种子作废后再交密钥属于顺序错误，实际 {other:?}"),
        }

        expect_ok(
            send(
                &mut ecu,
                Command::SetMta {
                    address_extension: 0,
                    address: 0x1000,
                },
            ),
            CommandCode::SetMta,
        );
        match write_probe(&mut ecu) {
            Response::Err { code } => assert_eq!(code, ErrorCode::AccessLocked as u8),
            other => panic!("仍在锁内，写入要被拒，实际 {other:?}"),
        }
    }

    #[test]
    fn protections_without_a_seed_are_reported_as_optional_commands() {
        // 不保护是默认形态：这两条可选命令缺席，而不是假装成功。
        let mut ecu = ecu();
        for response in [
            send(
                &mut ecu,
                Command::GetSeed {
                    mode: 0,
                    resource: resource::CAL_PAG,
                },
            ),
            send(
                &mut ecu,
                Command::Unlock {
                    len: 1,
                    key: vec![0],
                },
            ),
        ] {
            match response {
                Response::Err { code } => assert_eq!(code, ErrorCode::CmdUnknown as u8),
                other => panic!("未启用保护时命令缺席，实际 {other:?}"),
            }
        }
    }

    #[test]
    fn unknown_command_byte_is_a_syntax_error() {
        let mut ecu = ecu();
        match ecu.handle(&[0x01, 0x02, 0x00]) {
            Response::Err { code } => assert_eq!(code, ErrorCode::CmdSyntax as u8),
            other => panic!("期望语法错误，实际 {other:?}"),
        }
    }

    #[test]
    fn disconnect_stops_the_session() {
        let mut ecu = ecu();
        let _ = send(&mut ecu, Command::Connect { mode: 0 });
        let _ = send(&mut ecu, Command::Disconnect);
        assert_eq!(
            expect_ok(send(&mut ecu, Command::GetStatus), CommandCode::GetStatus)[0],
            0
        );
    }

    #[test]
    fn scenario_faults_reach_the_bus_loop() {
        let scenario = SimScenario::new().with_fault(FaultPoint::once(
            CommandCode::Connect,
            0,
            ScenarioFault::DropResponse,
        ));
        let mut ecu = SimEcu::new(SimEcuConfig::default_ids()).with_scenario(scenario);
        let config = ecu.config().clone();
        let frame = CanFrame::new(
            config.command_id,
            Command::Connect { mode: 0 }
                .encode()
                .expect("CONNECT 编码成功"),
        )
        .expect("命令帧不超过 8 字节");

        assert!(
            respond(&mut ecu, &config, &frame).is_none(),
            "场景丢弃的响应不能进入总线"
        );
        assert_eq!(
            ecu.scenario_events(),
            &[ScenarioEvent {
                command: CommandCode::Connect,
                outcome: ScenarioOutcome::Dropped,
            }]
        );
    }
}
