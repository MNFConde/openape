use super::*;
use openape_cal_core::{
    Dataset, ElemType, Entry, SourceMode, Symbol, Timestamp, Variable, VariableTree,
};
use openape_cal_core::{Range, Role, Semantics};
use openape_session::{Actor, WriteContext, WriteLeaseBook};

#[tokio::test]
async fn page_copy_checks_every_approved_value_before_switching_or_writing() {
    let dir = std::env::temp_dir().join(format!("openape-page-check-{}", std::process::id()));
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce).expect("临时目录");
    let dir = dir.with_extension(format!("{:032x}", u128::from_le_bytes(nonce)));
    std::fs::create_dir(&dir).expect("独立目录");
    let ctx = WriteContext::open(&dir, "test", SourceMode::WithA2l).expect("审计");
    let dev = fixture([Ok(0)]);
    let mut s = dev.session();
    s.connect(0).await.expect("连接");
    let a = Symbol::new("first").expect("符号");
    let b = Symbol::new("last").expect("符号");
    let ids = [a.clone(), b.clone()];
    let tree = VariableTree::new(vec![
        Variable::new(a.clone(), Address::new(0x1000), ElemType::U8),
        Variable::new(b.clone(), Address::new(0x1001), ElemType::U8),
    ])
    .expect("变量树");
    let make = |last: Option<Vec<u8>>| {
        let mut values = vec![Entry::new(a.clone(), Address::new(0x1000), vec![7]).expect("首项")];
        if let Some(bytes) = last {
            values.push(Entry::new(b.clone(), Address::new(0x1001), bytes).expect("末项"));
        }
        Dataset::new(SourceMode::WithA2l, Timestamp::from_unix_ms(1), values).expect("参考页")
    };
    let before = dev.called();
    for bad in [Some(vec![1, 2]), None] {
        let fault = s
            .copy_to_working_page(&tree, &make(bad), 1, &ids, &ctx)
            .await
            .expect_err("末项不可用");
        assert_eq!(
            fault.code(),
            FaultCode::from_const(Domain::Session, seq::PAGE)
        );
        assert_eq!(dev.called(), before, "不能切页、读写设备");
        assert!(ctx.audit().records().expect("审计").is_empty());
        assert_eq!(
            std::fs::read_dir(ctx.snapshot_dir()).expect("快照").count(),
            0
        );
    }
    let reference = make(Some(vec![8]));
    let other_mode = Dataset::new(
        SourceMode::ElfOnly,
        Timestamp::from_unix_ms(1),
        reference.entries().to_vec(),
    )
    .expect("其他模式");
    let other_address = Dataset::new(
        SourceMode::WithA2l,
        Timestamp::from_unix_ms(1),
        vec![
            reference.get(&a).expect("首项").clone(),
            Entry::new(b.clone(), Address::new(0x1002), vec![8]).expect("地址变化"),
        ],
    )
    .expect("旧布局");
    let duplicate = [a.clone(), a.clone()];
    for (data, approved) in [
        (&other_mode, &ids),
        (&other_address, &ids),
        (&reference, &duplicate),
    ] {
        let fault = s
            .copy_to_working_page(&tree, data, 1, approved, &ctx)
            .await
            .expect_err("来源不兼容或重复确认");
        assert_eq!(
            fault.code(),
            FaultCode::from_const(Domain::Session, seq::PAGE)
        );
        assert_eq!(dev.called(), before);
    }
    let last = tree.get(&b).expect("末项");
    for (invalid, code) in [
        (last.clone().with_role(Role::Measurement), seq::WRITE_LEN),
        (
            last.clone()
                .with_semantics(Semantics::none().with_range(Range::new(0., 7.).expect("量程"))),
            seq::RANGE,
        ),
    ] {
        let restricted =
            VariableTree::new(vec![tree.get(&a).expect("首项").clone(), invalid]).expect("变量树");
        let error = s
            .copy_to_working_page(&restricted, &reference, 1, &ids, &ctx)
            .await
            .expect_err("末项不可写");
        assert_eq!(error.code(), FaultCode::from_const(Domain::Session, code));
        assert_eq!(dev.called(), before);
    }
    let mut book = WriteLeaseBook::new(Duration::from_secs(1)).expect("写权簿");
    let grant = book
        .acquire(
            Actor::cli("test").expect("主体"),
            std::time::Instant::now() - Duration::from_secs(2),
        )
        .expect("租约");
    let expired = ctx.with_lease(grant.view());
    let error = s
        .copy_to_working_page(&tree, &reference, 1, &ids, &expired)
        .await
        .expect_err("过期");
    assert_eq!(
        error.code(),
        FaultCode::from_const(Domain::Session, seq::LEASE_EXPIRED)
    );
    assert_eq!(dev.called(), before);
    assert!(ctx.audit().records().expect("审计").is_empty());
    assert_eq!(
        std::fs::read_dir(ctx.snapshot_dir()).expect("快照").count(),
        0
    );
    drop(expired);
    let result = s
        .copy_to_working_page(&tree, &reference, 1, &ids, &ctx)
        .await
        .expect("有效复制");
    assert_eq!(result.len(), 2);
    assert_eq!(
        s.read(Address::new(0x1000), ByteLen::TWO)
            .await
            .expect("读回"),
        [7, 8]
    );
    assert_eq!(ctx.audit().records().expect("审计").len(), 2);
    drop(ctx);
    std::fs::remove_dir_all(dir).expect("清理");
}
