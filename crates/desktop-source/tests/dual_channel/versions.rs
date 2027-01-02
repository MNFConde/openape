//! 复用真实演示 daemon 和编辑器，租约释放后才执行本地合并。
use super::{Action, DemoHarness, acquired, audits, call};
use openape_desktop_source::{
    version_request::{Reason, Request},
    versions::{
        Side, SourceMode,
        command::{Desk, Inputs},
    },
};

#[tokio::test]
async fn versions_demo_snapshot_merge_reopens_without_any_device_write() {
    let daemon = DemoHarness::start("versions").await;
    let dir = daemon.dir.as_deref().expect("本地目录");
    let mut editor = acquired(&daemon).await;
    let read = || Action::Read("cal_kp".into());
    let before = call(&mut editor, read()).await.expect("读取模拟标定量");
    let capture = |editor: &super::Editor| {
        Inputs::capture(
            editor.snapshot(),
            SourceMode::WithA2l,
            dir.to_str().expect("目录"),
            "demo",
            &[],
        )
        .expect("编辑器快照")
    };
    let baseline = capture(&editor);
    editor.stage("cal_kp = 2.5").expect("暂存左值");
    let left = capture(&editor);
    editor.stage("cal_kp = 3.5").expect("暂存右值");
    let right = capture(&editor);
    call(&mut editor, Action::Release).await.expect("释放租约");
    let offline = capture(&editor);
    let mut desk = Desk::default();
    desk.manual(Request::Baseline {}, &baseline, dir)
        .expect("基线");
    for source in [&left, &right] {
        desk.manual(
            Request::Branch {
                parent: 0,
                reason: Reason::Tuning,
            },
            source,
            dir,
        )
        .expect("分支");
    }
    let frozen = desk.fingerprint(&offline).expect("审批冻结");
    let receipt = desk
        .approved(
            Request::Merge {
                base: 0,
                left: 1,
                right: 2,
            },
            &offline,
            &frozen,
        )
        .expect("仅发起合并");
    assert!(receipt.contains("needs_review") && !receipt.contains("cal_kp"));
    assert_eq!(desk.history().expect("版本").revisions().len(), 3);
    let (row, count, detail) = desk.conflict(0).expect("冲突卡片");
    assert_eq!(count, 1);
    assert!(detail.contains("cal_kp") && detail.contains("2.5") && detail.contains("3.5"));
    desk.choose(row, Side::Right, Reason::Validation)
        .expect("人工选右");
    desk.commit_review(&offline, dir).expect("人工提交");
    desk.manual(Request::Save {}, &offline, dir).expect("保存");
    let mut reopened = Desk::default();
    reopened
        .manual(Request::Open {}, &capture(&editor), dir)
        .expect("重开");
    assert_eq!(desk.history(), reopened.history());
    let merged = reopened.history().expect("历史").get(3).expect("合并版本");
    assert_eq!(
        merged.snapshot.items["cal_kp"].values().expect("物理量"),
        [3.5]
    );
    assert_eq!(merged.decisions()[0].side, Side::Right);
    let mut verify = acquired(&daemon).await;
    assert_eq!(call(&mut verify, read()).await.expect("再次读回"), before);
    call(&mut verify, Action::Release)
        .await
        .expect("释放核对租约");
    assert!(audits(daemon.port).await.is_empty());
    daemon.stop().await;
}
