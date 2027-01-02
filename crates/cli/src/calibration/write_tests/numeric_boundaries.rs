use super::*;

#[test]
fn named_write_checks_address_and_full_width_after_physical_encoding() {
    use openape_cal_core::{Address, ByteOrder, ElemType, Scale, Semantics};
    let variable = Variable::new(
        Symbol::new("trim").expect("符号"),
        Address::new(0x1234),
        ElemType::I16,
    )
    .with_byte_order(ByteOrder::Little)
    .with_semantics(Semantics::none().with_scale(Scale::Linear {
        factor: -0.5,
        offset: 10.,
    }));
    let tree = VariableTree::new(vec![variable]).expect("描述");
    let mut options = WriteOptions {
        session: SessionOptions {
            channel: "fake".into(),
            tx_id: 0x600,
            rx_id: 0x601,
            timeout_ms: 100,
        },
        symbol: Some("trim".into()),
        address: Some(0x1234),
        value: Some(11.),
        data: None,
        elf: None,
        a2l: None,
        state_dir: PathBuf::new(),
        actor: "test".into(),
    };
    let (target, bytes) = resolve(Some(&tree), &options).expect("物理值");
    assert_eq!(target.address().get(), 0x1234);
    assert_eq!(bytes, [0xfe, 0xff]);
    let rejected = |request: &WriteOptions, field: &str, expected: &str, actual: &str| {
        let fault = resolve(Some(&tree), request).expect_err("禁止不匹配写入");
        let d = crate::lease::carried_diagnostic(&fault).expect("诊断");
        assert_eq!(d.target().and_then(Target::field), Some(field));
        assert_eq!(
            d.expected().map(ToString::to_string).as_deref(),
            Some(expected)
        );
        assert_eq!(d.actual().map(ToString::to_string).as_deref(), Some(actual));
        assert_eq!(d.execution(), ExecutionState::Rejected);
        assert!(!d.auto_retry_allowed());
    };
    options.address = Some(0x1235);
    rejected(&options, "address", "0x00001234", "0x00001235");
    options.value = None;
    options.data = Some("FE ff".into());
    rejected(&options, "address", "0x00001234", "0x00001235");
    options.address = None;
    assert_eq!(
        resolve(Some(&tree), &options).expect("等价原始字节").1,
        bytes
    );
    for (text, len) in [("fe", "1"), ("fe ff 00", "3")] {
        options.data = Some(text.into());
        rejected(&options, "len", "2", len);
    }
}
