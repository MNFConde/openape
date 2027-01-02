use super::*;

#[tokio::test]
async fn adjacent_high_addresses_commit_but_a_single_shared_byte_blocks_the_batch() {
    let dir = tempdir();
    let context = WriteContext::open(&dir, "test", SourceMode::WithA2l).expect("上下文");
    let mut replies = write_dialog(&[0, 1], &[0xaa, 0xbb]);
    replies.extend(write_dialog(&[0, 2], &[0xcc, 0xdd]).into_iter().skip(1));
    replies.extend(write_dialog(&[0, 3], &[0xcc, 0xdd]).into_iter().skip(1));
    let bus = Arc::new(ScriptedBus::new(replies));
    let mut session =
        Session::open_with_bus(SessionConfig::new("fake0"), bus.clone()).expect("会话");
    session.connect(0).await.expect("建链");
    let item = |name: &str, address, bytes| {
        (
            Variable::new(symbol(name), Address::new(address), ElemType::U16),
            bytes,
        )
    };
    let high = item("high", u32::MAX - 1, vec![0xaa, 0xbb]);
    let low = item("low", u32::MAX - 3, vec![0xcc, 0xdd]);
    let middle = item("middle", u32::MAX - 2, vec![0x11, 0x22]);
    for invalid in [[middle.clone(), high.clone()], [high.clone(), middle]] {
        let err = session
            .write_batch(&invalid, &context)
            .await
            .expect_err("重叠一字节");
        assert!(err.failure.contains("地址重叠"));
    }
    let overflow = item("past", u32::MAX, vec![0x33, 0x44]);
    let bad = session
        .write_batch(&[overflow], &context)
        .await
        .expect_err("跨越地址上界");
    assert!(bad.failure.contains("0xffffffff"));
    let valid = [high, low];
    for originals in [vec![vec![0, 1]], vec![vec![0, 1], vec![2]]] {
        let err = session
            .write_batch_with_originals(
                &valid,
                &context,
                &mut Vec::new(),
                Some(&originals),
                &mut None,
            )
            .await
            .expect_err("原值形状错误");
        assert!(err.failure.contains("审批原值与批次不匹配"));
    }
    assert_eq!(bus.sent_commands(), [0xff]);
    assert!(context.audit().records().expect("审计").is_empty());
    let [high, low] = valid;
    let valid = [high, item("first", u32::MAX - 5, vec![0xcc, 0xdd]), low];
    let (done, _) = session
        .write_batch_with_originals(
            &valid,
            &context,
            &mut Vec::new(),
            Some(&[vec![0, 1], vec![0, 2], vec![0, 3]]),
            &mut None,
        )
        .await
        .expect("双向相邻且末字节可达");
    assert_eq!(done.len(), 3);
    for (written, (target, bytes)) in done.iter().zip(&valid) {
        assert_eq!(written.address, target.address());
        assert_eq!(&written.after, bytes);
        assert_eq!(written.audit.address, target.address());
        assert_eq!(&written.audit.after, bytes);
    }
    assert_eq!(context.audit().records().expect("审计").len(), 3);
}

#[test]
fn ascii_requires_a_vector_even_when_total_bytes_and_text_match() {
    let text = |elem, dims| {
        Variable::new(symbol("tag"), Address::new(0x10), elem)
            .with_dims(dims)
            .expect("形状")
            .with_semantics(Semantics::none().with_ascii())
    };
    let good = text(ElemType::U8, vec![4]);
    assert!(check_range(&good, b"ABC").is_err());
    assert_eq!(
        check_range(&good, b" ~\0\0").expect("可打印端点"),
        RangeVerdict::Unchecked
    );
    for bad in [text(ElemType::U16, vec![4]), text(ElemType::U8, vec![2, 2])] {
        assert!(check_range(&bad, b"ABCD").is_err());
    }
    for (bytes, at) in [
        (b"AB\0C", "第 4 字节"),
        (b"AB\x7f\0", "第 3 字节"),
        (b"AB\x1f\0", "第 3 字节"),
    ] {
        let fault = check_range(&good, bytes).expect_err("非法字符");
        assert!(fault.message().contains(at));
    }
}

#[test]
fn negative_scale_checks_physical_endpoints_and_identifies_bad_element() {
    let target = Variable::new(symbol("axis"), Address::new(0x20), ElemType::I16)
        .with_byte_order(openape_cal_core::ByteOrder::Little)
        .with_dims(vec![2])
        .expect("轴")
        .with_semantics(
            Semantics::none()
                .with_scale(openape_cal_core::Scale::Linear {
                    factor: -0.5,
                    offset: 10.,
                })
                .with_range(Range::new(9., 11.).expect("范围")),
        );
    assert_eq!(
        check_range(&target, &[0xfe, 0xff, 2, 0]).expect("两端均包含"),
        RangeVerdict::Within {
            physical: 11.,
            min: 9.,
            max: 11.
        }
    );
    let fault = check_range(&target, &[0xfe, 0xff, 3, 0]).expect_err("末元素物理下溢");
    assert!(fault.message().contains("第 2 个值 8.5 越界"));
    assert_eq!(fault.context("field"), Some("values[1]"));
    assert_eq!(fault.context("actual"), Some("8.5"));
    let float = Variable::new(symbol("float"), Address::new(0x40), ElemType::F32)
        .with_dims(vec![2])
        .expect("维度")
        .with_semantics(Semantics::none().with_range(Range::new(0., 10.).expect("范围")));
    let fault = check_range(&float, &[0, 0, 0, 0, 0x7f, 0x80, 0, 0]).expect_err("第二个值为无穷");
    assert!(fault.message().contains("第 2 个元素无效"));
}
