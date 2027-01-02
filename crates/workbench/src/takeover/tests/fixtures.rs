use super::*;
use crate::identity::Kind;

pub(super) fn generation() -> Generation {
    Generation {
        instance: 1,
        epoch: 1,
        revision: 1,
    }
}

pub(super) fn key(object: &str) -> DataKey {
    DataKey {
        project: "p".into(),
        source: "ecu".into(),
        channel: "A".into(),
        kind: Kind::Calibration,
        object: object.into(),
    }
}

pub(super) fn human() -> Actor {
    Actor::human("ui")
}

pub(super) fn ai() -> Actor {
    Actor::ai("mcp")
}

pub(super) fn write_intent(operation: u64, task: u64, object: &str) -> Intent {
    Intent {
        task: TaskId::new(task),
        operation: OperationId::new(operation),
        capability: "calibration.write".into(),
        actor: ai(),
        class: OperationClass::Write,
        channel: "A".into(),
        summary: format!("{object} 1.5 → 2.5"),
        parameters: vec![Parameter::new("value", "2.5")],
        targets: vec![Target::write(key(object), "1.5", "2.5")],
        binding: Binding::new(generation(), "human:ui"),
        steps: vec![
            Step::new("选择", StepKind::Local),
            Step::new("写入", StepKind::Write),
            Step::new("读回", StepKind::Read),
            Step::new("审计", StepKind::Local),
        ],
    }
}

pub(super) fn query_intent(operation: u64, task: u64) -> Intent {
    Intent {
        task: TaskId::new(task),
        operation: OperationId::new(operation),
        capability: "calibration.read".into(),
        actor: ai(),
        class: OperationClass::Query,
        channel: "A".into(),
        summary: "读取 rpm".into(),
        parameters: vec![],
        targets: vec![Target::query(key("rpm"))],
        binding: Binding::new(generation(), ""),
        steps: vec![
            Step::new("选择", StepKind::Local),
            Step::new("读取", StepKind::Read),
        ],
    }
}

pub(super) fn human_query(operation: u64, task: u64) -> Intent {
    let mut intent = query_intent(operation, task);
    intent.actor = human();
    intent
}

pub(super) fn gated_query(operation: u64, task: u64) -> Intent {
    let mut intent = query_intent(operation, task);
    intent.class = OperationClass::Gated;
    intent
}

pub(super) fn ready() -> Safety {
    let mut safety = Safety::new();
    safety.connect(1);
    safety.resync(0, 2).expect("同步");
    safety.authorize_ai(&human(), 3).expect("授权");
    safety
}

pub(super) fn observed(seq: u64, task: u64, operation: u64, kind: ObservedKind) -> ObservedEvent {
    ObservedEvent {
        seq,
        at_ms: 100 + seq,
        task: TaskId::new(task),
        operation: OperationId::new(operation),
        actor: ai(),
        capability: "calibration.write".into(),
        channel: "A".into(),
        summary: "kp 1.5 → 2.5".into(),
        targets: vec![Target::write(key("kp"), "1.5", "2.5")],
        progress: None,
        kind,
    }
}
