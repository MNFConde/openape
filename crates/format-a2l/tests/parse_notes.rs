//! 宽松解析保留可恢复的异常提示。
#![allow(clippy::expect_used)]
use openape_format_a2l::load_str;

#[test]
fn non_strict_parse_keeps_recoverable_trailing_data_as_note() {
    let text = r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
  /begin MODULE ECU ""
  /end MODULE
/end PROJECT
TRAILING"#;
    let source = load_str(text, None).expect("宽松模式必须接受尾随数据");
    assert!(
        source
            .notes()
            .iter()
            .any(|note| note.message().contains("TRAILING")),
        "{:?}",
        source.notes()
    );
}
