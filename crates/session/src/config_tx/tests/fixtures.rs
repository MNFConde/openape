use super::*;
pub(super) fn state_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "openape-config-tx-{}-{:?}-{name}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时目录");
    dir
}

pub(super) fn snapshot(op: &str, after: &str) -> ConfigSnapshot {
    ConfigSnapshot::new(
        &operation(op),
        "human:alice",
        &instance(),
        &SourceId::constant("socketcan"),
        "vcan0",
        ConfigRevision::INITIAL,
        Some(ConfigRevision::new(1)),
        "channel = \"vcan0\"\n",
        after,
        Vec::new(),
        vec![LayoutRef::new(
            1,
            1,
            vec![LayoutOdt {
                pid: 0,
                signal_lens: vec![2, 4],
            }],
        )],
        Timestamp::from_unix_ms(1_709_210_096_789),
    )
    .expect("快照合法")
}
