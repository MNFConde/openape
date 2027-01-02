//! 总线观测：把 CAN 帧按 DBC 解成物理值，同时保留原始位。
//!
//! 与 DAQ 通路并列而不是取代它：XCP 的 DAQ 给的是 ECU 内部变量，DBC 给的是
//! 总线上一帧里各信号的位。两者的时间基准与精度都不同，混在一起会让人分不
//! 清"这个值是 ECU 算出来的还是总线上的"。
//!
//! 原始位一定要留着。物理值经过因子与偏移，一旦 DBC 的单位写错，只有原始位
//! 还说得清到底收到了什么。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use openape_bus::{CanFrame, CanId};
use openape_cal_core::{MeasurementId, MeasurementKey};
use openape_format_dbc::{Database, Message};

/// 按报文名与信号名选择要观测的 DBC 信号。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SignalSelector {
    message: String,
    signal: String,
}

impl SignalSelector {
    /// 指定报文名与信号名。
    pub fn new(message: impl Into<String>, signal: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            signal: signal.into(),
        }
    }

    /// 报文名。
    pub fn message(&self) -> &str {
        &self.message
    }

    /// 信号名。
    pub fn signal(&self) -> &str {
        &self.signal
    }
}

/// 绑定表内的本地信号编号。
///
/// 它只在本份 [`DbcBinding`] 内有效，用于把映射结果对应回信号元数据。
/// 跨重启稳定、与 XCP 观测量共用的身份由 [`BoundSignal::measurement_id`]
/// 提供。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BoundSignalId(usize);

impl BoundSignalId {
    /// 绑定表内的序号。
    pub fn get(self) -> usize {
        self.0
    }
}

/// 已绑定到具体 CAN 标识符上的一个 DBC 信号。
#[derive(Debug, Clone, PartialEq)]
pub struct BoundSignal {
    id: BoundSignalId,
    measurement_id: MeasurementId,
    message_id: CanId,
    message_name: String,
    dlc: usize,
    definition: openape_format_dbc::Signal,
}

impl BoundSignal {
    /// 绑定表内的本地编号。
    pub fn id(&self) -> BoundSignalId {
        self.id
    }

    /// 由 `cal-core` 发放的稳定观测量 ID。
    pub fn measurement_id(&self) -> &MeasurementId {
        &self.measurement_id
    }

    /// 运行期匹配用的 CAN 标识符。
    pub fn can_id(&self) -> CanId {
        self.message_id
    }

    /// DBC 报文名。
    pub fn message_name(&self) -> &str {
        &self.message_name
    }

    /// 信号名。
    pub fn signal_name(&self) -> &str {
        self.definition.name()
    }

    /// 报文声明的数据长度。
    pub fn dlc(&self) -> usize {
        self.dlc
    }

    /// 信号所属单位。
    pub fn unit(&self) -> &str {
        self.definition.unit()
    }

    /// 原始 DBC 信号定义。
    pub fn definition(&self) -> &openape_format_dbc::Signal {
        &self.definition
    }
}

/// 一帧映射出的一个绑定信号值。
#[derive(Debug, Clone, PartialEq)]
pub struct MappedSignal {
    signal: Arc<BoundSignal>,
    raw: i64,
    physical: f64,
}

impl MappedSignal {
    /// 对应的绑定信号元数据。
    pub fn signal(&self) -> &BoundSignal {
        &self.signal
    }

    /// 由 `cal-core` 发放的稳定观测量 ID。
    pub fn measurement_id(&self) -> &MeasurementId {
        self.signal.measurement_id()
    }

    /// 绑定表内的本地编号。
    pub fn signal_id(&self) -> BoundSignalId {
        self.signal.id
    }

    /// 符号扩展后的原始位。
    pub fn raw(&self) -> i64 {
        self.raw
    }

    /// 按 DBC 因子与偏移换算出的物理值。
    pub fn physical(&self) -> f64 {
        self.physical
    }

    pub(crate) fn signal_arc(&self) -> Arc<BoundSignal> {
        Arc::clone(&self.signal)
    }
}

/// 绑定解析失败。
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BindingError {
    /// 按报文名找不到定义。
    #[error("DBC 里没有名为 {message} 的报文")]
    UnknownMessage {
        /// 请求的报文名。
        message: String,
    },
    /// 多个报文共用同一名字，不能靠猜。
    #[error("DBC 里有多条名为 {message} 的报文，无法唯一绑定")]
    AmbiguousMessage {
        /// 请求的报文名。
        message: String,
    },
    /// 按信号名找不到定义。
    #[error("报文 {message} 里没有名为 {signal} 的信号")]
    UnknownSignal {
        /// 报文名。
        message: String,
        /// 请求的信号名。
        signal: String,
    },
    /// 同一报文内多个信号共用名字。
    #[error("报文 {message} 里有多条名为 {signal} 的信号，无法唯一绑定")]
    AmbiguousSignal {
        /// 报文名。
        message: String,
        /// 请求的信号名。
        signal: String,
    },
    /// 同一信号被重复选择。
    #[error("信号 {message}.{signal} 被重复绑定")]
    DuplicateSignal {
        /// 报文名。
        message: String,
        /// 信号名。
        signal: String,
    },
    /// DBC id 无法表达成合法 CAN 标识符。
    #[error("报文 {message} 的标识符 {id:#X} 不是合法的 CAN 标识符（扩展帧={extended}）")]
    InvalidIdentifier {
        /// 报文名。
        message: String,
        /// DBC 中去掉扩展标志后的 id。
        id: u32,
        /// 是否扩展帧。
        extended: bool,
    },
}

/// 绑定帧映射失败。
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum MappingError {
    /// 帧比 DBC 声明的报文长度短，不能补零硬解。
    #[error("报文 {message} 需要 {expected} 字节，实际 {actual} 字节")]
    FrameLength {
        /// 报文名。
        message: String,
        /// DBC 声明的长度。
        expected: usize,
        /// 收到的长度。
        actual: usize,
    },
}

/// 一份可执行的 DBC 绑定：名字已解析成 CAN 标识符，信号按选择顺序编号。
#[derive(Debug, Clone)]
pub struct DbcBinding {
    signals: Vec<Arc<BoundSignal>>,
    by_message: BTreeMap<CanId, Vec<Arc<BoundSignal>>>,
}

impl DbcBinding {
    /// 绑定数据库里的全部信号，顺序沿用 DBC 定义顺序。
    pub fn all(database: &Database) -> Result<Self, BindingError> {
        let mut signals = Vec::new();
        for message in database.messages() {
            if message.signals().is_empty() {
                continue;
            }
            let can_id = can_id_for(message)?;
            for definition in message.signals() {
                let id = BoundSignalId(signals.len());
                let measurement_id = measurement_id_for(message, definition.name());
                signals.push(Arc::new(BoundSignal {
                    id,
                    measurement_id,
                    message_id: can_id,
                    message_name: message.name().to_owned(),
                    dlc: message.dlc(),
                    definition: definition.clone(),
                }));
            }
        }
        Ok(Self::from_signals(signals))
    }

    /// 按报文名与信号名选择信号；重复选择同一信号会被拒绝。
    pub fn select(database: &Database, selectors: &[SignalSelector]) -> Result<Self, BindingError> {
        let mut messages_by_name: BTreeMap<&str, Vec<&Message>> = BTreeMap::new();
        for message in database.messages() {
            messages_by_name
                .entry(message.name())
                .or_default()
                .push(message);
        }

        let mut seen = BTreeSet::new();
        let mut signals = Vec::with_capacity(selectors.len());
        for selector in selectors {
            let matches = messages_by_name
                .get(selector.message())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let message = match matches {
                [] => {
                    return Err(BindingError::UnknownMessage {
                        message: selector.message().to_owned(),
                    });
                }
                [message] => *message,
                _ => {
                    return Err(BindingError::AmbiguousMessage {
                        message: selector.message().to_owned(),
                    });
                }
            };

            let mut found = message
                .signals()
                .iter()
                .filter(|signal| signal.name() == selector.signal());
            let Some(definition) = found.next() else {
                return Err(BindingError::UnknownSignal {
                    message: selector.message().to_owned(),
                    signal: selector.signal().to_owned(),
                });
            };
            if found.next().is_some() {
                return Err(BindingError::AmbiguousSignal {
                    message: selector.message().to_owned(),
                    signal: selector.signal().to_owned(),
                });
            }

            let can_id = can_id_for(message)?;
            if !seen.insert((can_id, selector.signal().to_owned())) {
                return Err(BindingError::DuplicateSignal {
                    message: selector.message().to_owned(),
                    signal: selector.signal().to_owned(),
                });
            }
            let id = BoundSignalId(signals.len());
            let measurement_id = measurement_id_for(message, definition.name());
            signals.push(Arc::new(BoundSignal {
                id,
                measurement_id,
                message_id: can_id,
                message_name: message.name().to_owned(),
                dlc: message.dlc(),
                definition: definition.clone(),
            }));
        }
        Ok(Self::from_signals(signals))
    }

    fn from_signals(signals: Vec<Arc<BoundSignal>>) -> Self {
        let mut by_message: BTreeMap<CanId, Vec<Arc<BoundSignal>>> = BTreeMap::new();
        for signal in &signals {
            by_message
                .entry(signal.message_id)
                .or_default()
                .push(Arc::clone(signal));
        }
        Self {
            signals,
            by_message,
        }
    }

    /// 绑定信号总数。
    pub fn len(&self) -> usize {
        self.signals.len()
    }

    /// 是否没有绑定任何信号。
    pub fn is_empty(&self) -> bool {
        self.signals.is_empty()
    }

    /// 按绑定顺序遍历绑定信号。
    pub fn signals(&self) -> impl Iterator<Item = &BoundSignal> {
        self.signals.iter().map(Arc::as_ref)
    }

    /// 按本地编号取绑定信号。
    pub fn signal(&self, id: BoundSignalId) -> Option<&BoundSignal> {
        self.signals.get(id.get()).map(Arc::as_ref)
    }

    /// 把一帧映射成绑定信号值。
    ///
    /// 未绑定该标识符时返回 `Ok(None)`；帧短于该报文的 DBC 长度时返回
    /// [`MappingError::FrameLength`]，不补零也不输出半截值。
    pub fn decode_frame(
        &self,
        frame: &CanFrame,
    ) -> Result<Option<Vec<MappedSignal>>, MappingError> {
        let Some(signals) = self.by_message.get(&frame.id) else {
            return Ok(None);
        };
        let Some(first) = signals.first() else {
            return Ok(None);
        };
        if frame.data.len() < first.dlc {
            return Err(MappingError::FrameLength {
                message: first.message_name.clone(),
                expected: first.dlc,
                actual: frame.data.len(),
            });
        }

        let mapped = signals
            .iter()
            .map(|signal| MappedSignal {
                raw: signal.definition.sign_extended_raw(&frame.data),
                physical: signal.definition.decode(&frame.data),
                signal: Arc::clone(signal),
            })
            .collect();
        Ok(Some(mapped))
    }
}

fn measurement_id_for(message: &Message, signal: &str) -> MeasurementId {
    MeasurementKey::can(message.dbc_id(), signal).id()
}

fn can_id_for(message: &Message) -> Result<CanId, BindingError> {
    if message.is_extended() {
        return CanId::extended(message.id()).ok_or_else(|| BindingError::InvalidIdentifier {
            message: message.name().to_owned(),
            id: message.id(),
            extended: true,
        });
    }
    u16::try_from(message.id())
        .ok()
        .and_then(CanId::standard)
        .ok_or_else(|| BindingError::InvalidIdentifier {
            message: message.name().to_owned(),
            id: message.id(),
            extended: false,
        })
}

/// 一个解出来的信号：原始位与物理值并排。
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedSignal {
    measurement_id: MeasurementId,
    name: String,
    raw: i64,
    physical: f64,
    unit: String,
}

impl DecodedSignal {
    /// 观测量 ID。由 `cal-core` 按报文 ID 与信号名发放，跨重启稳定。
    pub fn measurement_id(&self) -> &MeasurementId {
        &self.measurement_id
    }

    /// 信号名。
    pub fn name(&self) -> &str {
        &self.name
    }

    /// 原始位（已做符号扩展）。DBC 写错单位时，只有它说得清收到了什么。
    pub fn raw(&self) -> i64 {
        self.raw
    }

    /// 物理值。
    pub fn physical(&self) -> f64 {
        self.physical
    }

    /// 单位。空串表示没有单位。
    pub fn unit(&self) -> &str {
        &self.unit
    }
}

/// 一帧解出来的全部信号。
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedFrame {
    message_name: String,
    signals: Vec<DecodedSignal>,
}

impl DecodedFrame {
    /// 报文名。
    pub fn message_name(&self) -> &str {
        &self.message_name
    }

    /// 信号清单。
    pub fn signals(&self) -> &[DecodedSignal] {
        &self.signals
    }
}

/// 按 DBC 观测总线。
#[derive(Debug, Clone)]
pub struct CanObserver {
    database: Database,
}

impl CanObserver {
    /// 用一份 DBC 建观测器。
    pub fn new(database: Database) -> Self {
        Self { database }
    }

    /// 解一帧。DBC 里没有这个 id 时返回 `None`——总线上的报文远多于我们
    /// 关心的那些，未知 id 是常态而不是错误。
    pub fn decode(&self, id: u32, frame: &[u8]) -> Option<DecodedFrame> {
        let message: &Message = self.database.message(id)?;
        let signals = message
            .signals()
            .iter()
            .map(|signal| {
                let measurement_id = MeasurementKey::can(message.dbc_id(), signal.name()).id();
                DecodedSignal {
                    measurement_id,
                    name: signal.name().to_owned(),
                    raw: signal.sign_extended_raw(frame),
                    physical: signal.decode(frame),
                    unit: signal.unit().to_owned(),
                }
            })
            .collect();
        Some(DecodedFrame {
            message_name: message.name().to_owned(),
            signals,
        })
    }

    /// 这份 DBC 描述了多少条报文。
    pub fn message_count(&self) -> usize {
        self.database.messages().count()
    }
}

#[cfg(test)]
mod tests {
    use openape_bus::CanId;
    use openape_format_dbc::load_str;

    use super::*;

    const TEXT: &str = r#"
BO_ 256 EngineData: 8 ECU
 SG_ EngineSpeed : 0|16@1+ (0.25,0) [0|16383.75] "rpm" TESTER
 SG_ CoolantTemp : 16|8@1- (1,-40) [-40|215] "degC" TESTER
BO_ 2147483904 ExtendedData: 8 ECU
 SG_ Value : 0|8@1+ (1,0) [0|255] "" TESTER
"#;

    fn database() -> Database {
        load_str(TEXT).expect("夹具必须能解析")
    }

    #[test]
    fn selected_signals_keep_selector_order_and_decode_both_forms() {
        let binding = DbcBinding::select(
            &database(),
            &[
                SignalSelector::new("EngineData", "CoolantTemp"),
                SignalSelector::new("EngineData", "EngineSpeed"),
            ],
        )
        .expect("信号都在");
        assert_eq!(binding.len(), 2);
        assert_eq!(
            binding
                .signals()
                .map(BoundSignal::signal_name)
                .collect::<Vec<_>>(),
            vec!["CoolantTemp", "EngineSpeed"],
            "映射顺序必须跟选择顺序一致"
        );

        let frame = CanFrame::new(
            CanId::standard(256).expect("合法标准帧"),
            [0x10, 0x27, 0x50, 0, 0, 0, 0, 0],
        )
        .expect("8 字节合法");
        let mapped = binding
            .decode_frame(&frame)
            .expect("帧长够")
            .expect("报文已绑定");
        assert_eq!(mapped.len(), 2);
        assert_eq!(mapped[0].signal_id(), BoundSignalId(0));
        assert_eq!(mapped[0].signal().signal_name(), "CoolantTemp");
        assert_eq!(mapped[0].raw(), 80);
        assert!((mapped[0].physical() - 40.0).abs() < 1e-9);
        assert_eq!(mapped[0].signal().unit(), "degC");

        assert_eq!(mapped[1].signal_id(), BoundSignalId(1));
        assert_eq!(mapped[1].signal().signal_name(), "EngineSpeed");
        assert_eq!(mapped[1].raw(), 0x2710);
        assert!((mapped[1].physical() - 2500.0).abs() < 1e-9);
    }

    #[test]
    fn bindings_carry_rh06_stable_measurement_ids() {
        let database = database();
        let first = DbcBinding::select(
            &database,
            &[SignalSelector::new("EngineData", "EngineSpeed")],
        )
        .expect("信号在");
        let second = DbcBinding::select(
            &database,
            &[SignalSelector::new("EngineData", "EngineSpeed")],
        )
        .expect("同一选择仍可重建");
        assert_eq!(
            first.signals().next().map(BoundSignal::measurement_id),
            second.signals().next().map(BoundSignal::measurement_id)
        );
        assert_eq!(
            first
                .signals()
                .next()
                .expect("有一条绑定")
                .measurement_id()
                .as_str(),
            "can:00000100:EngineSpeed"
        );

        let extended =
            DbcBinding::select(&database, &[SignalSelector::new("ExtendedData", "Value")])
                .expect("扩展帧信号在");
        assert_eq!(
            extended
                .signals()
                .next()
                .expect("有一条绑定")
                .measurement_id()
                .as_str(),
            "can:80000100:Value",
            "测量 ID 必须保留 DBC 位 31 的扩展帧类型"
        );
    }

    #[test]
    fn duplicate_and_missing_selectors_are_refused() {
        let database = database();
        let duplicate = DbcBinding::select(
            &database,
            &[
                SignalSelector::new("EngineData", "EngineSpeed"),
                SignalSelector::new("EngineData", "EngineSpeed"),
            ],
        )
        .expect_err("重复选择不能静默去重");
        assert_eq!(
            duplicate,
            BindingError::DuplicateSignal {
                message: "EngineData".to_owned(),
                signal: "EngineSpeed".to_owned(),
            }
        );

        let missing_message = DbcBinding::select(
            &database,
            &[SignalSelector::new("NoSuchMessage", "EngineSpeed")],
        )
        .expect_err("不存在的报文要拒绝");
        assert!(matches!(
            missing_message,
            BindingError::UnknownMessage { .. }
        ));

        let missing_signal = DbcBinding::select(
            &database,
            &[SignalSelector::new("EngineData", "NoSuchSignal")],
        )
        .expect_err("不存在的信号要拒绝");
        assert!(matches!(missing_signal, BindingError::UnknownSignal { .. }));
    }

    #[test]
    fn extended_messages_bind_to_extended_can_ids() {
        let binding =
            DbcBinding::select(&database(), &[SignalSelector::new("ExtendedData", "Value")])
                .expect("信号在");
        let signal = binding.signals().next().expect("有一条绑定");
        assert_eq!(signal.can_id(), CanId::extended(256).expect("扩展帧合法"));

        let standard = CanFrame::new(
            CanId::standard(256).expect("合法标准帧"),
            [0xAA, 0, 0, 0, 0, 0, 0, 0],
        )
        .expect("8 字节合法");
        assert!(
            binding.decode_frame(&standard).expect("长度够").is_none(),
            "同号标准帧不能误命中扩展帧绑定"
        );

        let extended = CanFrame::new(
            CanId::extended(256).expect("扩展帧合法"),
            [0xAA, 0, 0, 0, 0, 0, 0, 0],
        )
        .expect("8 字节合法");
        let mapped = binding
            .decode_frame(&extended)
            .expect("长度够")
            .expect("扩展帧命中");
        assert_eq!(mapped[0].raw(), 0xAA);
    }

    #[test]
    fn all_binds_every_signal_and_keeps_standard_and_extended_apart() {
        let text = r#"
BO_ 256 Shared: 8 ECU
 SG_ Value : 0|8@1+ (1,0) [0|255] "" TESTER
BO_ 2147483904 Shared: 8 ECU
 SG_ Value : 0|8@1+ (1,0) [0|255] "" TESTER
"#;
        let binding =
            DbcBinding::all(&load_str(text).expect("内联 DBC 可解析")).expect("两种帧类型都能绑定");
        assert_eq!(binding.len(), 2);
        let ids: Vec<&str> = binding
            .signals()
            .map(|signal| signal.measurement_id().as_str())
            .collect();
        assert_eq!(ids, vec!["can:00000100:Value", "can:80000100:Value"]);
    }

    #[test]
    fn short_frames_are_refused_instead_of_zero_padded() {
        let binding = DbcBinding::select(
            &database(),
            &[SignalSelector::new("EngineData", "EngineSpeed")],
        )
        .expect("信号在");
        let frame =
            CanFrame::new(CanId::standard(256).expect("合法"), [0x10, 0x27]).expect("2 字节合法");
        assert_eq!(
            binding.decode_frame(&frame),
            Err(MappingError::FrameLength {
                message: "EngineData".to_owned(),
                expected: 8,
                actual: 2,
            })
        );
    }

    #[test]
    fn invalid_standard_ids_are_refused_when_binding() {
        let database = load_str(
            r#"
BO_ 4096 BadStandard: 8 ECU
 SG_ Value : 0|8@1+ (1,0) [0|255] "" TESTER
"#,
        )
        .expect("语法能读");
        let error = DbcBinding::select(&database, &[SignalSelector::new("BadStandard", "Value")])
            .expect_err("超过 11 位不能当标准帧");
        assert_eq!(
            error,
            BindingError::InvalidIdentifier {
                message: "BadStandard".to_owned(),
                id: 4096,
                extended: false,
            }
        );
    }
}
