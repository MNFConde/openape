//! 验收（M5-02）：写出结果字节级钉在 golden 上。
//!
//! MDF4 是录制产物，供离线重开与第三方工具（asammdf）读回。字节级比对
//! 的意义：任何写块、对齐、链接的漂移都在这里亮红灯，而不是等离线重开
//! 或第三方工具读出坏数据才发现。采集起始时间固定为 0，文件历史的创建时间单独核验。
//!
//! 重新生成：`OPENAPE_WRITE_GOLDEN=1 cargo test -p openape-format-mf4 --test golden`
//! 是一个显式动作——顺手改期望会让比对失去意义。

use std::path::{Path, PathBuf};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/mf4")
}

mod common;

use common::write_two_channels;

#[test]
fn golden_bytes_are_stable() {
    let golden = fixtures().join("golden.minimal.mf4");
    let probe = std::env::temp_dir().join(format!("openape-mf4-golden-{}.mf4", std::process::id()));
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("系统时钟")
            .as_nanos()
    };
    let start = now();
    write_two_channels(&probe);
    let end = now();
    let mut actual = std::fs::read(&probe).expect("探针必须可读");
    std::fs::remove_file(&probe).expect("清理探针");

    // HD 的第二条链接指向首个 FH。只规范化两个链接之后的 8 字节创建时间。
    let fh = usize::try_from(u64::from_le_bytes(
        actual[96..104].try_into().expect("历史链接"),
    ))
    .expect("块偏移");
    assert_eq!(&actual[fh..fh + 4], b"##FH");
    let stamp = &mut actual[fh + 40..fh + 48];
    let created = u64::from_le_bytes(stamp[..].try_into().expect("纳秒时间戳"));
    assert!(
        (start..=end).contains(&u128::from(created)),
        "历史时间戳应位于写入期间"
    );
    stamp.fill(0);
    if std::env::var("OPENAPE_WRITE_GOLDEN").as_deref() == Ok("1") {
        std::fs::write(&golden, &actual).expect("更新基准");
        return;
    }
    let expected = std::fs::read(&golden).expect("golden 必须入库，见模块文档的重生成命令");
    assert_eq!(
        actual, expected,
        "写出字节漂移了：先查改动是否有意，有意的按模块文档重生成 golden"
    );
}
