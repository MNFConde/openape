use super::*;

#[test]
fn hex_and_decimal_ids_parse() {
    assert_eq!(parse_u32("0x600").expect("十六进制"), 0x600);
    assert_eq!(parse_u32("0X10").expect("大写前缀"), 0x10);
    assert_eq!(parse_u32("1536").expect("十进制"), 1536);
    assert!(parse_u32("0xZZ").is_err());
}

#[test]
fn via_daemon_defaults_to_the_local_daemon() {
    let cli = Cli::try_parse_from(["openape", "--via-daemon", "probe", "bus"]).expect("可解析");
    assert_eq!(
        cli.via_daemon.as_deref(),
        Some(commands::DAEMON_DEFAULT),
        "不带值时用默认地址"
    );

    let cli = Cli::try_parse_from(["openape", "--via-daemon=http://box:47711", "probe", "bus"])
        .expect("可解析");
    assert_eq!(cli.via_daemon.as_deref(), Some("http://box:47711"));
}

#[test]
fn cli_definition_is_valid() {
    use clap::CommandFactory;
    Cli::command().debug_assert();
}
