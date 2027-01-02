use super::{Args, PathBuf, boot};

pub(super) fn build(dir: &std::path::Path, worker: Option<PathBuf>, udp: Option<String>) -> Args {
    Args {
        demo: udp.is_none(),
        listen: "127.0.0.1:0".into(),
        state_dir: Some(dir.to_owned()),
        static_dir: dir.join("static"),
        script_actor: "script:workflow".into(),
        script_tick_us: 1000,
        script_stateful: false,
        script: worker.as_ref().map(|_| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/script-tasks/link-adapter.lua")
        }),
        script_worker: worker,
        script_report: None,
        script_lease: None,
        samples: vec![],
        daq_event: None,
        daq_timestamp: false,
        address_extension: None,
        elf: udp.as_ref().map(|_| boot::demo::ELF_FIXTURE.into()),
        a2l: udp.as_ref().map(|_| boot::demo::A2L_FIXTURE.into()),
        dbc: None,
        config: None,
        backend: None,
        quirk_file: None,
        print_config: false,
        xcp_udp: udp,
        xcp_udp_headered: false,
        dto_header: None,
        channel: None,
        replay: None,
        socketcand: None,
        socketcand_channel: None,
        tx_id: None,
        rx_id: None,
    }
}
