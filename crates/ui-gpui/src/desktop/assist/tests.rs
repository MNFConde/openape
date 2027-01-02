use super::{
    Actor, BindingApprovalSnapshot, Link, OperationId, Panel, assist_intent,
    binding_preview_is_approved, human,
};
use openape_desktop_source::portable::ExportPurpose;
use openape_desktop_source::project::{BindingPreview, DeviceRemap, LocalCatalog};
use openape_workbench::takeover::{
    Block, Delivery, ObservedEvent, ObservedKind, OperationClass, StepKind, TaskId,
};

fn observed(seq: u64) -> ObservedEvent {
    ObservedEvent {
        seq,
        at_ms: 100 + seq,
        task: TaskId::new(1),
        operation: OperationId::new(1),
        actor: Actor::ai("mcp"),
        capability: "session.status".into(),
        channel: "主通道".into(),
        summary: "查询状态".into(),
        targets: Vec::new(),
        progress: None,
        kind: ObservedKind::Intent,
    }
}

#[test]
fn approval_identity_and_values_are_independent_of_display_text() {
    let intent = assist_intent(
        7,
        "calibration.scalar_write",
        false,
        "任意展示文案".into(),
        Vec::new(),
        Some(("cal_kp", 1.5, 2.5)),
    );
    let target = &intent.targets[0];
    assert_eq!(target.key.object, "cal_kp");
    assert_eq!(target.before.as_deref(), Some("1.5"));
    assert_eq!(target.after.as_deref(), Some("2.5"));
}

fn binding_snapshot(remap: DeviceRemap, digest: &str) -> BindingApprovalSnapshot {
    BindingApprovalSnapshot {
        package: std::path::PathBuf::from("/private/binding-preview.openape"),
        remap,
        local: LocalCatalog::default(),
        preview: BindingPreview {
            purpose: ExportPurpose::SignalProfile,
            format_version: 1,
            package_digest: digest.to_owned(),
            report: Default::default(),
        },
    }
}

#[test]
fn binding_preview_approval_checks_request_and_current_snapshot() {
    let requested = DeviceRemap::parse("旧通道=本地采集", "").expect("映射");
    let approved = binding_snapshot(requested.clone(), "a");
    assert!(binding_preview_is_approved(
        &approved,
        Some(&approved),
        Some(&requested)
    ));

    let changed_request = DeviceRemap::parse("旧通道=另一通道", "").expect("映射");
    assert!(!binding_preview_is_approved(
        &approved,
        Some(&approved),
        Some(&changed_request)
    ));

    let changed_snapshot = binding_snapshot(requested.clone(), "b");
    assert!(!binding_preview_is_approved(
        &approved,
        Some(&changed_snapshot),
        Some(&requested)
    ));
    assert!(!binding_preview_is_approved(
        &approved,
        None,
        Some(&requested)
    ));
}

#[test]
fn binding_preview_intent_is_local_and_gated() {
    let intent = assist_intent(
        11,
        "project.binding_preview",
        false,
        "共享只读绑定预览".into(),
        Vec::new(),
        None,
    );
    assert_eq!(intent.class, OperationClass::Gated);
    assert!(intent.targets.is_empty());
    assert_eq!(intent.steps.len(), 1);
    assert_eq!(intent.steps[0].kind, StepKind::Local);
    assert!(intent.steps[0].label.contains("绑定预览"));
}

#[test]
fn page_comparison_requires_approval_and_tracks_device_change() {
    let intent = assist_intent(
        1,
        "calibration.page_diff",
        false,
        "页比较".into(),
        vec![],
        None,
    );
    assert_eq!(intent.class, OperationClass::Gated);
    assert_eq!(intent.steps[0].kind, StepKind::PageSwitch);
}

#[test]
fn analysis_intent_is_local_and_gated() {
    let intent = assist_intent(
        9,
        "replay.analysis",
        false,
        "读取当前回放的离线分析摘要".into(),
        Vec::new(),
        None,
    );
    assert_eq!(intent.class, OperationClass::Gated);
    assert!(intent.targets.is_empty());
    assert_eq!(intent.steps.len(), 1);
    assert_eq!(intent.steps[0].kind, StepKind::Local);
    assert!(intent.steps[0].label.contains("离线分析"));
}

#[test]
fn history_page_stays_on_audit_sequence_during_new_observations() {
    let mut panel = Panel::default();
    panel.sync(10).expect("连接");
    for seq in 1..=12 {
        assert_eq!(panel.safety.observe(observed(seq)), Delivery::Accepted);
    }
    assert_eq!(panel.history_page().len(), 8);
    panel.history_cursor = Some(panel.history_page()[0].seq - 1);
    let snapshot = panel.history_page().to_vec();
    assert!(!snapshot.is_empty());
    assert_eq!(panel.safety.observe(observed(13)), Delivery::Accepted);
    assert_eq!(panel.history_page(), snapshot);
    panel.history_cursor = None;
    assert_eq!(panel.history_page().last(), panel.safety.audit().last());
    assert!(!panel.safety.ai_authorized());
}

#[test]
fn sync_uses_local_snapshot_without_automatic_authorization() {
    let mut panel = Panel::default();
    panel.sync(10).expect("连接并同步");
    assert_eq!(panel.safety.link(), Link::Connected);
    assert!(panel.safety.synced());
    assert_eq!(panel.safety.last_seq(), None);
    assert_eq!(panel.safety.block(), Some(Block::NotAuthorized));
    assert!(!panel.safety.ai_authorized());

    panel.safety.takeover(&human(), 11).expect("人工接管");
    panel.safety.disconnect(12);
    panel.sync(13).expect("重连并重同步");
    assert_eq!(panel.safety.block(), Some(Block::TakenOver));
    assert!(!panel.safety.ai_authorized());

    panel.safety.authorize_ai(&human(), 14).expect("人工授权");
    assert!(panel.safety.ai_allowed());
    panel.sync(15).expect("已同步连接保持");
    assert!(panel.safety.ai_allowed());
}

#[test]
fn sync_rejects_own_snapshot_after_observed_gap() {
    let mut panel = Panel::default();
    panel.sync(10).expect("连接并同步");
    assert!(matches!(
        panel.safety.observe(observed(2)),
        Delivery::Gap {
            expected: 1,
            got: 2
        }
    ));
    let error = panel.sync(11).expect_err("缺口不得由自身快照解除");
    assert!(error.contains("需要同步快照与历史"), "{error}");
    assert!(!panel.safety.synced());
    assert_eq!(panel.safety.block(), Some(Block::EventGap));
}

#[test]
fn sync_rejects_own_snapshot_while_operation_is_unresolved() {
    let mut panel = Panel::default();
    panel.sync(10).expect("连接并同步");
    panel.safety.authorize_ai(&human(), 11).expect("人工授权");
    panel
        .safety
        .propose(
            assist_intent(
                1,
                "calibration.scalar_write",
                false,
                "cal_kp 1.5 → 2.5".into(),
                Vec::new(),
                Some(("cal_kp", 1.5, 2.5)),
            ),
            12,
        )
        .expect("提交操作");
    panel
        .safety
        .confirm(&human(), OperationId::new(1), 13)
        .expect("人工确认");
    panel
        .safety
        .begin_step(OperationId::new(1), 14)
        .expect("开始写入");
    assert!(panel.review_scope(Some(1)).is_none());
    panel.safety.disconnect(15);
    assert!(!panel.workflow_clear());
    let error = panel.sync(16).expect_err("未核对状态不得由自身快照解除");
    assert!(error.contains("必须先核对"), "{error}");
    assert!(!panel.safety.synced());
    assert_eq!(panel.safety.unresolved_current(), Some(OperationId::new(1)));
    panel.generation = 1;
    assert!(
        panel.review_scope(Some(1)).is_none(),
        "标量写不能借流程签收"
    );
    panel.safety.emergency_stop(&human(), 17).unwrap();
    assert!(!panel.can_reset());
    assert!(panel.safety.reset_manual(&human(), 18).is_err());
}

fn descriptor_snapshot(bytes: &[u8]) -> super::DescriptorApprovalSnapshot {
    use openape_desktop_source::descriptor::{DescriptorFile, DescriptorProbeInput};
    use openape_desktop_source::portable::DependencyKind;
    let file = DescriptorFile::new(DependencyKind::A2l, bytes.to_vec()).expect("描述文件");
    let input = DescriptorProbeInput::new(vec![file]).expect("快照");
    super::DescriptorApprovalSnapshot {
        config: "schema_version = 2".into(),
        base_dir: std::path::PathBuf::from("/private/selected-project"),
        input: std::sync::Arc::new(input),
    }
}

#[test]
fn descriptor_probe_approval_checks_current_snapshot() {
    let approved = descriptor_snapshot(b"ASAP2_VERSION 1 0\n");
    assert!(super::descriptor_probe_is_approved(
        &approved,
        Some(&approved)
    ));

    let recaptured = descriptor_snapshot(b"ASAP2_VERSION 1 0\n");
    assert!(!super::descriptor_probe_is_approved(
        &approved,
        Some(&recaptured)
    ));

    let changed = descriptor_snapshot(b"ASAP2_VERSION 1 1\n");
    assert!(!super::descriptor_probe_is_approved(
        &approved,
        Some(&changed)
    ));
    assert!(!super::descriptor_probe_is_approved(&approved, None));
}

#[test]
fn project_descriptor_probe_intent_is_local_and_gated() {
    let intent = assist_intent(
        12,
        "project.descriptor_probe",
        false,
        "探测已选描述文件内存快照".into(),
        Vec::new(),
        None,
    );
    assert_eq!(intent.class, OperationClass::Gated);
    assert!(intent.targets.is_empty());
    assert_eq!(intent.steps.len(), 1);
    assert_eq!(intent.steps[0].kind, StepKind::Local);
    assert!(intent.steps[0].label.contains("描述文件"));
}

#[test]
fn workbench_layout_export_intent_is_local_and_gated() {
    let intent = assist_intent(
        13,
        "workbench.layout_export",
        false,
        "共享布局导出脱敏预览".into(),
        Vec::new(),
        None,
    );
    assert_eq!(intent.class, OperationClass::Gated);
    assert!(intent.targets.is_empty());
    assert_eq!(intent.steps.len(), 1);
    assert_eq!(intent.steps[0].kind, StepKind::Local);
    assert!(intent.steps[0].label.contains("布局导出"));
}

#[test]
fn local_workflow_does_not_need_ai_but_respects_emergency_latch() {
    let mut panel = Panel::default();
    assert!(panel.workflow_clear());
    panel.sync(10).expect("同步");
    panel.safety.authorize_ai(&human(), 11).expect("授权");
    assert!(!panel.workflow_granted(0), "没有对应的已批准运行");
    panel.safety.emergency_stop(&human(), 12).expect("急停");
    assert!(!panel.workflow_clear());
    panel.sync(13).expect("同步");
    assert!(!panel.workflow_clear(), "同步不能解除急停");
    assert!(panel.can_reset());
    panel.safety.reset_manual(&human(), 14).expect("仅复位");
    assert!(!panel.safety.ai_authorized());
    assert!(!panel.workflow_granted(0));
    assert!(panel.workflow_clear());
}
