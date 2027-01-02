use super::*;

fn byte(address: u32) -> Variable {
    Variable::new(
        symbol(&format!("v{address}")),
        Address::new(address),
        ElemType::U8,
    )
}

#[test]
fn rejected_tags_preserve_the_last_valid_audit_binding() {
    let mut context = WriteContext::open(&tempdir(), "local", SourceMode::WithA2l).expect("上下文");
    let tag = "aZ9-".repeat(24);
    context.tag_transaction(&tag).expect("96 字节合法");
    for invalid in ["", "a/b", "a_b", "a.b", "a\\b", &format!("{tag}x")] {
        assert!(context.tag_transaction(invalid).is_err());
        assert_eq!(context.audit().transaction(), Some(tag.as_str()));
    }
}

#[test]
fn range_errors_locate_bad_text_and_nonfinite_elements() {
    let text = |dims| {
        byte(1)
            .with_dims(dims)
            .expect("形状")
            .with_semantics(Semantics::none().with_ascii())
    };
    let err = check_range(&text(vec![2, 2]), b"ABCD").expect_err("二维文本");
    assert!(err.to_string().contains("定长 U8"));
    let err = check_range(&text(vec![4]), b"AB\nD").expect_err("控制符");
    assert!(err.to_string().contains("第 3 字节"));
    let floats = Variable::new(symbol("floats"), Address::new(0), ElemType::F32)
        .with_dims(vec![2])
        .expect("形状")
        .with_semantics(Semantics::none().with_range(Range::new(-1., 1.).expect("量程")));
    let err = check_range(&floats, &[0, 0, 0, 0, 255, 255, 255, 255]).expect_err("NaN");
    assert!(err.to_string().contains("第 2 个元素无效"));
}

#[tokio::test]
async fn invalid_batches_reject_before_any_bus_command() {
    let context = WriteContext::open(&tempdir(), "local", SourceMode::WithA2l).expect("上下文");
    let bus = Arc::new(ScriptedBus::new([]));
    let mut session =
        Session::open_with_bus(SessionConfig::new("fake0"), bus.clone()).expect("会话");
    let one = (byte(1), vec![1]);
    let range =
        byte(2).with_semantics(Semantics::none().with_range(Range::new(0., 1.).expect("量程")));
    for (writes, expected, message, has_fault) in [
        (vec![], None, "批次须包含", false),
        (vec![one.clone(); 257], None, "批次须包含", false),
        (vec![one.clone()], Some(vec![]), "审批原值", false),
        (vec![one.clone()], Some(vec![vec![0, 0]]), "审批原值", false),
        (vec![one.clone(); 2], None, "地址重叠", false),
        (vec![(byte(1), vec![0, 1])], None, "地址重叠", false),
        (vec![(range, vec![2])], None, "越界", true),
        (
            vec![(
                byte(1).with_role(openape_cal_core::Role::Measurement),
                vec![1],
            )],
            None,
            "只读或地址重叠",
            false,
        ),
        (
            vec![(
                Variable::new(symbol("end"), Address::new(u32::MAX), ElemType::U16),
                vec![0, 1],
            )],
            None,
            "只读或地址重叠",
            false,
        ),
    ] {
        let mut first = None;
        let err = session
            .write_batch_with_originals(
                &writes,
                &context,
                &mut Vec::new(),
                expected.as_deref(),
                &mut first,
            )
            .await
            .expect_err("预检");
        assert!(err.failure.contains(message), "{}", err.failure);
        assert_eq!(first.is_some(), has_fault);
        if message == "越界" {
            assert_eq!(
                first.expect("量程错误").code(),
                FaultCode::from_const(Domain::Session, seq::RANGE)
            );
        }
        assert!(bus.sent_commands().is_empty());
    }
}

#[tokio::test]
async fn adjacent_spans_at_the_last_address_reach_original_check() {
    let context = WriteContext::open(&tempdir(), "local", SourceMode::WithA2l).expect("上下文");
    let mut writes: Vec<_> = (0..256).map(|i| (byte(u32::MAX - i), vec![2])).collect();
    let expected = vec![vec![0]; 256];
    for _ in 0..2 {
        let bus = Arc::new(ScriptedBus::new([connect_ok(), ok(vec![1])]));
        let mut session =
            Session::open_with_bus(SessionConfig::new("fake0"), bus.clone()).expect("会话");
        session.connect(0).await.expect("建链");
        let err = session
            .write_batch_with_originals(
                &writes,
                &context,
                &mut Vec::new(),
                Some(&expected),
                &mut None,
            )
            .await
            .expect_err("原值冲突");
        assert!(err.failure.contains("标定原值已变化"));
        assert_eq!(bus.sent_commands(), [0xff, 0xf4]);
        writes.reverse();
    }
    assert!(context.audit().records().expect("审计").is_empty());
}

#[tokio::test]
async fn already_restored_value_requires_no_second_download() {
    let context = WriteContext::open(&tempdir(), "local", SourceMode::WithA2l).expect("上下文");
    let mut replies = write_dialog(&[1], &[2]);
    replies.extend([ok(vec![9]), ok(vec![1])]);
    let bus = Arc::new(ScriptedBus::new(replies));
    let mut session =
        Session::open_with_bus(SessionConfig::new("fake0"), bus.clone()).expect("会话");
    session.connect(0).await.expect("建链");
    let mut recovered = Vec::new();
    let err = session
        .write_batch_with_originals(
            &[(byte(1), vec![2]), (byte(2), vec![4])],
            &context,
            &mut recovered,
            Some(&[vec![1], vec![3]]),
            &mut None,
        )
        .await
        .expect_err("第二项冲突");
    assert!(err.failure.contains("原值已变化"));
    assert!(err.unrestored.is_empty());
    assert_eq!(recovered, [(0, false)]);
    assert_eq!(
        bus.sent_commands(),
        [0xff, 0xf4, 0xf6, 0xf0, 0xf4, 0xf4, 0xf4, 0xf4]
    );
    assert_eq!(context.audit().records().expect("审计").len(), 1);
}
