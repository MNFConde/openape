use super::*;
use openape_xcp_proto::PID_DAQ_MAX;

#[test]
fn timeout_retry_only_allows_commands_without_state_changes() {
    for command in [
        Command::GetStatus,
        Command::GetCommModeInfo,
        Command::GetCalPage {
            mode: 0,
            segment: 0,
        },
        Command::GetDaqProcessorInfo,
        Command::GetDaqResolutionInfo,
    ] {
        assert!(
            retry_after_timeout(&command),
            "{command:?} 不改变从站状态，仍可重发"
        );
    }

    for command in [
        Command::Connect { mode: 0 },
        Command::Disconnect,
        Command::Synch,
        Command::SetMta {
            address_extension: 0,
            address: 0,
        },
        Command::Upload { len: 1 },
        Command::ShortUpload {
            len: 1,
            address_extension: 0,
            address: 0,
        },
        Command::Download {
            len: 1,
            data: vec![0],
        },
        Command::ShortDownload {
            len: 1,
            address_extension: 0,
            address: 0,
            data: vec![0],
        },
        Command::SetCalPage {
            mode: 0,
            segment: 0,
            page: 0,
        },
        Command::FreeDaq,
        Command::AllocDaq { count: 1 },
        Command::AllocOdt {
            daq_list: 0,
            odt_count: 1,
        },
        Command::AllocOdtEntry {
            daq_list: 0,
            odt: 0,
            entries: 1,
        },
        Command::SetDaqPtr {
            daq_list: 0,
            odt: 0,
            entry: 0,
        },
        Command::WriteDaq {
            bit_offset: 0,
            size: 1,
            address_extension: 0,
            address: 0,
        },
        Command::SetDaqListMode {
            mode: 0,
            daq_list: 0,
            event: 0,
            prescaler: 1,
            priority: 0,
        },
        Command::StartStopDaqList {
            mode: 1,
            daq_list: 0,
        },
        Command::StartStopSynch { mode: 1 },
        Command::ClearDaqList { daq_list: 0 },
        Command::GetDaqEventInfo { event: 0 },
        Command::GetSeed {
            mode: 0,
            resource: 1,
        },
        Command::Unlock {
            len: 1,
            key: vec![0],
        },
    ] {
        assert!(
            !retry_after_timeout(&command),
            "{command:?} 会改变从站状态或游标，超时后不得自动重发"
        );
    }
}

#[test]
fn short_upload_is_not_retried_because_it_may_touch_mta() {
    let command = Command::ShortUpload {
        len: 1,
        address_extension: 0,
        address: 0,
    };
    assert!(
        !retry_after_timeout(&command),
        "不能假定 SHORT_UPLOAD 不改 MTA；响应丢失后禁止自动重发"
    );
}

#[test]
fn first_pid_accepts_the_last_daq_number_and_rejects_the_command_range() {
    assert_eq!(first_pid(&[0x00]).ok(), Some(0));
    assert_eq!(first_pid(&[PID_DAQ_MAX]).ok(), Some(PID_DAQ_MAX));
    assert!(first_pid(&[PID_DAQ_MAX + 1]).is_err(), "0xFC 起是命令 PID");
    assert!(first_pid(&[]).is_err(), "空响应取不到编号");
}

#[test]
fn connect_info_reads_versions_only_when_the_frame_holds_them() {
    // 标准布局：resource、comm、maxCto(byte)、maxDto(LE word)、
    // protocol major、transport major。6 字节只有协议版本，
    // 7 字节两者都有。
    let full = [0x05, 0x00, 8, 8, 0, 1];
    let info = parse_connect_info(&full).expect("6 字节合法");
    assert_eq!(info.resource, 0x05);
    assert_eq!(info.comm_mode_basic, 0x00, "取第 1 字节，不是第 0 字节");
    assert_eq!(info.max_cto, 8);
    assert_eq!(info.max_dto, 8);
    assert_eq!(info.protocol_version, Some((1, 0)));
    assert_eq!(info.transport_version, None);

    let full = [0x05, 0x00, 8, 8, 0, 1, 1];
    let info = parse_connect_info(&full).expect("7 字节合法");
    assert_eq!(info.transport_version, Some((1, 0)));
}

#[test]
fn connect_info_rejects_short_and_zero_max_cto() {
    assert!(
        parse_connect_info(&[0x05, 0x00, 8, 8]).is_err(),
        "不足 5 字节"
    );
    assert!(
        parse_connect_info(&[0x05, 0x00, 0, 8, 0]).is_err(),
        "maxCto 为 0 说明响应被截断"
    );
}

#[test]
fn event_queries_parse_both_layouts_and_name_the_shortfalls() {
    // 事件总数：LE word 在偏移 3。
    assert_eq!(
        parse_max_event(&[0x11, 0, 0, 2, 0, 0, 0xC0]).ok(),
        Some(2),
        "参考实现的实测响应"
    );
    assert!(parse_max_event(&[0x11, 0, 0]).is_err(), "响应太短要报错");

    // 完整布局：名字长度域存在且非零。
    let full = parse_event_summary(&[0x04, 4, 8, 0, 0, 0]).expect("完整布局");
    assert_eq!(full.name_length, Some(8));
    assert_eq!(full.properties, 0x04, "属性字节在域 0");
    assert_eq!(full.max_daq_lists, 4, "list 上限在域 1");
    // 精简布局（参考实现）：只有两域，名字长度缺席。
    let slim = parse_event_summary(&[0x11, 0]).expect("精简布局");
    assert_eq!(slim.properties, 0x11);
    assert_eq!(slim.max_daq_lists, 0);
    assert_eq!(slim.name_length, None);
    assert_eq!(slim.time_cycle, 0, "缺席域按 0 计");
    assert!(parse_event_summary(&[0x05]).is_err(), "两域都不够要报错");

    // 名字按 0 终止符截。
    assert_eq!(name_before_terminator(b"V2.3\0\0\0"), "V2.3");
    assert_eq!(name_before_terminator(b"mainloop"), "mainloop");
    assert_eq!(name_before_terminator(b""), "");
}
