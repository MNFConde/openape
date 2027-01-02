//! P10.12 固定样例真实报告导出与第三方解析验证。
#![allow(clippy::expect_used)]

use openape_desktop_source::{archive::ExperimentArchive, recording::Event, report::export_replay};
use openape_format_mf4::{ChannelSpec, EVENT_CAUSE_USER, Writer};

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const EXPECTED_CHARTS: [&str; 25] = [
    "all-comparison",
    "all-coverage",
    "all-density",
    "all-density-contours",
    "all-density-surface",
    "all-event",
    "all-event-coverage",
    "all-event-density",
    "all-event-density-contours",
    "all-event-density-surface",
    "all-event-scatter",
    "all-scatter",
    "all-start",
    "all-start-coverage",
    "all-start-density",
    "all-start-density-contours",
    "all-start-density-surface",
    "all-start-scatter",
    "all-time",
    "track-001-box",
    "track-001-histogram",
    "track-001-time",
    "track-002-box",
    "track-002-histogram",
    "track-002-time",
];

const REPORT_INTEROP_PY: &str = r###"
import csv
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

from bs4 import BeautifulSoup
from PIL import Image
from pypdf import PdfReader


def image_info(image, key):
    value = image.info.get(key)
    assert value is not None, (image.filename, key, sorted(image.info))
    return value.decode("utf-8") if isinstance(value, bytes) else str(value)


root = Path(sys.argv[1])
report = root / "report"

reader = PdfReader(str(report / "report.pdf"), strict=True)
assert len(reader.pages) == 27, len(reader.pages)
assert reader.metadata.title == "回放离线分析报告", reader.metadata.title
assert reader.metadata.creator == "OpenAPE", reader.metadata.creator
page_texts = [page.extract_text() or "" for page in reader.pages]
summary_page = page_texts[0]
for needle in (
    "Replay Offline Analysis Report",
    "Recordings 2",
    "Samples 8",
    "Valid 6",
    "Missing 2",
    "75.0%",
    "xcp:rpm",
):
    assert needle in summary_page, (needle, summary_page)
assert any(
    "track-001" in text and "track-002" in text and "Compared 2" in text
    for text in page_texts
), "PDF 缺少录制均值对比页"

pngs = sorted(report.glob("*.png"))
assert len(pngs) == 26, len(pngs)
for path in pngs:
    with Image.open(path) as image:
        image.load()
        assert image.format == "PNG", (path, image.format)
        assert image.mode == "RGB", (path, image.mode)
        assert image_info(image, "Template") == (
            "openape-report/1" if path.name == "report.png" else "openape-analysis/1"
        )
        if path.name == "report.png":
            assert image.width == 1120 and image.height >= 720, image.size
            assert "2 (coverage 6/8, 75.0%)" in image_info(image, "Missing")
            assert "xcp:rpm" in image_info(image, "Units")
        else:
            assert image.size == (960, 540), (path, image.size)

with Image.open(report / "all-comparison.png") as image:
    image.load()
    assert image_info(image, "Title") == "录制均值对比：track-001（前） → track-002（后）"
    assert image_info(image, "Units") == "rpm, s"
    assert image_info(image, "Missing") == "2"
    assert image_info(image, "Coverage") == "50.0%（2/4）"
    assert image_info(image, "CoverageNumerator") == "2"
    assert image_info(image, "CoverageDenominator") == "4"
    assert image_info(image, "Coordinate") == "对齐坐标（各录制首点=0）"

soup = BeautifulSoup((report / "report.html").read_text(encoding="utf-8"), "html.parser")
assert soup.html["lang"] == "zh-CN"
assert soup.title.string == "回放离线分析报告"
assert soup.body["data-openape-template"] == "replay-report"
assert soup.find("meta", attrs={"name": "generator"})["content"] == "OpenAPE"
assert not soup.find_all("script")
assert not soup.find_all("link")
figures = soup.select("figure")
assert len(figures) == 25, len(figures)
assert len(soup.select("figure svg")) == 25
assert [a["href"] for a in soup.select("#files a")] == [
    "report.pdf",
    "report.png",
    "report.csv",
    "summary.csv",
]
for figure in figures:
    name = figure["id"].removeprefix("chart-")
    assert figure["id"].startswith("chart-")
    assert {a["href"] for a in figure.select("figcaption a")} == {
        f"{name}.svg",
        f"{name}.png",
    }
    assert (report / f"{name}.svg").is_file()
    assert (report / f"{name}.png").is_file()
assert "75.0%（3/4）" in soup.select_one("#summary").get_text(" ", strip=True)
assert "共 2 个缺测样本" in soup.select_one("#summary").get_text(" ", strip=True)
comparison = soup.select_one("#chart-all-comparison").get_text(" ", strip=True)
assert "覆盖率 50.0%（4/8）" in soup.select_one("#chart-all-scatter").get_text(
    " ", strip=True
)
assert "录制均值对比" in comparison
assert "标定前后对比" not in comparison

for svg_path in sorted(report.glob("*.svg")):
    svg_root = ET.parse(svg_path).getroot()
    assert svg_root.tag == "{http://www.w3.org/2000/svg}svg", svg_path

with (report / "report.csv").open(newline="", encoding="utf-8") as handle:
    data_rows = list(csv.DictReader(handle, strict=True))
assert len(data_rows) == 8, len(data_rows)
first_track = [row for row in data_rows if row["track"] == "track-001"]
second_track = [row for row in data_rows if row["track"] == "track-002"]
assert [row["value"] for row in first_track] == ["10", "", "20", "30"]
assert [row["value"] for row in second_track] == ["20", "30", "", "40"]
assert first_track[0]["source"] == "first,record.mf4"
assert second_track[0]["source"] == "second&record.mf4"
assert first_track[1]["missing"] == "1"
assert first_track[1]["status"] == "缺测"

with (report / "summary.csv").open(newline="", encoding="utf-8") as handle:
    summary_rows = list(csv.DictReader(handle, strict=True))
assert len(summary_rows) == 2, len(summary_rows)
assert summary_rows[0]["samples"] == "4"
assert summary_rows[0]["valid"] == "3"
assert summary_rows[0]["missing"] == "1"
assert summary_rows[0]["coverage"] == "0.750000"
assert summary_rows[0]["coverage_percent"] == "75.0%"
assert summary_rows[0]["gaps"] == "1"
assert summary_rows[0]["mean"] == "20"
assert summary_rows[0]["std_dev"] == "8.164966"
assert summary_rows[0]["median"] == "20"

print(
    "third-party parse ok: "
    f"{len(reader.pages)} PDF pages, {len(pngs)} PNGs, "
    f"{len(figures)} HTML figures, {len(data_rows)} CSV rows"
)
"###;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let path = env::temp_dir().join(format!(
            "openape-report-integration-{label}-{}-{stamp}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).expect("创建报告集成测试临时目录");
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

fn write_recording(
    path: &Path,
    channel: &str,
    unit: &str,
    points: &[(u64, f64)],
    events: &[Event],
) -> Result<(), Box<dyn std::error::Error>> {
    let mut writer = Writer::create_with_units(path, &[ChannelSpec::new(channel)], &[unit])?;
    for &(time_us, value) in points {
        writer.write_row(time_us as f64 / 1_000_000.0, &[value])?;
    }
    for event in events {
        writer.write_event(event.clone())?;
    }
    writer.finish()?;
    Ok(())
}

fn fixed_event() -> Event {
    Event::marker(2_000_000, "1")
        .with_comment("phase")
        .with_cause(EVENT_CAUSE_USER)
}

#[test]
fn fixed_sample_exports_real_formats_and_passes_external_parse_checks()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = TempDir::new("fixed-sample");
    let fixture_root = temp.path().join("fixtures");
    fs::create_dir(&fixture_root)?;
    let first_path = fixture_root.join("first,record.mf4");
    let second_path = fixture_root.join("second&record.mf4");
    let event = fixed_event();

    write_recording(
        &first_path,
        "xcp:rpm",
        "rpm",
        &[
            (0, 10.0),
            (1_000_000, f64::NAN),
            (2_000_000, 20.0),
            (6_000_000, 30.0),
        ],
        std::slice::from_ref(&event),
    )?;
    write_recording(
        &second_path,
        "xcp:rpm",
        "rpm",
        &[
            (0, 20.0),
            (1_000_000, 30.0),
            (2_000_000, f64::NAN),
            (6_000_000, 40.0),
        ],
        std::slice::from_ref(&event),
    )?;

    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let artifact_root = env::var_os("OPENAPE_REPORT_OUTPUT_ROOT")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .map(|path| {
            if path.is_absolute() {
                path
            } else {
                workspace.join(path)
            }
        });
    let export_root = artifact_root
        .clone()
        .unwrap_or_else(|| temp.path().join("exports"));
    fs::create_dir_all(&export_root)?;

    let dir = export_replay(&[first_path, second_path], &export_root)?;
    assert!(
        dir.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("report-"))
    );
    assert!(ExperimentArchive::verify(&dir)?.ok());
    let archive = ExperimentArchive::open(&dir)?;
    assert!(archive.file("recordings/track-001.mf4").is_some());
    assert!(archive.file("recordings/track-002.mf4").is_some());
    for name in [
        "report.html",
        "report.png",
        "report.pdf",
        "report.csv",
        "summary.csv",
    ] {
        assert!(archive.file(&format!("report/{name}")).is_some());
    }

    let report_dir = dir.join("report");
    let mut actual_svgs = fs::read_dir(&report_dir)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
        })
        .filter_map(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned)
        })
        .collect::<Vec<_>>();
    actual_svgs.sort();
    let mut expected_svgs = EXPECTED_CHARTS
        .iter()
        .map(|name| format!("{name}.svg"))
        .collect::<Vec<_>>();
    expected_svgs.sort();
    assert_eq!(actual_svgs, expected_svgs);

    let data_csv = fs::read_to_string(report_dir.join("report.csv"))?;
    assert!(data_csv.contains("\"first,record.mf4\""));
    let summary = fs::read_to_string(report_dir.join("summary.csv"))?;
    assert!(summary.contains("0.750000") && summary.contains("8.164966"));
    let pdf = fs::read(report_dir.join("report.pdf"))?;
    let title = b"Recording Mean Comparison";
    assert!(pdf.windows(title.len()).any(|w| w == title));
    for chart in EXPECTED_CHARTS {
        let svg = fs::read_to_string(report_dir.join(format!("{chart}.svg")))?;
        assert_eq!(
            roxmltree::Document::parse(&svg)?
                .root_element()
                .tag_name()
                .name(),
            "svg"
        );
        let png = fs::read(report_dir.join(format!("{chart}.png")))?;
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    }
    if env::var_os("OPENAPE_REPORT_INTEROP").is_some() {
        let cache_root = workspace.join("tmp/uv-cache");
        fs::create_dir_all(&cache_root)?;
        let output = Command::new("uv")
            .args([
                "run",
                "--no-project",
                "--with",
                "pypdf==5.1.0",
                "--with",
                "pillow==10.2.0",
                "--with",
                "beautifulsoup4==4.12.3",
                "python",
                "-c",
                REPORT_INTEROP_PY,
            ])
            .arg(&dir)
            .env("UV_CACHE_DIR", &cache_root)
            .output()
            .expect("OPENAPE_REPORT_INTEROP 需要本机 uv");
        assert!(
            output.status.success(),
            "第三方报告解析失败：\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        println!("{}", String::from_utf8_lossy(&output.stdout).trim());
    }

    if let Some(root) = artifact_root {
        println!("保留报告样例：{}", dir.display());
        assert!(dir.starts_with(root));
    }
    Ok(())
}
