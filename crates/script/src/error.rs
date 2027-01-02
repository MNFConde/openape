//! 脚本诊断：阶段、稳定码、源位置、批号、期望与实测、下一步。
//!
//! 这一层是"Rust 级友好诊断"的落点：用户（或用户的 AI）不需要读懂引擎堆栈，
//! 四条固定信息足够定位——**在哪一阶段、什么稳定码、源码哪一行、下一步做什么**。
//!
//! 内部装在一个 `Box` 里：诊断是"出错路径上的大对象"，把它摊在 `Result` 的
//! 每一层会把这个 crate 所有返回值的尺寸都撑大（`clippy::result_large_err`）。

use std::fmt;

use openape_diag::{Domain, Fault, FaultCode, Severity};

use crate::abi::{Code, Phase, SourceLocation};

/// 脚本域的故障序号（`Domain::Session` 域内）。
///
/// 序号集中在这里，和 `session::seq` 同一约定：一个新数字等于上层一个新类别。
pub mod seq {
    /// 装载与编译失败。
    pub const LOAD: u32 = 40;
    /// 运行期脚本错误。
    pub const RUNTIME: u32 = 41;
    /// 工作进程崩溃、不可用或越界。
    pub const WORKER: u32 = 42;
    /// 看门狗超时。
    pub const TIMEOUT: u32 = 43;
    /// 制品缓存损坏或版本不符。
    pub const CACHE: u32 = 44;
    /// 事务意图被拒。
    pub const INTENT: u32 = 45;
}

/// 诊断本体。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Inner {
    phase: Phase,
    code: Code,
    location: Option<SourceLocation>,
    batch_no: Option<u64>,
    message: String,
    expected: Option<String>,
    actual: Option<String>,
    next_step: Option<String>,
}

/// 一条脚本错误。字段私有，构造走 builder，禁止半成品状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptError {
    inner: Box<Inner>,
}

impl ScriptError {
    /// 新建一条错误。`next_step` 缺省按稳定码给。
    pub fn new(phase: Phase, code: Code, message: impl Into<String>) -> Self {
        Self {
            inner: Box::new(Inner {
                phase,
                code,
                location: None,
                batch_no: None,
                message: message.into(),
                expected: None,
                actual: None,
                next_step: None,
            }),
        }
    }

    /// 附上源码位置。
    #[must_use]
    pub fn at(mut self, location: SourceLocation) -> Self {
        self.inner.location = Some(location);
        self
    }

    /// 附上位置（可选，已有的不覆盖）。
    #[must_use]
    pub fn at_opt(mut self, location: Option<SourceLocation>) -> Self {
        if self.inner.location.is_none() {
            self.inner.location = location;
        }
        self
    }

    /// 附上批号。
    #[must_use]
    pub fn batch(mut self, batch_no: u64) -> Self {
        self.inner.batch_no = Some(batch_no);
        self
    }

    /// 附上"期望 / 实测"对照。
    #[must_use]
    pub fn expect(mut self, expected: impl Into<String>, actual: impl Into<String>) -> Self {
        self.inner.expected = Some(expected.into());
        self.inner.actual = Some(actual.into());
        self
    }

    /// 覆盖下一步建议。
    #[must_use]
    pub fn advice(mut self, next: impl Into<String>) -> Self {
        self.inner.next_step = Some(next.into());
        self
    }

    /// 阶段。
    pub fn phase(&self) -> Phase {
        self.inner.phase
    }

    /// 稳定码。
    pub fn code(&self) -> Code {
        self.inner.code
    }

    /// 源码位置。
    pub fn location(&self) -> Option<SourceLocation> {
        self.inner.location
    }

    /// 批号。
    pub fn batch_no(&self) -> Option<u64> {
        self.inner.batch_no
    }

    /// 主文案。
    pub fn message(&self) -> &str {
        &self.inner.message
    }

    /// 期望值。
    pub fn expected(&self) -> Option<&str> {
        self.inner.expected.as_deref()
    }

    /// 实测值。
    pub fn actual(&self) -> Option<&str> {
        self.inner.actual.as_deref()
    }

    /// 下一步建议。
    pub fn next_step(&self) -> &str {
        match &self.inner.next_step {
            Some(text) => text,
            None => self.inner.code.default_next_step(),
        }
    }

    /// 换成另一阶段的同码错误（宿主复核时用）。
    #[must_use]
    pub fn in_phase(mut self, phase: Phase) -> Self {
        self.inner.phase = phase;
        self
    }

    /// 转成 `diag` 故障。域内序号按阶段分配，上下文带稳定码与位置。
    pub fn fault(&self) -> Fault {
        let sequence = match self.inner.code {
            Code::Timeout => seq::TIMEOUT,
            Code::WorkerCrash | Code::WorkerUnavailable => seq::WORKER,
            Code::CacheCorrupt | Code::NotCompiled => seq::CACHE,
            Code::UnauthorizedIntent => seq::INTENT,
            Code::RuntimeError | Code::TypeError | Code::NonFinite | Code::DeadlineMissed => {
                seq::RUNTIME
            }
            _ => seq::LOAD,
        };
        let code = FaultCode::new(Domain::Session, sequence)
            .unwrap_or_else(|| FaultCode::from_const(Domain::Session, seq::LOAD));
        let mut fault = Fault::new(code, Severity::Error, self.inner.message.clone())
            .with_context("phase", self.inner.phase.as_str())
            .with_context("script_code", self.inner.code.as_str())
            .with_hint(self.next_step().to_owned());
        if let Some(location) = self.inner.location {
            fault = fault.with_context("location", location.to_string());
        }
        if let Some(batch) = self.inner.batch_no {
            fault = fault.with_context("batch_no", batch.to_string());
        }
        if let Some(expected) = &self.inner.expected {
            fault = fault.with_context("expected", expected.clone());
        }
        if let Some(actual) = &self.inner.actual {
            fault = fault.with_context("actual", actual.clone());
        }
        fault
    }

    /// 一行 JSON（诊断机读形态，字段固定）。
    pub fn to_json(&self) -> String {
        let location = match self.inner.location {
            Some(l) => format!(
                "{{\"line\":{},\"column\":{},\"length\":{}}}",
                l.line, l.column, l.length
            ),
            None => "null".to_owned(),
        };
        let batch = match self.inner.batch_no {
            Some(n) => n.to_string(),
            None => "null".to_owned(),
        };
        format!(
            concat!(
                "{{\"phase\":\"{}\",\"code\":\"{}\",\"location\":{},\"batch_no\":{},",
                "\"message\":{},\"expected\":{},\"actual\":{},\"next_step\":{}}}"
            ),
            self.inner.phase.as_str(),
            self.inner.code.as_str(),
            location,
            batch,
            json_string(&self.inner.message),
            json_optional(self.inner.expected.as_deref()),
            json_optional(self.inner.actual.as_deref()),
            json_string(self.next_step()),
        )
    }
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "[{}] {}",
            self.inner.phase.as_str(),
            self.inner.code.as_str()
        )?;
        if let Some(location) = self.inner.location {
            write!(f, " @{location}")?;
        }
        if let Some(batch) = self.inner.batch_no {
            write!(f, " 批#{batch}")?;
        }
        write!(f, "：{}", self.inner.message)?;
        if let (Some(expected), Some(actual)) = (&self.inner.expected, &self.inner.actual) {
            write!(f, "（期望 {}，实测 {}）", expected, actual)?;
        }
        write!(f, "。下一步：{}", self.next_step())
    }
}

impl std::error::Error for ScriptError {}

/// 找 `function init(` 与 `function step(` 的定义行（1 起）。找不到记 0。
///
/// 步内校验类错误（输出类型不对、非有限值、状态类型不对）与宿主门拒收的意图
/// 是宿主在**读返回值/复核意图**时发现的，Lua 那边没报错、没有真实列号。这时
/// 给的就是入口函数定义行，列号记 0——**不编造行号**，只给出"哪个入口、从第几行
/// 开始"这个真实信息。
pub(crate) fn entry_lines(source: &str) -> (u32, u32) {
    let mut init = 0u32;
    let mut step = 0u32;
    for (index, line) in source.lines().enumerate() {
        let signature = line
            .split_once('(')
            .map_or(line, |(signature, _)| signature);
        let mut words = signature.split_whitespace();
        if words.next() != Some("function") {
            continue;
        }
        let name = words.next();
        if words.next().is_some() {
            continue;
        }
        let number = index as u32 + 1;
        if init == 0 && name == Some("init") {
            init = number;
        }
        if step == 0 && name == Some("step") {
            step = number;
        }
    }
    (init, step)
}

/// JSON 字符串转义。
pub(crate) fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 可选 JSON 字符串。
pub(crate) fn json_optional(text: Option<&str>) -> String {
    match text {
        Some(text) => json_string(text),
        None => "null".to_owned(),
    }
}

#[cfg(test)]
mod location_tests {
    use super::entry_lines;

    #[test]
    fn unrelated_lines_do_not_supply_missing_entries() {
        assert_eq!(entry_lines("-- header\nfunction init() end"), (2, 0));
        assert_eq!(entry_lines("-- header\nfunction step() end"), (0, 2));
    }

    #[test]
    fn helper_names_are_not_script_entry_points() {
        let source = "function initializer() end\nfunction step_size() end\n  function init () end\nfunction step() end";
        assert_eq!(entry_lines(source), (3, 4));
    }
}
