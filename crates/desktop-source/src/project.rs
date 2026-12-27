//! 工程内 UI 配置不进入采集 RPC，依赖文件只在显式打开工程时交给独立侧车。
use crate::portable::{CONFIG_FILE, DEPENDENCY_FIELDS, PortableProject};
use openape_workbench::Workbench;
use serde::{Deserialize, Serialize};
use std::{num::NonZeroUsize, path::Path};

/// 保存页名、有序选量、显式共轴组及各通道标定量符号，不保存采集历史。
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    active: usize,
    pages: Vec<(String, Vec<String>)>,
    #[serde(default, alias = "shared_members")]
    shared: Vec<Vec<String>>,
    #[serde(default)]
    calibrations_a: Vec<Vec<String>>,
    #[serde(default)]
    calibrations_b: Vec<Vec<String>>,
}
impl Layout {
    /// 对当前工作台取轻量快照。
    pub fn capture(data: &Workbench) -> Self {
        Self {
            active: data.active_page(),
            pages: data
                .page_members()
                .map(|(n, s)| (n.to_owned(), s.to_vec()))
                .collect(),
            shared: data
                .page_shared_members()
                .map(|(_, s)| s.to_vec())
                .collect(),
            calibrations_a: data
                .page_calibration_members()
                .map(|(_, a, _)| a.to_vec())
                .collect(),
            calibrations_b: data
                .page_calibration_members()
                .map(|(_, _, b)| b.to_vec())
                .collect(),
        }
    }
    /// 从工程恢复分页，旧工程默认单页。
    pub fn parse(config: &str) -> Result<Self, String> {
        let mut table = toml::from_str::<toml::Table>(config).map_err(|e| e.to_string())?;
        let mut model = Workbench::new(NonZeroUsize::MIN);
        if let Some(value) = table.remove("workbench") {
            let layout: Self = value
                .try_into()
                .map_err(|e: toml::de::Error| e.to_string())?;
            let Self {
                active,
                pages,
                shared,
                calibrations_a,
                calibrations_b,
            } = layout;
            model.restore_pages_with_shared_and_calibrations(
                pages,
                shared,
                calibrations_a,
                calibrations_b,
                active,
            )?;
        }
        Ok(Self::capture(&model))
    }
    /// 将布局原子应用到现有模型。
    pub fn restore(self, data: &mut Workbench) -> Result<(), String> {
        let Self {
            active,
            pages,
            shared,
            calibrations_a,
            calibrations_b,
        } = self;
        data.restore_pages_with_shared_and_calibrations(
            pages,
            shared,
            calibrations_a,
            calibrations_b,
            active,
        )
    }
    /// 合并 UI 部分并内嵌依赖。
    pub fn pack(&self, config: &str, base: &Path) -> Result<PortableProject, String> {
        let mut model = Workbench::new(NonZeroUsize::MIN);
        self.clone().restore(&mut model)?;
        let mut table = toml::from_str::<toml::Table>(config).map_err(|e| e.to_string())?;
        table.insert(
            "workbench".into(),
            toml::Value::try_from(self).map_err(|e| e.to_string())?,
        );
        PortableProject::pack_config(&toml::to_string(&table).map_err(|e| e.to_string())?, base)
    }
}

/// 校验布局和包内依赖后才发布文件，保留相对引用以便目录移动后重新打开。
pub fn extract(package: &Path, destination: &Path) -> Result<(), String> {
    let contents = PortableProject::read(package)?;
    Layout::parse(&contents.config)?;
    super::portable::dependency_config(&contents, None)?;
    contents.materialize(destination)?;
    Ok(())
}

/// 已提取的工程，显式打开时构造侧车参数。
#[derive(Clone)]
pub struct Project {
    /// 原始配置供编辑和再次导出。
    pub config: String,
    /// 工况与选量。
    pub layout: Layout,
    /// 只传递本地配置和已提取的依赖文件。
    pub args: Vec<String>,
}
impl Project {
    /// 只接受工程目录内的文件，拒绝导入完成后被篡改的越界引用。
    pub fn open(dir: &Path) -> Result<Self, String> {
        let dir = dir.canonicalize().map_err(|e| e.to_string())?;
        let path = dir.join(CONFIG_FILE);
        let config = super::portable::read_config_file(&path)?;
        let table = toml::from_str::<toml::Table>(&config).map_err(|e| e.to_string())?;
        let mut args = vec!["--config".into(), path.to_string_lossy().into_owned()];
        for (key, _) in DEPENDENCY_FIELDS {
            if let Some(value) = table.get(key) {
                let file = dir
                    .join(value.as_str().ok_or_else(|| format!("{key} 路径无效"))?)
                    .canonicalize()
                    .map_err(|e| format!("{key}：{e}"))?;
                if !file.starts_with(&dir) || !file.is_file() {
                    return Err(format!("{key} 不在工程目录中"));
                }
                args.extend([format!("--{key}"), file.to_string_lossy().into_owned()]);
            }
        }
        let layout = Layout::parse(&config)?;
        Ok(Self {
            config,
            layout,
            args,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::portable::{DependencyKind, PortableFile};
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static SERIAL: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "openape-project-{label}-{}-{}",
                std::process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn shared_references_round_trip_before_first_sample() {
        let mut data = Workbench::new(NonZeroUsize::MIN);
        data.restore_pages(
            vec![
                ("低速".into(), vec!["a".into()]),
                ("高速".into(), vec!["b".into(), "a".into()]),
            ],
            1,
        )
        .unwrap();
        let pack = Layout::capture(&data)
            .pack("schema_version=1", Path::new("."))
            .unwrap();
        let bytes = pack.encode().unwrap();
        let mut restored = Workbench::new(NonZeroUsize::MIN);
        Layout::parse(&PortableProject::decode(&bytes).unwrap().config)
            .unwrap()
            .restore(&mut restored)
            .unwrap();
        restored.reset_stream();
        assert_eq!(restored.selected(), ["b", "a"]);
        assert!(restored.show_page(0));
        assert_eq!(restored.selected(), ["a"]);
        assert!(
            restored
                .restore_pages(vec![("x".into(), vec!["a".into(), "a".into()])], 0)
                .is_err()
        );
        assert_eq!(restored.selected(), ["a"]);
    }

    #[test]
    fn shared_groups_round_trip_and_legacy_layout_defaults_empty() {
        let mut data = Workbench::new(NonZeroUsize::MIN);
        data.restore_pages_with_shared(
            vec![
                ("低速".into(), vec!["a".into(), "b".into()]),
                ("高速".into(), vec!["b".into(), "a".into()]),
            ],
            vec![vec!["a".into()], vec!["b".into(), "a".into()]],
            1,
        )
        .unwrap();
        let pack = Layout::capture(&data)
            .pack("schema_version=1", Path::new("."))
            .unwrap();
        let config = PortableProject::decode(&pack.encode().unwrap())
            .unwrap()
            .config;
        let mut restored = Workbench::new(NonZeroUsize::MIN);
        Layout::parse(&config)
            .unwrap()
            .restore(&mut restored)
            .unwrap();
        assert_eq!(restored.active_page(), 1);
        assert_eq!(restored.selected(), ["b", "a"]);
        assert_eq!(restored.shared_members(), ["b", "a"]);
        assert!(restored.show_page(0));
        assert_eq!(restored.shared_members(), ["a"]);

        let legacy = r#"
schema_version = 1
[workbench]
active = 0
pages = [["旧页", ["a", "b"]]]
"#;
        let parsed = Layout::parse(legacy).unwrap();
        assert_eq!(parsed.shared, vec![Vec::<String>::new()]);
        assert_eq!(parsed.calibrations_a, vec![Vec::<String>::new()]);
        assert_eq!(parsed.calibrations_b, vec![Vec::<String>::new()]);
        let mut old = Workbench::new(NonZeroUsize::MIN);
        parsed.restore(&mut old).unwrap();
        assert_eq!(old.selected(), ["a", "b"]);
        assert!(old.shared_members().is_empty());
        assert!(old.page_calibrations("A").is_empty());
        assert!(old.page_calibrations("B").is_empty());
    }

    #[test]
    fn invalid_shared_layout_is_rejected_before_atomic_restore() {
        let mut data = Workbench::new(NonZeroUsize::MIN);
        data.restore_pages_with_shared(
            vec![("旧页".into(), vec!["a".into(), "b".into()])],
            vec![vec!["a".into()]],
            0,
        )
        .unwrap();
        let invalid = [
            Layout {
                active: 0,
                pages: vec![("新页".into(), vec!["a".into()])],
                shared: vec![vec![], vec![]],
                calibrations_a: Vec::new(),
                calibrations_b: Vec::new(),
            },
            Layout {
                active: 0,
                pages: vec![("新页".into(), vec!["a".into()])],
                shared: vec![vec!["b".into()]],
                calibrations_a: Vec::new(),
                calibrations_b: Vec::new(),
            },
            Layout {
                active: 0,
                pages: vec![("新页".into(), vec!["a".into(), "b".into()])],
                shared: vec![vec!["a".into(), "a".into()]],
                calibrations_a: Vec::new(),
                calibrations_b: Vec::new(),
            },
        ];
        for layout in invalid {
            assert!(layout.restore(&mut data).is_err());
            assert_eq!(data.page_names().collect::<Vec<_>>(), ["旧页"]);
            assert_eq!(data.selected(), ["a", "b"]);
            assert_eq!(data.shared_members(), ["a"]);
        }
        assert!(
            data.restore_pages_with_shared(
                vec![
                    ("甲".into(), vec!["a".into()]),
                    ("乙".into(), vec!["b".into()]),
                ],
                vec![vec!["a".into()], vec!["a".into()]],
                0,
            )
            .is_err()
        );
        assert_eq!(data.selected(), ["a", "b"]);
        assert_eq!(data.shared_members(), ["a"]);
        assert!(
            Layout::parse(
                r#"
schema_version = 1
[workbench]
active = 0
pages = [["新页", ["a"]]]
shared = [["missing"]]
"#
            )
            .is_err()
        );
    }

    #[test]
    fn page_calibrations_round_trip_and_legacy_layout_defaults_empty() {
        let mut data = Workbench::new(NonZeroUsize::MIN);
        data.restore_pages_with_shared_and_calibrations(
            vec![
                ("低速".into(), vec!["a".into(), "b".into()]),
                ("高速".into(), vec!["b".into()]),
            ],
            vec![vec!["a".into()], Vec::new()],
            vec![vec!["cal_a".into(), "cal_b".into()], Vec::new()],
            vec![Vec::new(), vec!["cal_c".into(), "cal_a".into()]],
            1,
        )
        .unwrap();
        let pack = Layout::capture(&data)
            .pack("schema_version=1", Path::new("."))
            .unwrap();
        let config = PortableProject::decode(&pack.encode().unwrap())
            .unwrap()
            .config;
        assert!(config.contains("calibrations_a"));
        assert!(config.contains("calibrations_b"));
        let mut restored = Workbench::new(NonZeroUsize::MIN);
        Layout::parse(&config)
            .unwrap()
            .restore(&mut restored)
            .unwrap();
        assert_eq!(restored.active_page(), 1);
        assert!(restored.page_calibrations("A").is_empty());
        assert_eq!(restored.page_calibrations("B"), ["cal_c", "cal_a"]);
        assert!(restored.show_page(0));
        assert_eq!(restored.page_calibrations("A"), ["cal_a", "cal_b"]);
        assert!(restored.page_calibrations("B").is_empty());

        let legacy = r#"
schema_version = 1
[workbench]
active = 0
pages = [["旧页", ["a", "b"]], ["第二页", ["b"]]]
"#;
        let parsed = Layout::parse(legacy).unwrap();
        assert_eq!(
            parsed.calibrations_a,
            vec![Vec::<String>::new(), Vec::<String>::new()]
        );
        assert_eq!(
            parsed.calibrations_b,
            vec![Vec::<String>::new(), Vec::<String>::new()]
        );
        let mut old = Workbench::new(NonZeroUsize::MIN);
        parsed.restore(&mut old).unwrap();
        assert!(old.page_calibrations("A").is_empty());
        assert!(old.page_calibrations("B").is_empty());
        assert!(old.show_page(1));
        assert!(old.page_calibrations("A").is_empty());
    }

    #[test]
    fn invalid_calibration_layout_is_rejected_before_atomic_restore() {
        let mut data = Workbench::new(NonZeroUsize::MIN);
        data.restore_pages_with_shared_and_calibrations(
            vec![("旧页".into(), vec!["a".into()])],
            vec![Vec::new()],
            vec![vec!["old_a".into()]],
            vec![vec!["old_b".into()]],
            0,
        )
        .unwrap();
        let too_many: Vec<String> = (0..257).map(|index| format!("cal_{index}")).collect();
        let invalid = [
            Layout {
                active: 0,
                pages: vec![("新页".into(), vec!["a".into()])],
                shared: Vec::new(),
                calibrations_a: vec![Vec::new(), Vec::new()],
                calibrations_b: vec![Vec::new()],
            },
            Layout {
                active: 0,
                pages: vec![("新页".into(), vec!["a".into()])],
                shared: Vec::new(),
                calibrations_a: vec![vec!["a".into(), "a".into()]],
                calibrations_b: vec![Vec::new()],
            },
            Layout {
                active: 0,
                pages: vec![("新页".into(), vec!["a".into()])],
                shared: Vec::new(),
                calibrations_a: vec![too_many],
                calibrations_b: vec![Vec::new()],
            },
            Layout {
                active: 0,
                pages: vec![("新页".into(), vec!["a".into()])],
                shared: Vec::new(),
                calibrations_a: vec![vec!["bad=symbol".into()]],
                calibrations_b: vec![Vec::new()],
            },
        ];
        for layout in invalid {
            assert!(layout.restore(&mut data).is_err());
            assert_eq!(data.page_names().collect::<Vec<_>>(), ["旧页"]);
            assert_eq!(data.selected(), ["a"]);
            assert_eq!(data.page_calibrations("A"), ["old_a"]);
            assert_eq!(data.page_calibrations("B"), ["old_b"]);
        }
        assert!(
            Layout::parse(
                r#"
schema_version = 1
[workbench]
active = 0
pages = [["新页", ["a"]]]
calibrations_a = [["dup", "dup"]]
calibrations_b = [[]]
"#
            )
            .is_err()
        );
    }

    #[test]
    fn calibration_layout_restore_keeps_live_history() {
        use openape_workbench::{Event, Point, Raw};

        let mut data = Workbench::new(NonZeroUsize::MIN);
        data.apply(Event::Value(
            "a".into(),
            Point {
                time_us: 1,
                raw: Raw::Can(1),
                value: 2.0,
            },
        ));
        data.apply(Event::DaqReceived);
        Layout {
            active: 0,
            pages: vec![("新页".into(), vec!["a".into()])],
            shared: Vec::new(),
            calibrations_a: vec![vec!["cal_a".into()]],
            calibrations_b: vec![vec!["cal_b".into()]],
        }
        .restore(&mut data)
        .unwrap();
        assert_eq!(data.table().row_count(), 1);
        assert_eq!(data.curve("a").unwrap().len(), 1);
        assert_eq!(data.counts(), (1, 0));
        assert_eq!(data.page_calibrations("A"), ["cal_a"]);
        assert_eq!(data.page_calibrations("B"), ["cal_b"]);
    }

    #[test]
    fn extracted_project_keeps_relative_dependencies_and_reopens_after_move() {
        let root = TempDir::new("move");
        let config = r#"schema_version = 1
a2l = "dependencies/ecu.a2l"
dbc = "dependencies/car.dbc"
elf = "dependencies/ecu.elf"

[workbench]
active = 1
pages = [["低速", ["A/rpm", "can:rpm"]], ["高速", ["B/rpm", "A/rpm"]]]
shared = [[], ["B/rpm"]]
calibrations_a = [["cal_a"], ["cal_b"]]
calibrations_b = [[], ["cal_c"]]
"#;
        let package = PortableProject::new(
            config,
            vec![
                PortableFile::new(
                    "dependencies/ecu.a2l",
                    DependencyKind::A2l,
                    b"ASAP2".to_vec(),
                ),
                PortableFile::new(
                    "dependencies/car.dbc",
                    DependencyKind::Dbc,
                    b"VERSION \"\"\n".to_vec(),
                ),
                PortableFile::new(
                    "dependencies/ecu.elf",
                    DependencyKind::Elf,
                    vec![0x7f, b'E', b'L', b'F'],
                ),
            ],
        )
        .unwrap();
        let package_path = root.path().join("project.openape");
        package.export(&package_path).unwrap();

        let target = root.path().join("imported");
        extract(&package_path, &target).unwrap();
        assert_eq!(
            fs::read_to_string(target.join(CONFIG_FILE)).unwrap(),
            config
        );
        let target = target.canonicalize().unwrap();
        let opened = Project::open(&target).unwrap();
        assert_eq!(opened.config, config);
        assert_eq!(opened.args[0], "--config");
        assert_eq!(
            Path::new(&opened.args[1]),
            target.join(CONFIG_FILE).as_path()
        );
        for (flag, name) in [
            ("--a2l", "ecu.a2l"),
            ("--dbc", "car.dbc"),
            ("--elf", "ecu.elf"),
        ] {
            let index = opened.args.iter().position(|arg| arg == flag).unwrap();
            let expected = target.join("dependencies").join(name);
            assert_eq!(Path::new(&opened.args[index + 1]), expected.as_path());
        }

        let mut restored = Workbench::new(NonZeroUsize::MIN);
        opened.layout.restore(&mut restored).unwrap();
        assert_eq!(restored.active_page(), 1);
        assert_eq!(restored.selected(), ["B/rpm", "A/rpm"]);
        assert_eq!(restored.shared_members(), ["B/rpm"]);
        assert_eq!(restored.page_calibrations("B"), ["cal_c"]);
        assert!(restored.show_page(0));
        assert_eq!(restored.selected(), ["A/rpm", "can:rpm"]);
        assert_eq!(restored.page_calibrations("A"), ["cal_a"]);

        let moved = root.path().join("moved");
        fs::rename(&target, &moved).unwrap();
        let moved = moved.canonicalize().unwrap();
        let reopened = Project::open(&moved).unwrap();
        assert_eq!(reopened.layout.active, 1);
        let index = reopened.args.iter().position(|arg| arg == "--a2l").unwrap();
        assert_eq!(
            Path::new(&reopened.args[index + 1]),
            moved.join("dependencies/ecu.a2l").as_path()
        );
    }

    #[test]
    fn extract_rejects_invalid_layout_and_dependency_references_without_touching_target() {
        let root = TempDir::new("reject");
        let embedded = || {
            PortableFile::new(
                "dependencies/ecu.a2l",
                DependencyKind::A2l,
                b"ASAP2".to_vec(),
            )
        };
        let cases = [
            (
                "layout",
                PortableProject::new(
                    "schema_version = 1\n[workbench]\nactive = 0\npages = []\n",
                    Vec::new(),
                )
                .unwrap(),
            ),
            (
                "missing",
                PortableProject::new(
                    "schema_version = 1\na2l = \"dependencies/missing.a2l\"\n",
                    vec![embedded()],
                )
                .unwrap(),
            ),
            (
                "escape",
                PortableProject::new(
                    "schema_version = 1\na2l = \"../outside.a2l\"\n",
                    vec![embedded()],
                )
                .unwrap(),
            ),
        ];
        for (name, package) in cases {
            let package_path = root.path().join(format!("{name}.openape"));
            package.export(&package_path).unwrap();
            let target = root.path().join(format!("target-{name}"));
            fs::create_dir(&target).unwrap();
            assert!(extract(&package_path, &target).is_err(), "{name}");
            assert!(
                fs::read_dir(&target).unwrap().next().is_none(),
                "{name} 目标必须保持为空"
            );
        }
        let leftovers: Vec<_> = fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().starts_with(".openape-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn pack_rejects_invalid_layout() {
        let invalid = Layout {
            active: 0,
            pages: vec![
                ("重复".into(), vec!["a".into()]),
                ("重复".into(), Vec::new()),
            ],
            shared: Vec::new(),
            calibrations_a: Vec::new(),
            calibrations_b: Vec::new(),
        };
        let error = invalid
            .pack("schema_version = 1", Path::new("."))
            .unwrap_err();
        assert!(error.contains("重复"), "{error}");
    }

    #[test]
    fn legacy_project_without_workbench_restores_one_empty_page() {
        let layout = Layout::parse("schema_version = 1\n").unwrap();
        let mut restored = Workbench::new(NonZeroUsize::MIN);
        layout.restore(&mut restored).unwrap();
        assert_eq!(restored.page_names().collect::<Vec<_>>(), ["工况 1"]);
        assert!(restored.selected().is_empty());
        assert!(restored.shared_members().is_empty());
        assert!(restored.page_calibrations("A").is_empty());
        assert!(restored.page_calibrations("B").is_empty());
    }
}
