//! 怪癖扩展点（D-06，M5-06）：类 ECU 的行为差异用声明式 TOML 填 trait，
//! 改配置不改代码。
//!
//! 分工：[`QuirkConfig`] 是配置形状（serde 反序列化 + 加载入口），[`Quirks`]
//! 是行为扩展点（trait，规范默认实现在方法里），[`ConfiguredQuirks`] 把
//! 配置填进 trait——master 与从站各自消费同一份差异声明，核心代码不内置
//! 任何具体 ECU 的怪癖。
//!
//! 真机侧用 [`QuirkProfile`] 给同一份声明加 `status` / `source` 元数据，
//! 让人能区分「猜的」和「在目标 ECU 上验过的」；归属与供给规则见
//! [D-29](../../../docs/decisions.md#d-29-真机怪癖档案的归属与只读供给)。
//!
//! MVP 覆盖两个可从 vcan 复现的差异面（M5-07 注入验收）：
//!
//! - **DTO 填充**：实长帧（默认，标准允许）还是补齐到 max_cto，缺的字节
//!   补什么。
//! - **页回显**：GET_CAL_PAGE 响应按标准带保留位，还是只回页号的短响应。
//!
//! 坏配置要给可操作提示：字段名打错在反序列化时就报（`deny_unknown_fields`），
//! 错误文本带位置、原因与期望字段清单，不留"静默忽略拼错的字段"这条路。

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// GET_CAL_PAGE 响应的回显格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PageEcho {
    /// 标准：命令码后带两个保留字节再回页号（`[保留, 保留, 页号]`）。
    #[default]
    Standard,
    /// 短响应：命令码后只回页号。见过真实从站这么发，master 解析按
    /// `response[2]` 取页号会读不到。
    Short,
}

/// 一份怪癖配置。字段全带规范默认——只写与默认不同的差异，配置文件保持
/// 短。未知字段直接拒绝，见模块文档。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuirkConfig {
    /// DTO 补齐到 max_cto（CAN 经典帧 8 字节）。默认 false：按数据实长发帧。
    #[serde(default)]
    pub pad_dtos: bool,
    /// 补齐时填充的字节。默认 0x00；有的从站补 0xFF。只在 `pad_dtos` 为
    /// true 时生效。
    #[serde(default)]
    pub dto_padding: u8,
    /// GET_CAL_PAGE 响应格式。默认 [`PageEcho::Standard`]。
    #[serde(default)]
    pub page_echo: PageEcho,
}

/// 配置加载失败。toml 的错误已带行列号与原因，这里补一句可操作的指引。
#[derive(Debug, Error)]
#[error(
    "怪癖配置解析失败：{source}\n提示：基础字段只有 pad_dtos / dto_padding / page_echo；档案另可带 status（guessed / observed / verified）与 source；page_echo 取 standard 或 short"
)]
pub struct QuirkError {
    #[source]
    source: toml::de::Error,
}

/// 一条怪癖档案的证据状态。
///
/// 缺省是 [`QuirkStatus::Guessed`]：没写证据状态时按最保守的方式处理，
/// 不允许「忘记标」被误读成「已验证」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QuirkStatus {
    /// 推断或试出来的，尚未在目标 ECU 上确认。
    #[default]
    Guessed,
    /// 在目标或参考从站上观察到，但还没有可复现的证据记录。
    Observed,
    /// 已在目标 ECU 上复现，`source` 可指回台架记录、日志或工单。
    Verified,
}

impl QuirkStatus {
    /// 机器可读的稳定标签；用于日志与诊断，不随文案变化。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Guessed => "guessed",
            Self::Observed => "observed",
            Self::Verified => "verified",
        }
    }
}

/// 真机侧的怪癖档案：行为声明加可机读的证据元数据。
///
/// 文件由目标 ECU 的负责人维护，daemon 只读加载，不写回、不自动推断。
/// 字段与 [`QuirkConfig`] 相同（只写与规范不同的项），另加：
///
/// - `status`：`guessed`（缺省）/ `observed` / `verified`，管整份档案。
/// - `source`：可选来源说明，如台架记录编号或日志路径。
///
/// 混合证据不要把整份档案抬成 `verified`；需要时拆成多份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuirkProfile {
    status: QuirkStatus,
    source: Option<String>,
    config: QuirkConfig,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QuirkProfileWire {
    #[serde(default)]
    status: QuirkStatus,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    pad_dtos: bool,
    #[serde(default)]
    dto_padding: u8,
    #[serde(default)]
    page_echo: PageEcho,
}

impl QuirkProfile {
    /// 从 TOML 文本解析。与 [`QuirkConfig::from_toml`] 一样，拼错字段或
    /// 类型不匹配当场报错；没有元数据的旧配置仍可读，状态按 `guessed`。
    pub fn from_toml(text: &str) -> Result<Self, QuirkError> {
        let wire: QuirkProfileWire =
            toml::from_str(text).map_err(|source| QuirkError { source })?;
        let source = wire
            .source
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        Ok(Self {
            status: wire.status,
            source,
            config: QuirkConfig {
                pad_dtos: wire.pad_dtos,
                dto_padding: wire.dto_padding,
                page_echo: wire.page_echo,
            },
        })
    }

    /// 证据状态。
    pub const fn status(&self) -> QuirkStatus {
        self.status
    }

    /// 来源说明；空白文本按未填处理。
    pub fn source(&self) -> Option<&str> {
        self.source.as_deref()
    }

    /// 行为声明。
    pub const fn config(&self) -> &QuirkConfig {
        &self.config
    }

    /// 取出行为声明。
    pub fn into_config(self) -> QuirkConfig {
        self.config
    }

    /// 把档案填进扩展点。
    pub fn quirks(self) -> ConfiguredQuirks {
        self.config.quirks()
    }
}

impl QuirkConfig {
    /// 从 TOML 文本加载。拼错的字段名、类型不匹配都在这里报，配置错误
    /// 不留到运行时才暴露。
    pub fn from_toml(text: &str) -> Result<Self, QuirkError> {
        toml::from_str(text).map_err(|source| QuirkError { source })
    }

    /// 把配置填进扩展点。
    pub fn quirks(self) -> ConfiguredQuirks {
        ConfiguredQuirks(self)
    }
}

/// 怪癖扩展点：消费方按这里的回答决定行为差异，不写 if-ecu 分支。
///
/// 规范默认直接落在方法缺省实现上——没配怪的 ECU 拿到的全是标准行为，
/// 具体怪癖由 [`ConfiguredQuirks`] 用配置覆盖。新差异面 = 加一个带默认
/// 实现的方法 + 配置字段，消费方各自接线。
pub trait Quirks: Send + Sync + std::fmt::Debug {
    /// DTO 是否补齐到 max_cto。默认 false（实长帧）。
    fn pad_dtos(&self) -> bool {
        false
    }

    /// 补齐时用的填充字节。默认 0x00。
    fn dto_padding(&self) -> u8 {
        0x00
    }

    /// GET_CAL_PAGE 的回显格式。默认标准。
    fn page_echo(&self) -> PageEcho {
        PageEcho::Standard
    }
}

/// 配置填好的扩展点。构造只经 [`QuirkConfig::quirks`]，保证 trait 的回答
/// 与配置一一对应。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfiguredQuirks(QuirkConfig);

impl Quirks for ConfiguredQuirks {
    fn pad_dtos(&self) -> bool {
        self.0.pad_dtos
    }

    fn dto_padding(&self) -> u8 {
        self.0.dto_padding
    }

    fn page_echo(&self) -> PageEcho {
        self.0.page_echo
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验收线：类 ECU 差异改配置不改代码——两份 TOML 两种行为，路径里
    /// 没有任何新代码。
    #[test]
    fn config_alone_changes_the_behavior() {
        let standard = QuirkConfig::from_toml("").expect("空配置即全默认").quirks();
        let odd =
            QuirkConfig::from_toml("pad_dtos = true\ndto_padding = 255\npage_echo = \"short\"\n")
                .expect("示例配置必须能加载")
                .quirks();
        let odd: Box<dyn Quirks> = Box::new(odd);

        assert!(!standard.pad_dtos());
        assert_eq!(standard.dto_padding(), 0x00);
        assert_eq!(standard.page_echo(), PageEcho::Standard);

        assert!(odd.pad_dtos());
        assert_eq!(odd.dto_padding(), 0xFF);
        assert_eq!(odd.page_echo(), PageEcho::Short);
    }

    #[test]
    fn partial_config_keeps_defaults_for_the_rest() {
        let quirks = QuirkConfig::from_toml("page_echo = \"short\"\n")
            .expect("只写差异也要能加载")
            .quirks();
        assert!(!quirks.pad_dtos(), "没写的字段保持规范默认");
        assert_eq!(quirks.page_echo(), PageEcho::Short);
    }

    /// 坏配置给可操作提示：拼错的字段名当场报，并指认合法字段。
    #[test]
    fn unknown_field_is_rejected_with_the_field_list() {
        let err = QuirkConfig::from_toml("padding = 255\n").expect_err("拼错字段必须报");
        let text = err.to_string();
        assert!(text.contains("padding"), "错误要复述拼错的字段：{text}");
        assert!(text.contains("dto_padding"), "错误要给出合法字段：{text}");
        assert!(text.contains("提示"), "{text}");
    }

    #[test]
    fn wrong_value_type_reports_location() {
        let err = QuirkConfig::from_toml("dto_padding = \"fast\"\n").expect_err("类型错必须报");
        assert!(err.to_string().contains("dto_padding"), "{err}");
    }

    #[test]
    fn page_echo_round_trips_lowercase() {
        let text = toml::to_string(&QuirkConfig {
            page_echo: PageEcho::Short,
            ..QuirkConfig::default()
        })
        .expect("可序列化");
        let back = QuirkConfig::from_toml(&text).expect("往返后仍可加载");
        assert_eq!(
            back,
            QuirkConfig {
                page_echo: PageEcho::Short,
                ..QuirkConfig::default()
            }
        );
    }

    #[test]
    fn profile_defaults_to_guessed_and_keeps_behavior() {
        let profile = QuirkProfile::from_toml("page_echo = \"short\"\n").expect("旧式配置仍可读");
        assert_eq!(profile.status(), QuirkStatus::Guessed);
        assert_eq!(profile.source(), None);
        assert_eq!(profile.config().page_echo, PageEcho::Short);
        assert_eq!(profile.quirks().page_echo(), PageEcho::Short);
    }

    #[test]
    fn profile_carries_status_and_source() {
        let profile = QuirkProfile::from_toml(
            "status = \"verified\"\nsource = \"  bench-log-42  \"\npad_dtos = true\n",
        )
        .expect("带元数据的档案合法");
        assert_eq!(profile.status(), QuirkStatus::Verified);
        assert_eq!(profile.source(), Some("bench-log-42"));
        assert!(profile.config().pad_dtos);
        assert_eq!(profile.status().label(), "verified");
    }

    #[test]
    fn profile_status_labels_are_stable() {
        assert_eq!(QuirkStatus::Guessed.label(), "guessed");
        assert_eq!(QuirkStatus::Observed.label(), "observed");
        assert_eq!(QuirkStatus::Verified.label(), "verified");
    }

    #[test]
    fn profile_keeps_behavior_after_metadata_is_consumed() {
        let profile = QuirkProfile::from_toml(
            "status = \"observed\"\nsource = \"  \"\npage_echo = \"short\"\n",
        )
        .expect("空白来源不应破坏行为声明");
        assert_eq!(profile.status(), QuirkStatus::Observed);
        assert_eq!(profile.source(), None);

        let config = profile.into_config();
        assert_eq!(config.page_echo, PageEcho::Short);
    }

    #[test]
    fn profile_rejects_unknown_fields_with_the_full_field_list() {
        let err = QuirkProfile::from_toml("status = \"guessed\"\nconfidance = \"high\"\n")
            .expect_err("拼错元数据字段必须报");
        let text = err.to_string();
        assert!(text.contains("confidance"), "{text}");
        assert!(text.contains("status"), "{text}");
        assert!(text.contains("source"), "{text}");
        assert!(text.contains("dto_padding"), "{text}");
    }

    #[test]
    fn profile_rejects_an_unknown_status() {
        let err =
            QuirkProfile::from_toml("status = \"looks-fine\"\n").expect_err("证据状态不能自由发挥");
        let text = err.to_string();
        assert!(text.contains("status"), "{text}");
        assert!(text.contains("guessed"), "{text}");
    }
}
