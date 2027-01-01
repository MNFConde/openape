use super::*;

#[test]
fn defaults_are_spec_defaults() {
    let config = BootConfig::default();
    assert_eq!(config.schema_version(), SCHEMA_VERSION);
    assert_eq!(config.connection(), &ConnectionConfig::Idle);
    assert!(!config.global_ctr());
    assert_eq!(
        config.xcp(),
        &XcpConfig {
            tx_id: DEFAULT_TX_ID,
            rx_id: DEFAULT_RX_ID,
            daq_event: 0,
            address_extension: 0,
            daq_timestamp: false,
        }
    );
    assert_eq!(config.daq_options(), DaqOptions::default());
}

#[test]
fn bare_udp_uses_the_same_defaults_from_file_and_cli() {
    let peer = "127.0.0.1:5555";
    let file =
        BootConfig::load_with_origins(&format!("schema_version=2\nxcp_udp='{peer}'")).unwrap();
    assert_eq!(file.origins().get("connection"), Origin::File);
    assert_eq!(file.config().xcp(), &XcpConfig::default());
    assert_eq!(
        file.config().connection(),
        &ConnectionConfig::XcpUdp {
            peer: peer.into(),
            headered: false,
            dto_header: DtoHeader::default(),
        }
    );
    let cli = CliOverrides {
        connection: Some(ConnectionOverride::XcpUdp { peer: peer.into() }),
        ..Default::default()
    };
    assert_eq!(
        BootConfig::default().with_overrides(&cli).unwrap(),
        file.into_config()
    );
}

#[test]
fn header_only_override_changes_connection_origin_but_keeps_peer() {
    let file = BootConfig::load_with_origins("schema_version=2\nxcp_udp='127.0.0.1:5555'").unwrap();
    let cli = CliOverrides {
        xcp_udp_headered: true,
        ..Default::default()
    };
    let updated = file.config().with_overrides(&cli).unwrap();
    assert_eq!(
        updated.connection(),
        &ConnectionConfig::XcpUdp {
            peer: "127.0.0.1:5555".into(),
            headered: true,
            dto_header: DtoHeader::default(),
        }
    );
    let origins = file.origins().overlaid(&cli);
    assert_eq!(origins.get("connection"), Origin::Cli);
    assert_eq!(origins.get("xcp.tx_id"), Origin::Default);
}

#[test]
fn standard_can_id_upper_bound_is_inclusive_for_file_and_cli() {
    let file = BootConfig::from_toml("schema_version=2\ntx_id=0x7ff").unwrap();
    assert_eq!(file.xcp().tx_id, 0x7ff);
    let cli = CliOverrides {
        rx_id: Some(0x7ff),
        ..Default::default()
    };
    let updated = BootConfig::default().with_overrides(&cli).unwrap();
    assert_eq!(updated.xcp().rx_id, 0x7ff);
}

#[test]
fn reconnect_delay_is_emitted_only_when_retries_are_enabled() {
    for (policy, delay) in [
        ("reconnect_attempts=0", None),
        ("reconnect_attempts=1\nreconnect_delay_ms=37", Some(37)),
    ] {
        let text = format!("schema_version=2\n[adapter]\ntimeout_ms=1\n{policy}");
        let config = BootConfig::from_toml(&text).unwrap();
        assert_eq!(config.adapter().timeout_ms(), Some(1));
        let output = config.to_toml();
        let doc: toml::Table = toml::from_str(&output).unwrap();
        let adapter = doc["adapter"].as_table().unwrap();
        assert_eq!(
            adapter.get("reconnect_delay_ms"),
            delay.map(toml::Value::Integer).as_ref()
        );
        assert_eq!(BootConfig::from_toml(&output).unwrap(), config);
    }
}

#[test]
fn single_character_channel_names_round_trip_with_escaping() {
    for name in ["A", "\\", "\""] {
        let text = format!("schema_version=2\nchannel='{name}'");
        let config = BootConfig::from_toml(&text).unwrap();
        assert_eq!(BootConfig::from_toml(&config.to_toml()).unwrap(), config);
    }
}
