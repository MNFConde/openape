//! P10.22a 迁移对照。固定旧容器、MF4 和可见数值，忽略导出目录名及生成时间。
use openape_desktop_source::{
    archive::{ExperimentArchive, ExperimentInfo},
    portable::{DependencyKind, ExportPurpose, PortableProject},
    recording::{open_playback, save_window_with_unit},
    report::export_replay,
};
use openape_format_mf4::Reader;
use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
};

type TestResult = Result<(), Box<dyn Error>>;

const LEGACY: &[u8] = include_bytes!("../../../fixtures/mf4/legacy-3.8.mf4");
const GOLDEN: &[u8] = include_bytes!("../../../fixtures/mf4/golden.minimal.mf4");
const SPEED: [(u64, f64); 5] = [
    (0, 10.),
    (100_000, 20.5),
    (200_000, -3.25),
    (300_000, 0.),
    (400_000, 99.),
];

struct Scratch(PathBuf);
impl Scratch {
    fn new(case: &str) -> std::io::Result<Self> {
        let root = std::env::temp_dir().join("openape-file-compatibility");
        fs::create_dir_all(&root)?;
        for index in 0..1024 {
            let dir = root.join(format!("{case}-{}-{index}", std::process::id()));
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::other("无法隔离测试目录"))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// 旧包不经过当前编码器，防止编解码同步漂移仍能通过往返测试。
const CONFIG: &str = "schema_version = 2\ndbc = \"dependencies/car.dbc\"\n";
const DBC: &[u8] = include_bytes!("../../../fixtures/dbc/typical.dbc");
const DEP: &str = "dependencies/car.dbc";
fn legacy_package() -> Result<Vec<u8>, std::num::TryFromIntError> {
    let manifest = br#"{
        "schema_version":1,
        "config":{"size":48,"sha256":"113a7ecfe2ae1293a870fd139f2a50c1abd17b2d55ee5d82570d86ce13e748bb"},
        "files":[{"path":"dependencies/car.dbc","kind":"dbc","size":428,
        "sha256":"2735a056a27fadcfee46be25ba706d219e0657edd239c37cd00f467aa04d9640"}]
    }"#;
    let size = u32::try_from(manifest.len())?.to_le_bytes();
    Ok([
        b"OPENAPE\0".as_slice(),
        &size,
        manifest,
        CONFIG.as_bytes(),
        DBC,
    ]
    .concat())
}

#[test]
fn v1_project_upgrades_without_accepting_corrupt_dependency() -> TestResult {
    let mut bytes = legacy_package()?;
    let project = PortableProject::decode(&bytes)?;
    assert_eq!(project.purpose, ExportPurpose::FullMigration);
    assert_eq!((project.schema_version, project.purpose_version), (2, 1));
    assert_eq!(project.config, CONFIG);
    assert_eq!(PortableProject::decode(&project.encode()?)?, project);
    *bytes.last_mut().ok_or("空工程包")? ^= 1;
    assert!(PortableProject::decode(&bytes).is_err());

    Ok(())
}

fn assert_two_channels(path: &Path) -> TestResult {
    let rows = Reader::open(path)?.rows()?;
    assert_eq!(rows.len(), SPEED.len());
    for ((row, (time, speed)), throttle) in rows.iter().zip(SPEED).zip([0., 12.5, 45., 8., 100.]) {
        assert_eq!(row.timestamp_us, time);
        assert_eq!(row.values, [speed, throttle]);
    }
    // 单轨入口不得将多通道文件静默截成第一列。
    assert!(open_playback(path).is_err());
    Ok(())
}

#[test]
fn legacy_package_and_both_mf4_generations_survive_archiving() -> TestResult {
    let scratch = Scratch::new("archive")?;
    let project = PortableProject::decode(&legacy_package()?)?;
    let mut archive = ExperimentArchive::new(ExperimentInfo::new("bench", "idle", "compat"))?;
    archive.add_project(&project)?;
    archive.add_recording("old.mf4", LEGACY)?;
    archive.add_recording("new.mf4", GOLDEN)?;
    let dir = scratch.0.join("offline");
    archive.export(&dir)?;
    let check = ExperimentArchive::verify(&dir)?;
    assert!(check.ok(), "{check:?}");
    assert!(!check.reproducible_ok());
    assert_eq!(check.recordings.len(), 2);
    let reopened = ExperimentArchive::open(&dir)?;
    assert_eq!(
        reopened.file("project.toml").ok_or("缺配置")?.bytes,
        CONFIG.as_bytes()
    );
    let dependency = reopened.file(DEP).ok_or("缺依赖")?;
    assert_eq!(dependency.dependency_kind(), Some(DependencyKind::Dbc));
    assert_eq!(dependency.bytes, DBC);
    for (name, original) in [
        ("recordings/old.mf4", LEGACY),
        ("recordings/new.mf4", GOLDEN),
    ] {
        assert_eq!(reopened.file(name).ok_or("缺录制原件")?.bytes, original);
        let summary = check
            .recordings
            .iter()
            .find(|item| item.path == name)
            .ok_or("缺录制摘要")?;
        assert_eq!(summary.channels, ["engine_speed", "throttle"]);
        assert_eq!(summary.units, ["", ""]);
        assert_eq!(
            (summary.rows, summary.first_time_us, summary.last_time_us),
            (5, Some(0), Some(400_000))
        );
        let path = dir.join(&summary.path);
        assert_two_channels(&path)?;
    }
    // 内容等价的另一代 MF4 也不能替换原始证据。
    fs::write(dir.join("recordings/old.mf4"), GOLDEN)?;
    let changed = ExperimentArchive::verify(&dir)?;
    assert!(
        changed
            .tampered
            .iter()
            .any(|issue| issue.path == "recordings/old.mf4")
    );
    assert!(ExperimentArchive::open(&dir).is_err());
    Ok(())
}

#[test]
fn speed_projection_keeps_values_units_and_chart_geometry() -> TestResult {
    let scratch = Scratch::new("speed")?;
    let saved = save_window_with_unit(&scratch.0, "speed", &SPEED, "km/h")?;
    let dir = export_replay(&[saved.path], &scratch.0)?;
    let check = ExperimentArchive::verify(&dir)?;
    assert!(check.ok(), "{check:?}");
    let [summary] = check.recordings.as_slice() else {
        return Err("预期单轨".into());
    };
    assert_eq!(summary.units, ["km/h"]);
    let tracks = open_playback(&dir.join(&summary.path))?;
    let [track] = tracks.as_slice() else {
        return Err("预期单轨回放".into());
    };
    assert_eq!((track.id.as_str(), track.unit.as_str()), ("speed", "km/h"));
    assert_eq!(track.points, SPEED);
    let report = dir.join("report");
    let csv = fs::read_to_string(report.join("report.csv"))?;
    let rows: Vec<_> = csv.lines().skip(1).collect();
    assert_eq!(rows.len(), SPEED.len());
    for (row, (time, value)) in rows.iter().zip(SPEED) {
        assert_eq!(
            *row,
            format!(
                "track-001,window.mf4,speed,km/h,km/h,{time},{},{value},0,ok,original_time",
                time as f64 / 1_000_000.
            )
        );
    }
    let stats = fs::read_to_string(report.join("summary.csv"))?;
    assert_eq!(
        stats.lines().skip(1).collect::<Vec<_>>(),
        [
            "track-001,window.mf4,speed,km/h,km/h,5,5,0,1.000000,100.0%,0,400000,0,-3.25,99,25.25,37.799471,10,5,5,original_time"
        ]
    );
    let svg = fs::read_to_string(report.join("track-001-time.svg"))?;
    let doc = roxmltree::Document::parse(&svg)?;
    assert!(
        svg.contains("原始时标 [s]") && svg.contains("speed [km/h]"),
        "{svg}"
    );
    // 3f3b0bb 的绘图区与两端 5% 留白，锁定到导出精度，不比较 SVG 样式。
    let lines: Vec<_> = doc
        .descendants()
        .filter(|node| node.has_tag_name("polyline"))
        .filter_map(|node| node.attribute("points"))
        .collect();
    assert_eq!(
        lines,
        ["117.73,390.33 306.36,353.92 495.00,436.27 683.64,425.00 872.27,81.73"]
    );
    Ok(())
}
