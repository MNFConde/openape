//! 子进程只在私有目录查找 ip，禁止操作真实网卡。
#![cfg(target_os = "linux")]
use openape_bus_socketcan::testing::VcanGuard;
use std::{
    env, fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    process::Command,
};

#[test]
fn final_attempt_sets_mtu_before_up_and_releases_once() {
    const CHILD: &str = "OPENAPE_TEST_FAKE_VCAN";
    if env::var_os(CHILD).is_some() {
        let dir = env::current_dir().unwrap();
        assert_eq!(env::var_os("PATH").unwrap(), dir.as_os_str());
        assert!(dir.join("ip").is_file());
        let guard = VcanGuard::create_fd("retrylimit").expect("第十次创建应成功");
        let name = guard.name().to_string();
        drop(guard);
        let log = fs::read_to_string("calls").unwrap();
        let mut calls = log.lines();
        let mut names = std::collections::HashSet::new();
        for attempt in 1..=10 {
            let name = calls
                .clone()
                .next()
                .unwrap()
                .split_whitespace()
                .nth(2)
                .unwrap();
            assert!(name.len() <= 15 && names.insert(name));
            assert_eq!(calls.next().unwrap(), format!("link add {name} type vcan"));
            if attempt == 1 {
                // 首次 add 冲突，不能查询后冒用、修改或删除该接口。
                continue;
            }
            assert_eq!(calls.next().unwrap(), format!("link set {name} mtu 72"));
            if attempt < 10 {
                assert_eq!(calls.next().unwrap(), format!("link del {name}"));
            }
        }
        assert_eq!(calls.next().unwrap(), format!("link set {name} up"));
        assert_eq!(calls.next().unwrap(), format!("link del {name}"));
        assert_eq!(calls.next(), None);
        return;
    }
    let dir = env::temp_dir().join(format!(
        "openape-retry-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let ip = dir.join("ip");
    fs::write(
        &ip,
        r#"#!/bin/sh
echo "$*" >> calls
case "$2:$4" in
add:type)
  if [ ! -f occupied ]; then : > occupied; exit 2; fi
  exit 0 ;;
show:|del:|set:up) exit 0 ;;
set:mtu)
  n=0
  if [ -f count ]; then read -r n < count; fi
  n=$((n+1))
  echo "$n" > count
  [ "$n" = 9 ]
  ;;

*) exit 2 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&ip, fs::Permissions::from_mode(0o700)).unwrap();
    let output = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "final_attempt_sets_mtu_before_up_and_releases_once",
        ])
        .current_dir(&dir)
        .env("PATH", env::join_paths([&dir]).unwrap())
        .env(CHILD, "1")
        .output()
        .unwrap();
    let ran = dir.join("calls").is_file();
    fs::remove_dir_all(&dir).unwrap();
    assert!(ran && output.status.success(), "{output:?}");
}
