//! 冻结和重开都使用同一套字段顺序、单位和校验。表单只提供参数，不能提供授权。
use super::{Error, Range, ScriptPin, Template};

/// 主通道面板的字段，顺序与模板的双向转换一致。
pub const FIELD_LABELS: [&str; 12] = [
    "观测量",
    "触发下限",
    "触发上限",
    "稳定 ms",
    "超时 ms",
    "样本数",
    "标量",
    "预期值",
    "目标值",
    "批准 ms",
    "均值下限",
    "均值上限",
];

impl Template {
    /// 不能精确表示的时间或非主通道模板不自动映射到本机流程表单。
    pub fn form_values(&self) -> Result<[String; FIELD_LABELS.len()], Error> {
        self.check_form()?;
        Ok(self.fields())
    }

    /// 使用内置主通道模板首次填表，不读取任何上次保存的状态。
    pub fn rpm_form(project: String) -> (Self, [String; FIELD_LABELS.len()]) {
        let template = Self::rpm(project);
        let fields = template.fields();
        (template, fields)
    }

    fn check_form(&self) -> Result<(), Error> {
        self.validate()?;
        if self.channel != "primary" || !self.stable_us.is_multiple_of(1000) {
            return Err(Error::Template);
        }
        Ok(())
    }

    fn fields(&self) -> [String; FIELD_LABELS.len()] {
        [
            self.signal.clone(),
            self.trigger.low.to_string(),
            self.trigger.high.to_string(),
            (self.stable_us / 1000).to_string(),
            self.timeout_ms.to_string(),
            self.samples.to_string(),
            self.symbol.clone(),
            self.expected.to_string(),
            self.target.to_string(),
            self.approval_ms.to_string(),
            self.acceptance.low.to_string(),
            self.acceptance.high.to_string(),
        ]
    }

    /// 本次工程摘要和已核对的输入来自当前工作台。上次缓存的脚本标识不授予本次使用权。
    pub fn edited(
        &self,
        project: String,
        fields: [String; FIELD_LABELS.len()],
        input: Option<ScriptPin>,
    ) -> Result<Self, Error> {
        self.check_form()?;
        let mut t = self.clone();
        let text = |i: usize| fields[i].trim();
        macro_rules! value {
            ($i:expr) => {
                text($i).parse().map_err(|_| Error::Template)?
            };
        }
        t.signal = text(0).to_owned();
        t.script = input;
        t.trigger = Range {
            low: value!(1),
            high: value!(2),
        };
        t.stable_us = text(3)
            .parse::<u64>()
            .ok()
            .and_then(|v| v.checked_mul(1000))
            .ok_or(Error::Template)?;
        t.timeout_ms = value!(4);
        t.samples = value!(5);
        t.symbol = text(6).to_owned();
        t.expected = value!(7);
        t.target = value!(8);
        t.approval_ms = value!(9);
        t.acceptance = Range {
            low: value!(10),
            high: value!(11),
        };
        // 工程摘要另行绑定；同一模板跨工程复用时，只有参数变化才递增模板修订。
        if &t != self || t.parameter_bits() != self.parameter_bits() {
            t.revision = t.revision.checked_add(1).ok_or(Error::Template)?;
        }
        t.project_version = project;
        t.validate()?;
        Ok(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reopening_and_editing_keep_the_visible_units_and_bind_the_current_project() {
        let mut t = Template::rpm("first".into());
        t.revision = 9;
        t.id = "load-4".into();
        t.max_gap_us = 234567;
        t.target = f64::from_bits(0x4054_a9d9_42fc_45b5);
        t.stable_us = 77000;
        let mut fields = t.form_values().unwrap();
        assert_eq!(fields[3], "77");
        let fresh = t.edited("second".into(), fields.clone(), None).unwrap();
        assert_eq!(fresh.project_version, "second");
        assert_ne!(fresh.fingerprint().unwrap(), t.fingerprint().unwrap());
        t.project_version = "second".into();
        assert_eq!(fresh, t);
        fields[3] = "66".into();
        let changed = t.edited("second".into(), fields.clone(), None).unwrap();
        assert_eq!((changed.stable_us, changed.revision), (66000, 10));
        assert_eq!(changed.form_values().unwrap(), fields);
        t.revision = u32::MAX;
        assert!(t.edited("second".into(), fields.clone(), None).is_err());
        t.revision = 1;
        fields[3] = u64::MAX.to_string();
        assert!(t.edited("second".into(), fields, None).is_err());
        t.stable_us += 1;
        assert!(t.form_values().is_err());
        t.stable_us -= 1;
        t.channel = "secondary".into();
        assert!(t.form_values().is_err());
    }
}
