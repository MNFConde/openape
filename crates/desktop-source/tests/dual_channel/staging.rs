use super::*;

fn owned_symbols(symbols: &[&str]) -> Vec<String> {
    symbols.iter().map(|symbol| (*symbol).to_owned()).collect()
}

async fn read_page(editor: &mut Editor, pages: &Workbench, channel: &str) -> String {
    let symbols = pages.page_calibrations(channel).join(" ");
    assert!(!symbols.is_empty(), "当前页没有标定选量");
    call(editor, Action::Read(symbols))
        .await
        .expect("读取当前页标定选量")
}

#[tokio::test]
async fn multi_page_staging_replays_diff_cancel_and_audits_each_item() {
    let daemon = DemoHarness::start("staging-pages").await;

    let mut pages = Workbench::new(NonZeroUsize::new(8).expect("历史容量"));
    pages
        .set_page_calibrations("A", owned_symbols(&["cal_kp", "cal_mode"]))
        .expect("建立第一页标定选量");
    assert!(pages.add_page("扫描"));
    pages
        .set_page_calibrations("A", owned_symbols(&["cal_kp", "cal_axis_x"]))
        .expect("建立第二页标定选量");
    pages
        .set_page_calibrations("B", owned_symbols(&["cal_mode"]))
        .expect("建立第二页 B 路标定选量");
    assert_eq!(pages.page_names().collect::<Vec<_>>(), ["工况 1", "扫描"]);
    assert_eq!(
        pages
            .all_page_calibrations("A")
            .expect("汇总全部页的 A 路标定选量"),
        vec![
            "cal_kp".to_owned(),
            "cal_mode".to_owned(),
            "cal_axis_x".to_owned()
        ]
    );

    let (tx, mut rx) = mpsc::unbounded_channel();
    let (timed_tx, mut timed_rx) = mpsc::unbounded_channel();
    let mut editor = acquired(&daemon)
        .await
        .with_commits(tx)
        .with_timed_commits(timed_tx);

    assert!(pages.show_page(0));
    assert_eq!(pages.page_calibrations("A"), ["cal_kp", "cal_mode"]);
    assert!(pages.page_calibrations("B").is_empty());
    assert_eq!(
        read_page(&mut editor, &pages, "A").await,
        "cal_kp = 1.5\ncal_mode = 1"
    );
    assert_eq!(editor.stage("cal_kp = 2.5").expect("第一页暂存"), 1);

    assert!(pages.show_page(1));
    assert_eq!(pages.page_calibrations("A"), ["cal_kp", "cal_axis_x"]);
    assert_eq!(pages.page_calibrations("B"), ["cal_mode"]);
    assert_eq!(
        read_page(&mut editor, &pages, "A").await,
        "cal_kp = 2.5\ncal_axis_x = 0 0.5 1"
    );
    assert_eq!(
        editor
            .stage("cal_axis_x = 0.25 0.75 1.25")
            .expect("第二页暂存"),
        2
    );
    let staged = "cal_kp = 2.5\ncal_axis_x = 0.25 0.75 1.25";
    assert_eq!(editor.staged_text(), staged);
    assert_eq!(editor.preview(staged).expect("跨页差异预览"), staged);

    assert_eq!(
        read_page(&mut editor, &pages, "A").await,
        "cal_kp = 2.5\ncal_axis_x = 0.25 0.75 1.25"
    );
    assert_eq!(editor.staged_text(), staged, "重读不得覆盖或重排跨页暂存");
    let (shape, values) = editor.draft("cal_kp").expect("首次读取基线");
    assert!(shape.is_empty(), "标量基线的形状应为空");
    assert_eq!(values, &[1.5][..]);
    assert_eq!(editor.staged_values("cal_kp"), Some(&[2.5f64][..]));
    assert_eq!(
        editor.staged_values("cal_axis_x"),
        Some(&[0.25f64, 0.75, 1.25][..])
    );

    assert!(pages.show_page(0));
    assert_eq!(pages.page_calibrations("A"), ["cal_kp", "cal_mode"]);
    assert_eq!(
        read_page(&mut editor, &pages, "A").await,
        "cal_kp = 2.5\ncal_mode = 1"
    );
    assert_eq!(editor.stage("cal_kp = 2.25").expect("原位更新暂存"), 2);
    assert_eq!(
        editor.staged_text(),
        "cal_kp = 2.25\ncal_axis_x = 0.25 0.75 1.25"
    );
    assert!(audits(daemon.port).await.is_empty(), "确认前不得写入设备");
    assert!(rx.try_recv().is_err(), "读取和预览不得产生提交通知");

    assert!(editor.unstage("cal_axis_x"));
    assert_eq!(editor.staged_text(), "cal_kp = 2.25");
    editor.clear_staged();
    assert_eq!(editor.staged_text(), "");
    assert!(audits(daemon.port).await.is_empty(), "取消暂存不得写入设备");
    assert_eq!(
        read_page(&mut editor, &pages, "A").await,
        "cal_kp = 1.5\ncal_mode = 1"
    );
    assert!(pages.show_page(1));
    assert_eq!(
        read_page(&mut editor, &pages, "A").await,
        "cal_kp = 1.5\ncal_axis_x = 0 0.5 1"
    );

    assert!(pages.show_page(0));
    assert_eq!(
        read_page(&mut editor, &pages, "A").await,
        "cal_kp = 1.5\ncal_mode = 1"
    );
    assert_eq!(editor.stage("cal_kp = 2.5").expect("确认前暂存"), 1);
    assert!(pages.show_page(1));
    assert_eq!(
        read_page(&mut editor, &pages, "A").await,
        "cal_kp = 2.5\ncal_axis_x = 0 0.5 1"
    );
    assert_eq!(
        editor
            .stage("cal_axis_x = 0.25 0.75 1.25")
            .expect("确认前跨页暂存"),
        2
    );
    let staged = editor.staged_text();
    assert_eq!(staged, "cal_kp = 2.5\ncal_axis_x = 0.25 0.75 1.25");
    assert_eq!(editor.preview(&staged).expect("确认清单"), staged);

    let committed = call(&mut editor, Action::Commit(staged))
        .await
        .expect("确认后批量写回");
    assert!(committed.contains("批量提交成功"), "{committed}");
    assert_eq!(editor.staged_text(), "");
    assert!(editor.draft("cal_kp").is_none(), "写入后旧草稿应清空");
    let detail = rx.try_recv().expect("一次确认只发一条批次通知");
    let (verified, timed_detail) = timed_rx.try_recv().expect("回读时间与提交详情");
    assert!(verified.is_some());
    assert_eq!(timed_detail, detail);
    assert!(timed_rx.try_recv().is_err());
    assert!(
        detail.contains("cal_kp[0]") && detail.contains("cal_axis_x[0]"),
        "{detail}"
    );
    assert!(rx.try_recv().is_err(), "一次确认不得拆成多条通知");

    assert!(pages.show_page(0));
    assert_eq!(
        read_page(&mut editor, &pages, "A").await,
        "cal_kp = 2.5\ncal_mode = 1"
    );
    assert!(pages.show_page(1));
    assert_eq!(
        read_page(&mut editor, &pages, "A").await,
        "cal_kp = 2.5\ncal_axis_x = 0.25 0.75 1.25"
    );

    let entries = audits(daemon.port).await;
    assert_eq!(entries.len(), 2, "批次写回应按写入项逐项审计");
    let kp = entries
        .iter()
        .find(|entry| entry.symbol == "cal_kp")
        .expect("cal_kp 逐项审计");
    assert_eq!(compact_hex(&kp.before_hex), "0000c03f");
    assert_eq!(compact_hex(&kp.after_hex), "00002040");
    let id = committed
        .lines()
        .find_map(|line| line.strip_prefix("批次: "))
        .expect("返回批次号");
    assert!(id.contains("-ref-"), "账本应带桌面核查码");
    for (transaction, count) in [(id, 2), ("unknown", 0)] {
        let mut req = Request::new(p::Empty {});
        req.metadata_mut().insert(
            p::TRANSACTION_HEADER,
            transaction.parse().expect("有效的批次元数据"),
        );
        let response = WriteClient::new(channel(daemon.port).await)
            .list_audit(req)
            .await
            .expect("按批次查询");
        assert_eq!(
            response
                .metadata()
                .get(p::TRANSACTION_HEADER)
                .expect("有效的批次元数据"),
            transaction
        );
        assert_eq!(response.into_inner().entries.len(), count);
    }
    assert!(kp.actor.contains("desktop"), "{:?}", kp.actor);
    let axis = entries
        .iter()
        .find(|entry| entry.symbol == "cal_axis_x")
        .expect("cal_axis_x 逐项审计");
    assert_eq!(compact_hex(&axis.before_hex), "000000000000003f0000803f");
    assert_eq!(compact_hex(&axis.after_hex), "0000803e0000403f0000a03f");
    assert!(axis.actor.contains("desktop"), "{:?}", axis.actor);
    assert!(
        entries.iter().all(|entry| entry.symbol != "cal_mode"),
        "未确认的 cal_mode 不应出现在审计中"
    );

    daemon.stop().await;
}

#[tokio::test]
async fn dual_channel_pages_stage_and_audit_without_crossing() {
    let daemon_a = DemoHarness::start("staging-dual-a").await;
    let daemon_b = DemoHarness::start("staging-dual-b").await;

    let mut pages = Workbench::new(NonZeroUsize::new(8).expect("历史容量"));
    pages
        .set_page_calibrations("A", owned_symbols(&["cal_kp"]))
        .expect("建立第一页 A 路标定选量");
    pages
        .set_page_calibrations("B", owned_symbols(&["cal_mode"]))
        .expect("建立第一页 B 路标定选量");
    assert!(pages.add_page("对照"));
    pages
        .set_page_calibrations("A", owned_symbols(&["cal_axis_x"]))
        .expect("建立第二页 A 路标定选量");
    pages
        .set_page_calibrations("B", owned_symbols(&["cal_kp", "cal_mode"]))
        .expect("建立第二页 B 路标定选量");

    let mut editor_a = acquired(&daemon_a).await;
    let mut editor_b = acquired(&daemon_b).await;

    assert!(pages.show_page(0));
    assert_eq!(pages.page_calibrations("A"), ["cal_kp"]);
    assert_eq!(pages.page_calibrations("B"), ["cal_mode"]);
    assert_eq!(read_page(&mut editor_a, &pages, "A").await, "cal_kp = 1.5");
    assert_eq!(read_page(&mut editor_b, &pages, "B").await, "cal_mode = 1");
    assert_eq!(editor_a.stage("cal_kp = 2.5").expect("A 路暂存"), 1);
    assert_eq!(editor_b.stage("cal_mode = 2").expect("B 路暂存"), 1);

    assert!(pages.show_page(1));
    assert_eq!(pages.page_calibrations("A"), ["cal_axis_x"]);
    assert_eq!(pages.page_calibrations("B"), ["cal_kp", "cal_mode"]);
    assert_eq!(
        read_page(&mut editor_a, &pages, "A").await,
        "cal_axis_x = 0 0.5 1"
    );
    assert_eq!(
        read_page(&mut editor_b, &pages, "B").await,
        "cal_kp = 1.5\ncal_mode = 2"
    );
    assert_eq!(
        editor_a
            .stage("cal_axis_x = 0.25 0.75 1.25")
            .expect("A 路第二页暂存"),
        2
    );
    assert_eq!(editor_b.stage("cal_kp = 2.5").expect("B 路第二页暂存"), 2);

    assert_eq!(
        editor_a.staged_text(),
        "cal_kp = 2.5\ncal_axis_x = 0.25 0.75 1.25"
    );
    assert_eq!(editor_b.staged_text(), "cal_mode = 2\ncal_kp = 2.5");
    assert!(audits(daemon_a.port).await.is_empty());
    assert!(audits(daemon_b.port).await.is_empty());

    assert!(pages.show_page(0));
    assert_eq!(read_page(&mut editor_a, &pages, "A").await, "cal_kp = 2.5");
    assert_eq!(read_page(&mut editor_b, &pages, "B").await, "cal_mode = 2");
    assert_eq!(
        editor_a.staged_text(),
        "cal_kp = 2.5\ncal_axis_x = 0.25 0.75 1.25"
    );
    assert_eq!(editor_b.staged_text(), "cal_mode = 2\ncal_kp = 2.5");

    let staged_a = editor_a.staged_text();
    let staged_b = editor_b.staged_text();
    assert_eq!(editor_a.preview(&staged_a).expect("A 路确认清单"), staged_a);
    assert_eq!(editor_b.preview(&staged_b).expect("B 路确认清单"), staged_b);
    let committed_a = call(&mut editor_a, Action::Commit(staged_a))
        .await
        .expect("A 路确认写回");
    let committed_b = call(&mut editor_b, Action::Commit(staged_b))
        .await
        .expect("B 路确认写回");
    assert!(committed_a.contains("批量提交成功"), "{committed_a}");
    assert!(committed_b.contains("批量提交成功"), "{committed_b}");

    assert!(pages.show_page(0));
    assert_eq!(read_page(&mut editor_a, &pages, "A").await, "cal_kp = 2.5");
    assert_eq!(read_page(&mut editor_b, &pages, "B").await, "cal_mode = 2");
    assert!(pages.show_page(1));
    assert_eq!(
        read_page(&mut editor_a, &pages, "A").await,
        "cal_axis_x = 0.25 0.75 1.25"
    );
    assert_eq!(
        read_page(&mut editor_b, &pages, "B").await,
        "cal_kp = 2.5\ncal_mode = 2"
    );

    let audit_a = audits(daemon_a.port).await;
    let audit_b = audits(daemon_b.port).await;
    assert_eq!(audit_a.len(), 2, "A 路应按写入项逐项审计");
    assert_eq!(audit_b.len(), 2, "B 路应按写入项逐项审计");
    assert!(audit_a.iter().all(|entry| entry.symbol != "cal_mode"));
    assert!(audit_b.iter().all(|entry| entry.symbol != "cal_axis_x"));
    let a_kp = audit_a
        .iter()
        .find(|entry| entry.symbol == "cal_kp")
        .expect("A 路 cal_kp 审计");
    assert_eq!(compact_hex(&a_kp.before_hex), "0000c03f");
    assert_eq!(compact_hex(&a_kp.after_hex), "00002040");
    let a_axis = audit_a
        .iter()
        .find(|entry| entry.symbol == "cal_axis_x")
        .expect("A 路 cal_axis_x 审计");
    assert_eq!(compact_hex(&a_axis.before_hex), "000000000000003f0000803f");
    assert_eq!(compact_hex(&a_axis.after_hex), "0000803e0000403f0000a03f");
    let b_mode = audit_b
        .iter()
        .find(|entry| entry.symbol == "cal_mode")
        .expect("B 路 cal_mode 审计");
    assert_eq!(compact_hex(&b_mode.before_hex), "01000000");
    assert_eq!(compact_hex(&b_mode.after_hex), "02000000");
    let b_kp = audit_b
        .iter()
        .find(|entry| entry.symbol == "cal_kp")
        .expect("B 路 cal_kp 审计");
    assert_eq!(compact_hex(&b_kp.before_hex), "0000c03f");
    assert_eq!(compact_hex(&b_kp.after_hex), "00002040");

    daemon_a.stop().await;
    daemon_b.stop().await;
}

#[tokio::test]
async fn independent_and_batch_commits_each_emit_one_verified_notification() {
    let daemon = DemoHarness::start("staging-commit-notices").await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (timed_tx, mut timed_rx) = mpsc::unbounded_channel();
    let mut editor = acquired(&daemon)
        .await
        .with_commits(tx)
        .with_timed_commits(timed_tx);

    assert_eq!(
        call(&mut editor, Action::Read("cal_kp".to_owned()))
            .await
            .expect("首次读取 cal_kp"),
        "cal_kp = 1.5"
    );
    assert!(rx.try_recv().is_err(), "读取不得发送提交通知");
    assert!(timed_rx.try_recv().is_err(), "读取不得发送回读通知");

    let first = call(&mut editor, Action::Commit("cal_kp = 2.5".to_owned()))
        .await
        .expect("第一次独立提交");
    assert!(first.contains("批量提交成功"), "{first}");
    let first_detail = rx.try_recv().expect("第一次提交只发一条普通通知");
    let (first_time, first_timed) = timed_rx.try_recv().expect("第一次提交应带回读时间");
    assert!(first_time.is_some(), "第一次提交缺少最后一项回读时间");
    assert_eq!(first_timed, first_detail);
    assert!(rx.try_recv().is_err(), "第一次提交不得重复通知");
    assert!(timed_rx.try_recv().is_err(), "第一次提交不得重复回读通知");

    assert_eq!(
        call(&mut editor, Action::Read("cal_kp".to_owned()))
            .await
            .expect("第二次读取 cal_kp"),
        "cal_kp = 2.5"
    );
    assert!(rx.try_recv().is_err(), "重读不得发送提交通知");
    assert!(timed_rx.try_recv().is_err(), "重读不得发送回读通知");

    let second = call(&mut editor, Action::Commit("cal_kp = 2.25".to_owned()))
        .await
        .expect("第二次独立提交");
    assert!(second.contains("批量提交成功"), "{second}");
    let second_detail = rx.try_recv().expect("第二次提交只发一条普通通知");
    let (second_time, second_timed) = timed_rx.try_recv().expect("第二次提交应带回读时间");
    assert!(second_time.is_some(), "第二次提交缺少最后一项回读时间");
    assert_eq!(second_timed, second_detail);
    assert!(rx.try_recv().is_err(), "第二次提交不得重复通知");
    assert!(timed_rx.try_recv().is_err(), "第二次提交不得重复回读通知");

    assert_eq!(
        call(&mut editor, Action::Read("cal_kp cal_axis_x".to_owned()))
            .await
            .expect("批量前读取"),
        "cal_kp = 2.25\ncal_axis_x = 0 0.5 1"
    );
    assert_eq!(editor.stage("cal_kp = 2.5").expect("暂存 cal_kp"), 1);
    assert_eq!(
        editor
            .stage("cal_axis_x = 0.25 0.75 1.25")
            .expect("暂存 cal_axis_x"),
        2
    );
    let staged = editor.staged_text();
    let batch = call(&mut editor, Action::Commit(staged))
        .await
        .expect("批量提交");
    assert!(batch.contains("批量提交成功"), "{batch}");
    let batch_detail = rx.try_recv().expect("整批提交只发一条普通通知");
    let (batch_time, batch_timed) = timed_rx.try_recv().expect("批量提交应带回读时间");
    assert!(batch_time.is_some(), "批量提交缺少最后一项回读时间");
    assert_eq!(batch_timed, batch_detail);
    assert!(
        batch_detail.contains("cal_kp[0]") && batch_detail.contains("cal_axis_x[0]"),
        "{batch_detail}"
    );
    assert!(rx.try_recv().is_err(), "批量提交不得按写入项拆分通知");
    assert!(timed_rx.try_recv().is_err(), "批量提交不得拆分回读通知");

    let failed = call(&mut editor, Action::Commit("cal_kp = 3.0".to_owned()))
        .await
        .expect_err("成功后草稿已清空，未重读的提交必须失败");
    assert!(failed.contains("尚未读取符号"), "{failed}");
    assert!(rx.try_recv().is_err(), "失败提交不得通知");
    assert!(timed_rx.try_recv().is_err(), "失败提交不得通知回读时间");

    assert_eq!(
        audits(daemon.port).await.len(),
        4,
        "两次单项提交加一次双项批次"
    );
    daemon.stop().await;
}
