use std::{
    collections::HashMap,
    fmt, fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use openape_workbench::WorkspaceView;

use super::layout::{ControllerSnapshot, DockSide, FloatRect, NativePlacement, Surface};

pub(super) const FILE_NAME: &str = "desktop-layout.v1";
const HEADER: &str = "openape-desktop-layout=1";
const MAX_LAYOUT_BYTES: usize = 16 * 1024;
const MAX_COORDINATE: f32 = 1_000_000.;
const MAX_DISPLAY_KEY_BYTES: usize = 128;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Snapshot {
    pub view: WorkspaceView,
    pub chart_hidden: bool,
    pub main: NativePlacement,
    pub layout: ControllerSnapshot,
    pub native: NativePlacement,
}

#[derive(Debug)]
pub(super) enum StoreError {
    Io(io::Error),
    Invalid(&'static str),
    UnsupportedVersion,
}

impl fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(formatter),
            Self::Invalid(reason) => formatter.write_str(reason),
            Self::UnsupportedVersion => formatter.write_str("不支持的桌面布局版本"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Invalid(_) | Self::UnsupportedVersion => None,
        }
    }
}

impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

// 便携工程的有效参数与 Host::start 一致。布局缺省使用 LocalAppData，任务随 daemon。
pub(super) fn history_dir(project: Option<&openape_desktop_source::project::Project>) -> PathBuf {
    match project {
        Some(project) => state_dir_from_args(&project.args),
        None => state_dir_from_args(std::env::args().skip(1)),
    }
    .unwrap_or_else(|| std::env::temp_dir().join("openape"))
}

pub(super) fn state_dir_from_args<I, S>(args: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut args = args.into_iter();
    let mut selected = None;
    while let Some(argument) = args.next() {
        let argument = argument.as_ref();
        if argument == "--state-dir" {
            if let Some(value) = args.next() {
                let value = value.as_ref();
                if !value.is_empty() {
                    selected = Some(PathBuf::from(value));
                }
            }
        } else if let Some(value) = argument
            .strip_prefix("--state-dir=")
            .filter(|value| !value.is_empty())
        {
            selected = Some(PathBuf::from(value));
        }
    }
    selected
}

pub(super) fn load(state_dir: &Path) -> Result<Option<Snapshot>, StoreError> {
    let path = state_dir.join(FILE_NAME);
    let metadata = match fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file() {
        return Err(StoreError::Invalid("桌面布局路径不是普通文件"));
    }
    if metadata.len() > MAX_LAYOUT_BYTES as u64 {
        return Err(StoreError::Invalid("桌面布局文件超过大小限制"));
    }
    let contents = fs::read_to_string(path)?;
    parse(&contents).map(Some)
}

pub(super) fn save(state_dir: &Path, snapshot: &Snapshot) -> Result<(), StoreError> {
    let contents = encode(snapshot)?;
    fs::create_dir_all(state_dir)?;
    let target = state_dir.join(FILE_NAME);
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temporary = state_dir.join(format!(".{FILE_NAME}.{}.{serial}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)?;
    let result = (|| -> io::Result<()> {
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, &target)
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(error.into());
    }
    Ok(())
}

fn encode(snapshot: &Snapshot) -> Result<String, StoreError> {
    validate_snapshot(snapshot)?;
    let mut output = String::new();
    output.push_str(HEADER);
    output.push('\n');
    push_field(&mut output, "view", view_name(snapshot.view));
    push_field(
        &mut output,
        "chart_hidden",
        if snapshot.chart_hidden {
            "true"
        } else {
            "false"
        },
    );
    push_field(
        &mut output,
        "dock_side",
        dock_side_name(snapshot.layout.dock_side),
    );
    push_field(
        &mut output,
        "surface",
        surface_name(snapshot.layout.surface),
    );
    push_placement(&mut output, "main", &snapshot.main);
    if let Some(rect) = snapshot.layout.floating {
        push_rect(&mut output, "floating", rect);
    }
    push_placement(&mut output, "native", &snapshot.native);
    Ok(output)
}

fn parse(contents: &str) -> Result<Snapshot, StoreError> {
    let mut lines = contents.lines();
    let header = lines
        .next()
        .ok_or(StoreError::Invalid("桌面布局文件为空"))?;
    if header != HEADER {
        return if header.starts_with("openape-desktop-layout=") {
            Err(StoreError::UnsupportedVersion)
        } else {
            Err(StoreError::Invalid("桌面布局文件头无效"))
        };
    }

    let mut fields = HashMap::new();
    for line in lines {
        if line.is_empty() {
            return Err(StoreError::Invalid("桌面布局包含空行"));
        }
        let (key, value) = line
            .split_once('=')
            .ok_or(StoreError::Invalid("桌面布局字段格式无效"))?;
        let canonical = canonical_key(key).ok_or(StoreError::Invalid("桌面布局包含未知字段"))?;
        if fields.insert(canonical, value).is_some() {
            return Err(StoreError::Invalid("桌面布局字段重复"));
        }
    }

    let view = parse_view(required(&fields, "view")?)?;
    let chart_hidden = parse_bool(required(&fields, "chart_hidden")?)?;
    let dock_side = parse_dock_side(required(&fields, "dock_side")?)?;
    let surface = parse_surface(required(&fields, "surface")?)?;
    let main = parse_placement(
        &fields,
        "main.display",
        ["main.x", "main.y", "main.width", "main.height"],
    )?;
    let floating = parse_rect(
        &fields,
        [
            "floating.x",
            "floating.y",
            "floating.width",
            "floating.height",
        ],
    )?;
    if surface == Surface::Floating && floating.is_none() {
        return Err(StoreError::Invalid("浮动布局缺少矩形"));
    }
    let native = parse_placement(
        &fields,
        "native.display",
        ["native.x", "native.y", "native.width", "native.height"],
    )?;
    let snapshot = Snapshot {
        view,
        chart_hidden,
        main,
        layout: ControllerSnapshot {
            dock_side,
            surface,
            floating,
        },
        native,
    };
    validate_snapshot(&snapshot)?;
    Ok(snapshot)
}

fn canonical_key(key: &str) -> Option<&'static str> {
    Some(match key {
        "view" => "view",
        "chart_hidden" => "chart_hidden",
        "dock_side" => "dock_side",
        "surface" => "surface",
        "main.display" => "main.display",
        "main.x" => "main.x",
        "main.y" => "main.y",
        "main.width" => "main.width",
        "main.height" => "main.height",
        "floating.x" => "floating.x",
        "floating.y" => "floating.y",
        "floating.width" => "floating.width",
        "floating.height" => "floating.height",
        "native.display" => "native.display",
        "native.x" => "native.x",
        "native.y" => "native.y",
        "native.width" => "native.width",
        "native.height" => "native.height",
        _ => return None,
    })
}

fn required<'a>(
    fields: &HashMap<&'static str, &'a str>,
    key: &'static str,
) -> Result<&'a str, StoreError> {
    fields
        .get(key)
        .copied()
        .ok_or(StoreError::Invalid("桌面布局缺少必填字段"))
}

fn parse_placement(
    fields: &HashMap<&'static str, &str>,
    display_key: &'static str,
    rect_keys: [&'static str; 4],
) -> Result<NativePlacement, StoreError> {
    let display = fields.get(display_key).copied();
    if let Some(display) = display {
        validate_display(display)?;
    }
    Ok(NativePlacement {
        display: display.map(str::to_owned),
        rect: parse_rect(fields, rect_keys)?,
    })
}

fn parse_rect(
    fields: &HashMap<&'static str, &str>,
    keys: [&'static str; 4],
) -> Result<Option<FloatRect>, StoreError> {
    let mut present = 0;
    for key in keys {
        if fields.contains_key(key) {
            present += 1;
        }
    }
    if present == 0 {
        return Ok(None);
    }
    if present != keys.len() {
        return Err(StoreError::Invalid("桌面布局矩形字段不完整"));
    }
    let rect = FloatRect {
        x: parse_number(required(fields, keys[0])?)?,
        y: parse_number(required(fields, keys[1])?)?,
        width: parse_number(required(fields, keys[2])?)?,
        height: parse_number(required(fields, keys[3])?)?,
    };
    validate_rect(rect)?;
    Ok(Some(rect))
}

fn parse_number(value: &str) -> Result<f32, StoreError> {
    let number = value
        .parse::<f32>()
        .map_err(|_| StoreError::Invalid("桌面布局数值无效"))?;
    if !number.is_finite() || number.abs() > MAX_COORDINATE {
        return Err(StoreError::Invalid("桌面布局数值超出范围"));
    }
    Ok(number)
}

fn parse_view(value: &str) -> Result<WorkspaceView, StoreError> {
    match value {
        "observation" => Ok(WorkspaceView::Observation),
        "calibration" => Ok(WorkspaceView::Calibration),
        "mixed" => Ok(WorkspaceView::Mixed),
        _ => Err(StoreError::Invalid("桌面布局视图值无效")),
    }
}

fn parse_bool(value: &str) -> Result<bool, StoreError> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(StoreError::Invalid("桌面布局布尔值无效")),
    }
}

fn parse_dock_side(value: &str) -> Result<DockSide, StoreError> {
    match value {
        "left" => Ok(DockSide::Left),
        "right" => Ok(DockSide::Right),
        "bottom" => Ok(DockSide::Bottom),
        _ => Err(StoreError::Invalid("桌面布局停靠值无效")),
    }
}

fn parse_surface(value: &str) -> Result<Surface, StoreError> {
    match value {
        "docked" => Ok(Surface::Docked),
        "floating" => Ok(Surface::Floating),
        "native" => Ok(Surface::Native),
        _ => Err(StoreError::Invalid("桌面布局标定表面值无效")),
    }
}

fn validate_snapshot(snapshot: &Snapshot) -> Result<(), StoreError> {
    validate_placement(&snapshot.main)?;
    validate_placement(&snapshot.native)?;
    if let Some(rect) = snapshot.layout.floating {
        validate_rect(rect)?;
    }
    if snapshot.layout.surface == Surface::Floating && snapshot.layout.floating.is_none() {
        return Err(StoreError::Invalid("浮动布局缺少矩形"));
    }
    Ok(())
}

fn validate_placement(placement: &NativePlacement) -> Result<(), StoreError> {
    if let Some(display) = placement.display.as_deref() {
        validate_display(display)?;
    }
    if let Some(rect) = placement.rect {
        validate_rect(rect)?;
    }
    Ok(())
}

fn validate_display(display: &str) -> Result<(), StoreError> {
    if display.is_empty()
        || display.len() > MAX_DISPLAY_KEY_BYTES
        || !display
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b':' | b'_'))
    {
        return Err(StoreError::Invalid("桌面布局显示器标识无效"));
    }
    Ok(())
}

fn validate_rect(rect: FloatRect) -> Result<(), StoreError> {
    if ![rect.x, rect.y, rect.width, rect.height]
        .into_iter()
        .all(|value| value.is_finite() && value.abs() <= MAX_COORDINATE)
        || rect.width <= 0.
        || rect.height <= 0.
    {
        return Err(StoreError::Invalid("桌面布局矩形无效"));
    }
    Ok(())
}

fn push_placement(output: &mut String, prefix: &str, placement: &NativePlacement) {
    if let Some(display) = &placement.display {
        push_field(output, &format!("{prefix}.display"), display);
    }
    if let Some(rect) = placement.rect {
        push_rect(output, prefix, rect);
    }
}

fn push_rect(output: &mut String, prefix: &str, rect: FloatRect) {
    push_number(output, &format!("{prefix}.x"), rect.x);
    push_number(output, &format!("{prefix}.y"), rect.y);
    push_number(output, &format!("{prefix}.width"), rect.width);
    push_number(output, &format!("{prefix}.height"), rect.height);
}

fn push_number(output: &mut String, key: &str, value: f32) {
    push_field(output, key, &value.to_string());
}

fn push_field(output: &mut String, key: &str, value: &str) {
    output.push_str(key);
    output.push('=');
    output.push_str(value);
    output.push('\n');
}

fn view_name(view: WorkspaceView) -> &'static str {
    match view {
        WorkspaceView::Observation => "observation",
        WorkspaceView::Calibration => "calibration",
        WorkspaceView::Mixed => "mixed",
    }
}

fn dock_side_name(side: DockSide) -> &'static str {
    match side {
        DockSide::Left => "left",
        DockSide::Right => "right",
        DockSide::Bottom => "bottom",
    }
}

fn surface_name(surface: Surface) -> &'static str {
    match surface {
        Surface::Docked => "docked",
        Surface::Floating => "floating",
        Surface::Native => "native",
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let sequence = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "openape-layout-{label}-{}-{sequence}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("创建布局测试目录");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample_snapshot() -> Snapshot {
        Snapshot {
            view: WorkspaceView::Mixed,
            chart_hidden: true,
            main: NativePlacement {
                display: Some("display:2".into()),
                rect: Some(FloatRect {
                    x: 2_040.,
                    y: 120.,
                    width: 1_280.,
                    height: 720.,
                }),
            },
            layout: ControllerSnapshot {
                dock_side: DockSide::Left,
                surface: Surface::Floating,
                floating: Some(FloatRect {
                    x: 140.,
                    y: 90.,
                    width: 420.,
                    height: 360.,
                }),
            },
            native: NativePlacement {
                display: Some("secondary-uuid".into()),
                rect: Some(FloatRect {
                    x: 3_100.,
                    y: 500.,
                    width: 900.,
                    height: 700.,
                }),
            },
        }
    }

    #[test]
    fn state_dir_argument_accepts_both_forms_and_last_value_wins() {
        assert_eq!(
            state_dir_from_args(["--demo", "--state-dir", "state-a"]),
            Some(PathBuf::from("state-a"))
        );
        assert_eq!(
            state_dir_from_args(["--state-dir=state-b"]),
            Some(PathBuf::from("state-b"))
        );
        assert_eq!(
            state_dir_from_args([
                "--state-dir",
                "state-a",
                "--state-dir=state-b",
                "--state-dir",
                "state-c"
            ]),
            Some(PathBuf::from("state-c"))
        );
        assert_eq!(state_dir_from_args(["--state-dir="]), None);
        assert_eq!(state_dir_from_args(["--demo"]), None);
    }

    #[test]
    fn snapshot_round_trips_inside_the_existing_state_directory() {
        let directory = TempDir::new("roundtrip");
        let snapshot = sample_snapshot();
        save(&directory.0, &snapshot).expect("保存布局");
        assert_eq!(load(&directory.0).expect("读取布局"), Some(snapshot));
    }

    #[test]
    fn native_surface_and_placement_survive_restart() {
        let directory = TempDir::new("native");
        let mut snapshot = sample_snapshot();
        snapshot.layout.surface = Surface::Native;
        snapshot.layout.floating = None;
        snapshot.native.display = Some("secondary-uuid".into());
        save(&directory.0, &snapshot).expect("保存独立窗口布局");
        assert_eq!(
            load(&directory.0).expect("读取独立窗口布局"),
            Some(snapshot)
        );
    }

    #[test]
    fn virtual_displays_restore_native_across_scale_change_unplug_and_redock() {
        use super::super::layout::{
            Controller, DisplayArea, Extent, display_for_rect, recover_native,
        };
        use gpui::DisplayId;
        // GPUI exposes logical work areas. Model 100%, 125%, 150% without changing host settings.
        let primary = DisplayArea {
            id: DisplayId::new(1),
            key: "primary".into(),
            primary: true,
            visible: FloatRect {
                x: 0.,
                y: 0.,
                width: 1920.,
                height: 1040.,
            },
        };
        let bounds = Extent::new(1320., 820.);
        let directory = TempDir::new("virtual-displays");
        for scale in [1., 1.25, 1.5] {
            let width = 2560. / scale;
            for x in [-width, 1920.] {
                let secondary = DisplayArea {
                    id: DisplayId::new(2),
                    key: "secondary".into(),
                    primary: false,
                    visible: FloatRect {
                        x,
                        y: -160.,
                        width,
                        height: 1400. / scale,
                    },
                };
                let displays = [primary.clone(), secondary.clone()];
                let mut layout = Controller::new();
                layout.float(bounds);
                layout.enter_native(bounds);
                let rect = FloatRect {
                    x: x + width - 780.,
                    y: 80.,
                    width: 760.,
                    height: 620.,
                };
                let selected = display_for_rect(rect, &displays).expect("跨屏定位");
                assert_eq!(selected.id, secondary.id);
                let mut snapshot = sample_snapshot();
                snapshot.layout = layout.snapshot();
                snapshot.native = NativePlacement {
                    display: Some(selected.key.clone()),
                    rect: Some(rect),
                };
                save(&directory.0, &snapshot).expect("持久化跨屏布局");
                let stored = load(&directory.0).expect("读取布局").expect("保存记录");
                let mut reopened = Controller::new();
                reopened.restore(&stored.layout, bounds);
                assert!(reopened.is_native());
                let target = recover_native(&stored.native, &displays);
                assert_eq!(target.display, Some(secondary.id));
                assert_eq!(target.rect, rect);
                // Re-enumerated screen has a new numeric id and a smaller logical work area.
                let changed = DisplayArea {
                    id: DisplayId::new(3),
                    visible: FloatRect {
                        x: -1280.,
                        y: 0.,
                        width: 1280.,
                        height: 680.,
                    },
                    ..secondary
                };
                for areas in [
                    &[changed.clone(), primary.clone()][..],
                    std::slice::from_ref(&primary),
                ] {
                    let target = recover_native(&stored.native, areas);
                    let expected = &areas[0];
                    assert_eq!(target.display, Some(expected.id));
                    let r = target.rect;
                    let a = expected.visible;
                    assert!(
                        r.x >= a.x
                            && r.y >= a.y
                            && r.x + r.width <= a.x + a.width
                            && r.y + r.height <= a.y + a.height
                    );
                }
                reopened.leave_native();
                reopened.dock(Some(DockSide::Right), bounds);
                assert_eq!(reopened.snapshot().surface, Surface::Docked);
                assert_eq!(reopened.dock_side(), DockSide::Right);
            }
        }
    }

    #[test]
    fn saved_snapshot_contains_only_layout_fields() {
        let encoded = encode(&sample_snapshot()).expect("编码布局");
        assert!(encoded.starts_with(&format!("{HEADER}\n")));
        for forbidden in [
            "access=",
            "token=",
            "lease=",
            "approval=",
            "pending",
            "recording=",
            "playback=",
            "write=",
        ] {
            assert!(
                !encoded.contains(forbidden),
                "布局文件不应包含运行时字段 {forbidden}"
            );
        }
        for line in encoded.lines().skip(1) {
            let key = line.split_once('=').expect("键值行").0;
            assert!(canonical_key(key).is_some());
        }
    }

    #[test]
    fn save_replaces_an_earlier_snapshot() {
        let directory = TempDir::new("replace");
        save(&directory.0, &sample_snapshot()).expect("首次保存");
        let mut replacement = sample_snapshot();
        replacement.view = WorkspaceView::Observation;
        replacement.chart_hidden = false;
        replacement.layout.surface = Surface::Docked;
        save(&directory.0, &replacement).expect("覆盖保存");
        assert_eq!(load(&directory.0).expect("读取布局"), Some(replacement));
        assert!(!directory.0.join(format!(".{FILE_NAME}.bak")).exists());
        assert!(
            !directory
                .0
                .join(format!(".{FILE_NAME}.{}.tmp", std::process::id()))
                .exists()
        );
    }

    #[test]
    fn authorization_and_pending_action_fields_are_rejected() {
        let valid = encode(&sample_snapshot()).expect("编码布局");
        for field in [
            "access=Held(owner,7)",
            "token=secret",
            "lease=write-owner",
            "approval=approved",
            "pending_action=flush",
            "recording=live",
        ] {
            assert!(
                parse(&format!("{valid}{field}\n")).is_err(),
                "未知运行时字段必须拒绝: {field}"
            );
        }
    }

    #[test]
    fn corrupt_duplicate_future_and_non_finite_layouts_are_rejected() {
        let valid = encode(&sample_snapshot()).expect("编码布局");
        assert!(parse(&valid.replace("view=mixed", "view=mixed\nview=observation")).is_err());
        assert!(matches!(
            parse(&valid.replacen(HEADER, "openape-desktop-layout=2", 1)),
            Err(StoreError::UnsupportedVersion)
        ));
        let non_finite = valid.replace("main.width=1280", "main.width=NaN");
        assert_ne!(non_finite, valid);
        assert!(parse(&non_finite).is_err());
        let zero_size = valid.replace("main.height=720", "main.height=0");
        assert_ne!(zero_size, valid);
        assert!(parse(&zero_size).is_err());
        let incomplete = valid.replace("floating.height=360\n", "");
        assert_ne!(incomplete, valid);
        assert!(parse(&incomplete).is_err());
        assert!(parse("not-a-layout\n").is_err());
    }

    #[test]
    fn missing_file_is_empty_and_oversized_or_invalid_file_is_not_loaded() {
        let directory = TempDir::new("invalid");
        assert_eq!(load(&directory.0).expect("缺少文件可回退"), None);

        let path = directory.0.join(FILE_NAME);
        fs::write(&path, vec![b'x'; MAX_LAYOUT_BYTES + 1]).expect("写入超长夹具");
        assert!(load(&directory.0).is_err());

        fs::write(&path, format!("{HEADER}\naccess=Held\n")).expect("写入非法字段");
        assert!(load(&directory.0).is_err());
    }
}
