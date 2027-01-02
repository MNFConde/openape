//! 脚本换版的固定样例和本机准入预算。采集窗口、实时截止期和 worker 看门狗各自独立。
use super::*;
use std::io::Read;

const BUDGET_FILE: &str = "script-deploy-max-step-us";
const MISSING: &str =
    "脚本换版需在显式 --state-dir 下设置 script-deploy-max-step-us 后重新挂载脚本";
const INVALID: &str =
    "script-deploy-max-step-us 应为普通文件，内容为小于 worker 看门狗的正整数微秒";
const DEMO_US: u64 = 100_000;

/// 仅挂载时读取受控目录，不能在审批后用文件改写预算。缺配置不影响旧版或回退。
pub(super) fn budget(dir: Option<&Path>, demo: bool) -> Result<u64, &'static str> {
    let absent = if demo { Ok(DEMO_US) } else { Err(MISSING) };
    let Some(dir) = dir else { return absent };
    let path = dir.join(BUDGET_FILE);
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return absent,
        Ok(meta) if meta.is_file() && meta.len() <= 32 => {}
        _ => return Err(INVALID),
    }
    let mut value = String::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(33).read_to_string(&mut value))
        .map_err(|_| INVALID)?;
    if value.len() > 32 {
        return Err(INVALID);
    }
    parse_budget(value.trim())
}

fn parse_budget(value: &str) -> Result<u64, &'static str> {
    let us = value.parse::<u64>().map_err(|_| INVALID)?;
    if us == 0 || Duration::from_micros(us) >= WATCHDOG {
        return Err(INVALID);
    }
    Ok(us)
}

/// 固定两档合成输入用于候选准入，不采集现场数据，也不替代实时链路基准。
fn sample(batch_no: u64, epoch: u64, count: u16) -> BatchIn {
    let mut batch = BatchIn::empty(batch_no, 0, epoch, batch_no * 10_000);
    batch.frames.push(RawFrameIn {
        id: 0x127,
        extended: false,
        data: vec![if batch_no == 1 { 1 } else { 2 }, 0x34, 0x12],
    });
    batch.dtos.push(DtoIn {
        odt: 5,
        data: (-2_i16).to_le_bytes().to_vec(),
    });
    batch.signals = (0..count)
        .map(|i| SignalIn {
            key: format!("signal_{i}"),
            raw: i64::from(i),
            physical: f64::from(i) * 0.5 - 40.0,
        })
        .collect();
    batch
}

/// 外部计划只能追加样例、收紧预算；宿主统一重写候选代次和批号。
pub(super) fn plan(
    budget: Result<u64, &'static str>,
    epoch: Option<u64>,
    extra: &WarmupPlan,
) -> Result<WarmupPlan, ScriptError> {
    let limit =
        budget.map_err(|message| ScriptError::new(Phase::Host, Code::LimitsExceeded, message))?;
    if extra.samples.len() > openape_script::host::MAX_WARMUP_SAMPLES - 2 {
        return Err(ScriptError::new(
            Phase::Host,
            Code::LimitsExceeded,
            "追加样例与两档必测样例合计超限",
        ));
    }
    let epoch = epoch.unwrap_or_default();
    let mut samples = vec![sample(1, epoch, 96), sample(2, epoch, 700)];
    samples.extend_from_slice(&extra.samples);
    Ok(WarmupPlan {
        samples,
        max_step_us: Some(limit.min(extra.max_step_us.unwrap_or(limit))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deployment_budget_is_explicit_except_for_demo() {
        assert_eq!(budget(None, false), Err(MISSING));
        assert_eq!(budget(None, true), Ok(DEMO_US));
        for invalid in ["", "0", "-1", "1.5", "2000000", "18446744073709551616"] {
            assert_eq!(parse_budget(invalid), Err(INVALID));
        }
        assert_eq!(parse_budget("3000"), Ok(3000));
    }

    #[test]
    fn only_an_absent_budget_file_permits_the_demo_default() {
        let dir = std::env::temp_dir().join(format!(
            "openape-deployment-budget-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir(&dir).expect("独立预算目录");
        let file = dir.join(BUDGET_FILE);
        assert_eq!(budget(Some(&dir), true), Ok(DEMO_US));
        assert_eq!(budget(Some(&dir), false), Err(MISSING));
        std::fs::write(&file, "3000\n").unwrap();
        assert_eq!(budget(Some(&dir), false), Ok(3000));
        std::fs::write(&file, "0").unwrap();
        assert_eq!(budget(Some(&dir), true), Err(INVALID));
        std::fs::remove_file(&file).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn inline_plan_preserves_mandatory_samples_and_stricter_limit() {
        let mut extra = WarmupPlan {
            samples: vec![BatchIn::empty(3, 1, 7, 30_000)],
            max_step_us: Some(800),
        };
        let result = plan(Ok(900), Some(7), &extra).expect("有效预算");
        assert_eq!(result.max_step_us, Some(800));
        assert_eq!(result.samples.len(), 3);
        assert_eq!(result.samples[0].signals.len(), 96);
        assert_eq!(result.samples[1].signals.len(), 700);
        assert_eq!(result.samples[1].epoch, 7);
        assert_eq!(result.samples[1].dtos[0].data, [0xfe, 0xff]);
        assert_eq!(result.samples[0].frames[0].data[0], 1);
        assert_eq!(result.samples[1].frames[0].data[0], 2);
        assert_eq!(result.samples[2], extra.samples[0]);
        assert_eq!(
            plan(Ok(500), None, &extra).expect("宿主门").max_step_us,
            Some(500)
        );
        extra.samples = vec![BatchIn::empty(1, 1, 7, 0); 15];
        assert!(plan(Ok(500), None, &extra).is_err());
    }
}
