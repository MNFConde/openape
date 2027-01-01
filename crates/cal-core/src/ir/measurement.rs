//! 观测量的共同身份与编号规则。
//!
//! XCP 观测量来自 A2L/ELF 变量，CAN 信号来自 DBC；两侧的解码与时间基准不同，
//! 但工作台列表和曲线需要同一套 ID 空间。这里只定义身份，不把 CAN 信号塞进
//! [`Variable`]：总线信号没有 ECU 地址、变量树维度等 XCP 语义。
//!
//! ID 只由 `cal-core` 发放，`session` 消费，`proto` 只转述。编号由来源与定位
//! 信息确定性生成，不依赖加载顺序或进程内计数器，因此同一来源在重启后仍是
//! 同一个 ID；新增或删除其他观测量也不会让既有 ID 漂移。
//!
//! [D-29]: ../../docs/decisions.md

use std::collections::BTreeMap;
use std::fmt;

use serde::Serialize;

use crate::ir::{Role, Symbol, Variable};

/// 观测量的来源。同名条目靠来源区分，不靠显示名合并。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum MeasurementSource {
    /// ECU 内部变量，经 XCP DAQ 采集。
    Xcp,
    /// DBC 定义的总线信号。
    Can,
}

/// 观测量的逻辑身份：来源加上足以唯一定位它的信息。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MeasurementKey {
    locator: Locator,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Locator {
    Xcp(Symbol),
    Can { message_id: u32, signal: String },
}

impl MeasurementKey {
    /// 造一个 XCP 观测量身份。变量符号在变量树里唯一，直接作为身份定位。
    pub fn xcp(symbol: Symbol) -> Self {
        Self {
            locator: Locator::Xcp(symbol),
        }
    }

    /// 造一个 CAN 信号身份。
    ///
    /// 信号名必须与报文 ID 一起出现：DBC 允许不同报文定义同名信号，单看名字
    /// 会把两条物理上不同的信号并成一条。信号名按 DBC 原样保留，不做大小写
    /// 折叠或去空白。
    pub fn can(message_id: u32, signal: impl Into<String>) -> Self {
        Self {
            locator: Locator::Can {
                message_id,
                signal: signal.into(),
            },
        }
    }

    /// 来源。
    pub fn source(&self) -> MeasurementSource {
        match &self.locator {
            Locator::Xcp(_) => MeasurementSource::Xcp,
            Locator::Can { .. } => MeasurementSource::Can,
        }
    }

    /// 面向用户的原始名称。XCP 是符号，CAN 是报文内信号名。
    ///
    /// 这个值只用于显示，不参与同名判定；不同来源可以有相同的显示名。
    pub fn display_name(&self) -> &str {
        match &self.locator {
            Locator::Xcp(symbol) => symbol.as_str(),
            Locator::Can { signal, .. } => signal,
        }
    }

    /// 发放稳定 ID。
    ///
    /// 编码保持单射：XCP 全部以 `xcp:` 开头，CAN 以 `can:` 加 8 位报文 ID
    /// 与冒号开头，后接原始信号名。因此来源不同或定位信息不同的两个键不可能
    /// 得到同一个 ID。
    pub fn id(&self) -> MeasurementId {
        let encoded = match &self.locator {
            Locator::Xcp(symbol) => format!("xcp:{}", symbol.as_str()),
            Locator::Can { message_id, signal } => {
                format!("can:{message_id:08x}:{signal}")
            }
        };
        MeasurementId(encoded)
    }
}

/// 不透明的观测量 ID。
///
/// 由 [`MeasurementKey::id`] 或 [`MeasurementCatalog::register`] 发放，外部只
/// 作为键使用，不解析其中的来源与名称。文本形式可安全穿过 JSON 与 proto，
/// 不受 JavaScript 整数精度限制。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct MeasurementId(String);

impl MeasurementId {
    /// 透传用文本形式。客户端应把它当不透明键。
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 从线格式读回一个已经发放过的 ID。
    ///
    /// 只认 [`MeasurementKey::id`] 写出来的两种形态（`xcp:<符号>` 与
    /// `can:<8 位十六进制>:<信号名>`），其余一律 `None`——ID 仍由本 crate
    /// 发放，这里只是把发过的文本读回来（线格式往返与回放要用）。调用方仍应
    /// 把它当不透明键：读得回来不等于认得里面的名字。
    pub fn from_wire(raw: &str) -> Option<Self> {
        if let Some(symbol) = raw.strip_prefix("xcp:") {
            return super::check_name(symbol).then(|| Self(raw.to_owned()));
        }
        let rest = raw.strip_prefix("can:")?;
        let (message, signal) = rest.split_once(':')?;
        let valid_message = message.len() == 8
            && message
                .chars()
                .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase());
        (valid_message && !signal.is_empty()).then(|| Self(raw.to_owned()))
    }
}

impl fmt::Display for MeasurementId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// 观测量身份重复。同一来源的同一位置出现两次时拒绝，不静默覆盖。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateMeasurement {
    id: MeasurementId,
    first: MeasurementKey,
    second: MeasurementKey,
}

impl DuplicateMeasurement {
    /// 冲突的 ID。
    pub fn id(&self) -> &MeasurementId {
        &self.id
    }

    /// 先登记的身份。
    pub fn first(&self) -> &MeasurementKey {
        &self.first
    }

    /// 再次登记的身份。
    pub fn second(&self) -> &MeasurementKey {
        &self.second
    }
}

impl fmt::Display for DuplicateMeasurement {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "观测量 {} 重复：同一 ID 已由 {} 占用，再次登记的是 {}",
            self.id,
            self.first.id(),
            self.second.id()
        )
    }
}

impl std::error::Error for DuplicateMeasurement {}

/// 一份工程里的观测量 ID 目录。
///
/// 目录只负责登记与校验唯一性；ID 本身由键确定性生成，所以登记顺序不影响
/// 结果，也没有进程内计数器可漂移。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MeasurementCatalog {
    entries: BTreeMap<MeasurementId, MeasurementKey>,
}

impl MeasurementCatalog {
    /// 空目录。
    pub fn new() -> Self {
        Self::default()
    }

    /// 登记一个观测量身份并返回它的 ID。
    ///
    /// 同一键再次登记返回 [`DuplicateMeasurement`]；目录保持首次登记的条目
    /// 不变。不同来源的同名条目是两个不同的键，可以并列登记。
    pub fn register(&mut self, key: MeasurementKey) -> Result<MeasurementId, DuplicateMeasurement> {
        let id = key.id();
        if let Some(first) = self.entries.get(&id) {
            return Err(DuplicateMeasurement {
                id,
                first: first.clone(),
                second: key,
            });
        }
        self.entries.insert(id.clone(), key);
        Ok(id)
    }

    /// 按 ID 查身份。
    pub fn get(&self, id: &MeasurementId) -> Option<&MeasurementKey> {
        self.entries.get(id)
    }

    /// 是否登记过这个 ID。
    pub fn contains(&self, id: &MeasurementId) -> bool {
        self.entries.contains_key(id)
    }

    /// 观测量条数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 按 ID 升序遍历全部条目，顺序稳定。
    pub fn iter(&self) -> impl Iterator<Item = (&MeasurementId, &MeasurementKey)> {
        self.entries.iter()
    }
}

impl Variable {
    /// 变量作为观测量时的身份；标定量与尚未指定角色的变量返回 `None`。
    pub fn measurement_key(&self) -> Option<MeasurementKey> {
        (self.role() == Some(Role::Measurement)).then(|| MeasurementKey::xcp(self.symbol().clone()))
    }

    /// 变量作为观测量时的稳定 ID；不适用时返回 `None`。
    pub fn measurement_id(&self) -> Option<MeasurementId> {
        self.measurement_key().map(|key| key.id())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::ElemType;
    use crate::types::Address;

    fn symbol(raw: &str) -> Symbol {
        Symbol::new(raw).expect("测试符号合法")
    }

    fn variable(raw: &str, role: Option<Role>) -> Variable {
        let base = Variable::new(symbol(raw), Address::new(0x2000), ElemType::U16);
        match role {
            Some(role) => base.with_role(role),
            None => base,
        }
    }

    #[test]
    fn same_name_from_xcp_and_can_stays_two_measurements() {
        let xcp = MeasurementKey::xcp(symbol("EngineSpeed"));
        let can = MeasurementKey::can(256, "EngineSpeed");

        assert_eq!(xcp.id().as_str(), "xcp:EngineSpeed");
        assert_eq!(can.id().as_str(), "can:00000100:EngineSpeed");
        assert_ne!(xcp.id(), can.id(), "同名不同来源不能合并");
        assert_eq!(xcp.source(), MeasurementSource::Xcp);
        assert_eq!(can.source(), MeasurementSource::Can);
    }

    #[test]
    fn same_signal_name_in_different_messages_gets_distinct_ids() {
        let first = MeasurementKey::can(256, "EngineSpeed");
        let second = MeasurementKey::can(512, "EngineSpeed");
        assert_ne!(first.id(), second.id());
    }

    #[test]
    fn ids_do_not_depend_on_registration_order_or_unrelated_entries() {
        let xcp = MeasurementKey::xcp(symbol("EngineSpeed"));
        let can = MeasurementKey::can(256, "EngineSpeed");
        let unrelated = MeasurementKey::can(512, "Gear");

        let mut first = MeasurementCatalog::new();
        let xcp_id = first.register(xcp.clone()).expect("首次登记");
        let can_id = first.register(can.clone()).expect("另一来源可并存");

        let mut rebuilt = MeasurementCatalog::new();
        rebuilt.register(unrelated).expect("无关条目");
        let rebuilt_can = rebuilt.register(can.clone()).expect("重启后登记");
        let rebuilt_xcp = rebuilt.register(xcp).expect("重启后登记");

        assert_eq!(rebuilt_xcp, xcp_id);
        assert_eq!(rebuilt_can, can_id);
        assert_eq!(can.id(), can_id);
        assert_eq!(first.len(), 2);
    }

    #[test]
    fn duplicate_key_is_rejected_without_overwriting() {
        let key = MeasurementKey::can(256, "EngineSpeed");
        let mut catalog = MeasurementCatalog::new();
        let id = catalog.register(key.clone()).expect("首次登记");

        let err = catalog
            .register(key.clone())
            .expect_err("同一键重复必须报错");
        assert_eq!(err.id(), &id);
        assert_eq!(err.first(), &key);
        assert_eq!(err.second(), &key);
        assert_eq!(catalog.len(), 1, "拒绝不能覆盖原条目");
    }

    #[test]
    fn only_measurement_role_variables_enter_the_id_space() {
        let measurement = variable("rpm", Some(Role::Measurement));
        let characteristic = variable("kp", Some(Role::Characteristic));
        let roleless = variable("raw", None);

        assert_eq!(
            measurement.measurement_id().map(|id| id.to_string()),
            Some("xcp:rpm".to_owned())
        );
        assert!(characteristic.measurement_id().is_none());
        assert!(roleless.measurement_id().is_none());
    }

    #[test]
    fn ids_serialize_as_text_keys() {
        let id = MeasurementKey::can(256, "EngineSpeed").id();
        let json = serde_json::to_string(&id).expect("可序列化");
        assert_eq!(json, "\"can:00000100:EngineSpeed\"");
    }

    #[test]
    fn wire_form_round_trips_only_what_the_key_encoder_can_emit() {
        for key in [
            MeasurementKey::xcp(symbol("EngineSpeed")),
            MeasurementKey::can(256, "EngineSpeed"),
            MeasurementKey::can(0x1abc_def0, "Torque"),
            MeasurementKey::can(0x8000_0100, "Value"),
        ] {
            let id = key.id();
            assert_eq!(
                MeasurementId::from_wire(id.as_str()).as_ref(),
                Some(&id),
                "{id} 应能读回"
            );
        }
        for bogus in [
            "",
            "EngineSpeed",
            "xcp:",
            "xcp: RPM",
            "xcp:RPM ",
            "can:100:Value",
            "can:0000010:V",
            "can:1ABCDEF0:Torque",
            "can:1abcdeg0:Torque",
            "can:00000100:",
        ] {
            assert!(
                MeasurementId::from_wire(bogus).is_none(),
                "{bogus:?} 不是本 crate 写出来的形态"
            );
        }
    }
}
