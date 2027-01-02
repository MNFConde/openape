use super::*;

#[test]
fn missing_pid_and_first_out_of_range_entry_create_neither_file() {
    for (pid, entry) in [(1, 0), (0, 1)] {
        let mut cfg = config("invalid-channel", 1);
        cfg.channels[0].pid = pid;
        cfg.channels[0].entry = entry;
        let err = Recorder::start(cfg.clone(), &layout()).expect_err("无对应信号");
        assert_eq!(
            err.code(),
            FaultCode::from_const(Domain::Session, seq::RECORDER)
        );
        assert!(err.message().contains("越界"));
        assert!(!cfg.csv.exists() && !cfg.mf4.exists());
    }
}

#[test]
fn queue_capacity_limit_reaches_file_preflight_but_one_more_does_not() {
    let limit = tokio::sync::Semaphore::MAX_PERMITS;
    let mut cfg = config("capacity-limit", limit);
    std::fs::write(&cfg.mf4, b"preserved").expect("已有文件");
    let blocked = Recorder::start(cfg.clone(), &layout()).expect_err("不能覆盖");
    assert!(blocked.message().contains("建不出来"));
    cfg.queue_capacity = limit + 1;
    let too_large = Recorder::start(cfg.clone(), &layout()).expect_err("容量超限");
    assert!(too_large.message().contains("超出上限"));
    assert_eq!(std::fs::read(cfg.mf4).expect("保留原文件"), b"preserved");
    assert!(!cfg.csv.exists());
}

#[test]
fn csv_microseconds_and_fractional_value_match_mf4_seconds() {
    let mut cfg = config("fractional", 4);
    cfg.channels[0].elem = ElemType::F32;
    let mut layout = DaqLayout::default();
    layout.insert_odt(0, &[ByteLen::FOUR]);
    let recorder = Recorder::start(cfg.clone(), &layout).expect("录制");
    for (timestamp_us, value) in [(125000, 1.25f32), (1500000, -2.5)] {
        recorder.feed_sample(
            &layout,
            &DaqSample {
                pid: 0,
                timestamp_us,
                payload: value.to_le_bytes().to_vec(),
            },
        );
    }
    let stats = recorder.finish().expect("结束");
    assert_eq!(stats.written, 2);
    let csv = std::fs::read_to_string(cfg.csv).expect("CSV");
    assert_eq!(
        csv.lines()
            .filter(|s| !s.starts_with('#'))
            .collect::<Vec<_>>(),
        ["timestamp_us,speed", "125000,1.25", "1500000,-2.5"]
    );
    let mdf = mf4_rs::Mdf::from_file(cfg.mf4.to_str().expect("路径")).expect("MF4");
    for (name, expected) in [("time", [0.125, 1.5]), ("speed", [1.25, -2.5])] {
        let values = mdf
            .find_channel(name, None)
            .expect("查询")
            .expect("列")
            .values()
            .expect("数值");
        assert_eq!(values, expected);
    }
}
