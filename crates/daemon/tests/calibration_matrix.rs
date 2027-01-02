//! P3.01/P7.01 真实 UDP 标定矩阵：24 项模拟 ECU 夹具的 A2L 语义、正反例与独立读回。
//!
//! 原始批量写正例与回滚由 `transaction.rs` 覆盖，本文件聚焦 `CalibrationView`
//! 的全类型编辑路径、逐类型拒绝和 `Calibration.WriteBatch` 的物理值提交。
#![allow(clippy::expect_used)]

#[path = "support/test_server.rs"]
mod test_server;
use test_server::TestServer;

mod support;

use clap::Parser;
use openape_cal_core::{ByteOrder, ElemType};
use openape_daemon::boot;
use openape_diag::Metrics;
use openape_proto::{
    self as p, calibration_client::CalibrationClient,
    calibration_view_client::CalibrationViewClient, catalog_client::CatalogClient,
    session_client::SessionClient, write_lease_client::WriteLeaseClient,
};
use openape_sim_ecu::{
    SimEcu, SimEcuConfig,
    calibration::{self, CalibrationFixture, CalibrationKind},
};
use openape_xcp::eth::HeaderMode;
use std::{fmt::Write as _, sync::Arc};
use support::TestDir;
use tokio::{net::UdpSocket, task::JoinHandle};
use tonic::{
    Code, Request, Response, Status,
    transport::{Channel, Endpoint},
};

const ASCII_TARGET: &[u8; 16] = b"OPENAPE-MTX-042\0";

const ALL_ELEMENTS: [ElemType; 10] = [
    ElemType::U8,
    ElemType::I8,
    ElemType::U16,
    ElemType::I16,
    ElemType::U32,
    ElemType::I32,
    ElemType::U64,
    ElemType::I64,
    ElemType::F32,
    ElemType::F64,
];

fn a2l_datatype(elem: ElemType) -> &'static str {
    match elem {
        ElemType::U8 => "UBYTE",
        ElemType::I8 => "SBYTE",
        ElemType::U16 => "UWORD",
        ElemType::I16 => "SWORD",
        ElemType::U32 => "ULONG",
        ElemType::I32 => "SLONG",
        ElemType::U64 => "A_UINT64",
        ElemType::I64 => "A_INT64",
        ElemType::F32 => "FLOAT32_IEEE",
        ElemType::F64 => "FLOAT64_IEEE",
        other => panic!("未覆盖的元素类型：{other:?}"),
    }
}

fn a2l_byte_order(order: ByteOrder) -> &'static str {
    match order {
        ByteOrder::Big => "MSB_LAST",
        ByteOrder::Little => "MSB_FIRST",
    }
}

fn characteristic_kind(fixture: &CalibrationFixture) -> &'static str {
    match fixture.kind {
        CalibrationKind::Value => "VALUE",
        CalibrationKind::Curve => "CURVE",
        CalibrationKind::Map => "MAP",
        CalibrationKind::ValBlk => "VAL_BLK",
        CalibrationKind::Ascii => "ASCII",
        CalibrationKind::Axis => unreachable!("AXIS 由 AXIS_PTS 表示"),
        CalibrationKind::MultiDim => match fixture.dims.len() {
            3 => "CUBOID",
            4 => "CUBE_4",
            5 => "CUBE_5",
            other => panic!("不支持的多维夹具维度：{other}"),
        },
    }
}

fn write_axis_descrs(out: &mut String, fixture: &CalibrationFixture) {
    for axis_name in fixture.axes.iter().rev().copied() {
        let axis = calibration::fixture(axis_name).expect("引用的轴夹具必须存在");
        assert_eq!(
            axis.kind,
            CalibrationKind::Axis,
            "{} 引用了非轴夹具",
            fixture.name
        );
        assert_eq!(axis.dims.len(), 1, "{} 轴夹具必须是一维", axis.name);
        let conversion = format!("CM_{}", axis.name);
        writeln!(
            out,
            "      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY {conversion} {} {} {}",
            axis.dims[0], axis.min, axis.max
        )
        .expect("写入 AXIS_DESCR");
        writeln!(out, "        AXIS_PTS_REF {}", axis.name).expect("写入 AXIS_PTS_REF");
        writeln!(out, "      /end AXIS_DESCR").expect("写入 AXIS_DESCR 结束");
    }
}

fn calibration_matrix_a2l() -> String {
    let mut out = String::new();
    out.push_str("ASAP2_VERSION 1 71\n");
    out.push_str("/begin PROJECT CalibrationMatrix \"\"\n");
    out.push_str("  /begin MODULE ECU \"\"\n");
    out.push_str("    /begin MOD_COMMON \"\"\n");
    out.push_str("      BYTE_ORDER MSB_FIRST\n");
    out.push_str("    /end MOD_COMMON\n");

    for elem in ALL_ELEMENTS {
        let datatype = a2l_datatype(elem);
        writeln!(out, "    /begin RECORD_LAYOUT RL_{datatype}").expect("写入 RECORD_LAYOUT");
        writeln!(out, "      FNC_VALUES 1 {datatype} ROW_DIR DIRECT").expect("写入 FNC_VALUES");
        writeln!(out, "    /end RECORD_LAYOUT").expect("写入 RECORD_LAYOUT 结束");
    }

    for fixture in calibration::fixtures() {
        let conversion = format!("CM_{}", fixture.name);
        if fixture.kind == CalibrationKind::Ascii {
            writeln!(
                out,
                "    /begin COMPU_METHOD {conversion} \"\" IDENTICAL \"%s\" \"{}\"",
                fixture.unit
            )
            .expect("写入 ASCII COMPU_METHOD");
        } else {
            writeln!(
                out,
                "    /begin COMPU_METHOD {conversion} \"\" LINEAR \"%8.3\" \"{}\"",
                fixture.unit
            )
            .expect("写入线性 COMPU_METHOD");
            writeln!(
                out,
                "      COEFFS_LINEAR {} {}",
                fixture.scale_factor, fixture.scale_offset
            )
            .expect("写入 COEFFS_LINEAR");
        }
        writeln!(out, "    /end COMPU_METHOD").expect("写入 COMPU_METHOD 结束");
    }

    for fixture in calibration::fixtures()
        .iter()
        .filter(|fixture| fixture.kind == CalibrationKind::Axis)
    {
        let datatype = a2l_datatype(fixture.elem);
        let conversion = format!("CM_{}", fixture.name);
        assert_eq!(fixture.dims.len(), 1, "{} 轴夹具必须是一维", fixture.name);
        writeln!(
            out,
            "    /begin AXIS_PTS {} \"\" {:#010X} NO_INPUT_QUANTITY RL_{datatype} 0 {conversion} {} {} {}",
            fixture.name, fixture.address, fixture.dims[0], fixture.min, fixture.max
        )
        .expect("写入 AXIS_PTS");
        writeln!(
            out,
            "      BYTE_ORDER {}",
            a2l_byte_order(fixture.byte_order)
        )
        .expect("写入 AXIS_PTS 字节序");
        writeln!(out, "    /end AXIS_PTS").expect("写入 AXIS_PTS 结束");
    }

    for fixture in calibration::fixtures()
        .iter()
        .filter(|fixture| fixture.kind != CalibrationKind::Axis)
    {
        let datatype = a2l_datatype(fixture.elem);
        let conversion = format!("CM_{}", fixture.name);
        let kind = characteristic_kind(fixture);
        writeln!(
            out,
            "    /begin CHARACTERISTIC {} \"\" {kind} {:#010X} RL_{datatype} 0 {conversion} {} {}",
            fixture.name, fixture.address, fixture.min, fixture.max
        )
        .expect("写入 CHARACTERISTIC");
        writeln!(
            out,
            "      BYTE_ORDER {}",
            a2l_byte_order(fixture.byte_order)
        )
        .expect("写入 CHARACTERISTIC 字节序");
        match fixture.kind {
            CalibrationKind::Value => {}
            CalibrationKind::Curve => write_axis_descrs(&mut out, fixture),
            CalibrationKind::Map | CalibrationKind::ValBlk | CalibrationKind::MultiDim => {
                let dims: Vec<String> = fixture.dims.iter().rev().map(u32::to_string).collect();
                writeln!(out, "      MATRIX_DIM {}", dims.join(" ")).expect("写入 MATRIX_DIM");
                if fixture.kind != CalibrationKind::ValBlk {
                    write_axis_descrs(&mut out, fixture);
                }
            }
            CalibrationKind::Ascii => {
                assert_eq!(
                    fixture.dims.len(),
                    1,
                    "{} ASCII 夹具必须是一维",
                    fixture.name
                );
                writeln!(out, "      MATRIX_DIM {}", fixture.dims[0]).expect("写入 ASCII 长度");
            }
            CalibrationKind::Axis => unreachable!("AXIS 已在 AXIS_PTS 中输出"),
        }
        writeln!(out, "    /end CHARACTERISTIC").expect("写入 CHARACTERISTIC 结束");
    }

    out.push_str("  /end MODULE\n");
    out.push_str("/end PROJECT\n");
    out
}

fn fixture_address(fixture: &CalibrationFixture) -> String {
    format!("{:#010x}", fixture.address)
}

fn hex_spaced(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn hex_nibble(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => panic!("非法十六进制字符：{byte:?}"),
    }
}

fn decode_hex(text: &str) -> Vec<u8> {
    let compact: Vec<u8> = text
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    assert!(compact.len().is_multiple_of(2), "十六进制长度必须为偶数");
    compact
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| (hex_nibble(pair[0]) << 4) | hex_nibble(pair[1]))
        .collect()
}

fn signed<T>(message: T, token: &str) -> Request<T> {
    let mut request = Request::new(message);
    request
        .metadata_mut()
        .insert("x-openape-lease", token.parse().expect("写权令牌"));
    request
}

fn response_metadata<'a>(
    response: &'a Response<p::CalibrationValues>,
    key: &str,
) -> Option<&'a str> {
    response
        .metadata()
        .get(key)
        .and_then(|value| value.to_str().ok())
}

fn assert_close(actual: f64, expected: f64, what: &str) {
    let tolerance = 1e-12 * actual.abs().max(expected.abs()).max(1.0);
    assert!(
        (actual - expected).abs() <= tolerance,
        "{what}：期望 {expected}，实际 {actual}"
    );
}

fn view_unsupported(fixture: &CalibrationFixture) -> bool {
    matches!(fixture.elem, ElemType::U64 | ElemType::I64)
}

fn edited_raw(fixture: &CalibrationFixture) -> Vec<u8> {
    if fixture.kind == CalibrationKind::Ascii {
        assert_eq!(fixture.dims.len(), 1);
        assert_eq!(fixture.dims[0], 16);
        assert_eq!(ASCII_TARGET.len(), fixture.byte_len());
        return ASCII_TARGET.to_vec();
    }

    let initial = fixture.initial_raw_values().expect("夹具初始原始值");
    let initial_physical = fixture
        .decode_physical(fixture.initial_raw)
        .expect("夹具初始物理值");
    let integer = matches!(
        fixture.elem,
        ElemType::U8
            | ElemType::I8
            | ElemType::U16
            | ElemType::I16
            | ElemType::U32
            | ElemType::I32
            | ElemType::U64
            | ElemType::I64
    );
    let deltas: &[f64] = if integer {
        &[1.0, -1.0, 2.0, -2.0, 4.0, -4.0]
    } else {
        &[0.5, -0.5, 1.0, -1.0, 0.25, -0.25]
    };

    let mut target = initial.clone();
    for (index, physical) in initial_physical.iter().enumerate() {
        if fixture.contains_physical(*physical) {
            continue;
        }
        let mut selected = target[index];
        for &delta in deltas {
            let candidate = initial[index] + delta;
            let mut probe = target.clone();
            probe[index] = candidate;
            let Some(bytes) = fixture.encode_raw(&probe) else {
                continue;
            };
            let Some(decoded) = fixture.decode_physical(&bytes) else {
                continue;
            };
            if fixture.contains_physical(decoded[index]) {
                selected = candidate;
                break;
            }
        }
        target[index] = selected;
    }

    for index in 0..target.len() {
        let base = target[index];
        let mut selected = base;
        for &delta in deltas {
            let candidate = base + delta;
            if candidate == initial[index] {
                continue;
            }
            let mut probe = target.clone();
            probe[index] = candidate;
            let Some(bytes) = fixture.encode_raw(&probe) else {
                continue;
            };
            let Some(decoded) = fixture.decode_physical(&bytes) else {
                continue;
            };
            if decoded
                .iter()
                .all(|value| fixture.contains_physical(*value))
            {
                selected = candidate;
                break;
            }
        }
        target[index] = selected;
    }

    let bytes = fixture.encode_raw(&target).expect("目标原始值可编码");
    assert_ne!(
        bytes.as_slice(),
        fixture.initial_raw,
        "{} 应生成不同目标",
        fixture.name
    );
    let decoded = fixture.decode_physical(&bytes).expect("目标物理值可解");
    assert!(
        decoded
            .iter()
            .all(|value| fixture.contains_physical(*value)),
        "{} 目标值必须都在量程内",
        fixture.name
    );
    bytes
}

fn encode_physical_unchecked(fixture: &CalibrationFixture, values: &[f64]) -> Vec<u8> {
    assert_eq!(values.len(), fixture.elem_count());
    let semantics = fixture.semantics();
    let mut bytes = Vec::with_capacity(fixture.byte_len());
    for &value in values {
        let encoded = openape_cal_core::value::from_physical(
            value,
            fixture.elem,
            fixture.byte_order,
            &semantics,
        )
        .expect("超出量程但可由类型编码");
        bytes.extend(encoded);
    }
    bytes
}

fn check_view_response(
    response: &Response<p::CalibrationValues>,
    fixture: &CalibrationFixture,
    expected_bytes: &[u8],
    expected_physical: &[f64],
) {
    let unit = response
        .metadata()
        .get_bin("x-openape-unit-bin")
        .map(|v| v.to_bytes().expect("单位解码"))
        .unwrap_or_default();
    assert_eq!(
        unit.as_ref(),
        fixture.unit.as_bytes(),
        "{} 读回单位",
        fixture.name
    );
    assert_eq!(response.get_ref().symbol, fixture.name);
    assert_eq!(response.get_ref().shape.as_slice(), fixture.dims);
    assert_eq!(response.get_ref().values.len(), expected_physical.len());
    for (index, (actual, expected)) in response
        .get_ref()
        .values
        .iter()
        .zip(expected_physical)
        .enumerate()
    {
        assert_close(
            *actual,
            *expected,
            &format!("{} 第 {} 个物理值", fixture.name, index + 1),
        );
    }
    let raw_hex = hex_spaced(expected_bytes);
    if expected_bytes.len() <= 128 {
        assert_eq!(
            response_metadata(response, "x-openape-raw-hex"),
            Some(raw_hex.as_str())
        );
    } else {
        assert!(response_metadata(response, "x-openape-raw-hex").is_none());
    }
    let min = fixture.min.to_string();
    let max = fixture.max.to_string();
    assert_eq!(
        response_metadata(response, "x-openape-min"),
        Some(min.as_str())
    );
    assert_eq!(
        response_metadata(response, "x-openape-max"),
        Some(max.as_str())
    );
    if fixture.kind == CalibrationKind::Ascii {
        assert_eq!(response_metadata(response, "x-openape-ascii"), Some("1"));
    } else {
        assert!(response_metadata(response, "x-openape-ascii").is_none());
    }
}

struct Harness {
    dir: TestDir,
    server: TestServer,
    slave: JoinHandle<()>,
    view: CalibrationViewClient<Channel>,
    calibration: CalibrationClient<Channel>,
    session: SessionClient<Channel>,
    catalog: CatalogClient<Channel>,
    token: String,
}

impl Harness {
    async fn start() -> Self {
        Self::with_a2l(calibration_matrix_a2l()).await
    }

    async fn with_a2l(a2l: String) -> Self {
        let dir = TestDir::create("daemon-calibration-matrix");
        let a2l_path = dir.path().join("calibration-matrix.a2l");
        std::fs::write(&a2l_path, a2l).expect("写入 A2L 夹具");

        let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
        calibration::install(&mut ecu);

        let socket = Arc::new(
            UdpSocket::bind("127.0.0.1:0")
                .await
                .expect("模拟 ECU 绑端口"),
        );
        let endpoint = socket.local_addr().expect("模拟 ECU 地址").to_string();
        let metrics = Arc::new(Metrics::new());
        let slave_metrics = Arc::clone(&metrics);
        let slave = tokio::spawn(async move {
            openape_sim_ecu::serve_udp(ecu, socket, slave_metrics, HeaderMode::Headerless)
                .await
                .expect("模拟 ECU UDP 服务");
        });

        let a2l_arg = a2l_path.to_string_lossy().into_owned();
        let state_arg = dir.path().join("state").to_string_lossy().into_owned();
        let static_arg = dir.path().join("static").to_string_lossy().into_owned();
        let args = boot::Args::parse_from([
            "openaped",
            "--listen",
            "127.0.0.1:0",
            "--xcp-udp",
            endpoint.as_str(),
            "--a2l",
            a2l_arg.as_str(),
            "--state-dir",
            state_arg.as_str(),
            "--static-dir",
            static_arg.as_str(),
        ]);
        let prepared = boot::prepare(&args, metrics).await.expect("启动 daemon");
        let url = format!("http://{}", prepared.address);
        let server = TestServer::start(prepared.listener, prepared.app);

        let channel = Endpoint::from_shared(url)
            .expect("gRPC 地址")
            .connect()
            .await
            .expect("连接 daemon gRPC");
        let mut lease = WriteLeaseClient::new(channel.clone());
        let token = lease
            .acquire(p::ActorRequest {
                kind: "human".into(),
                name: "calibration-matrix".into(),
            })
            .await
            .expect("申请写权")
            .into_inner()
            .token;
        Self {
            dir,
            server,
            slave,
            view: CalibrationViewClient::new(channel.clone()),
            calibration: CalibrationClient::new(channel.clone()),
            session: SessionClient::new(channel.clone()),
            catalog: CatalogClient::new(channel),
            token,
        }
    }

    async fn catalog_items(&mut self) -> Vec<p::ProjectItem> {
        self.catalog
            .list_characteristics(Request::new(p::Empty {}))
            .await
            .expect("列出 A2L 标定量")
            .into_inner()
            .items
    }

    async fn read_raw(&mut self, fixture: &CalibrationFixture) -> Vec<u8> {
        let response = self
            .session
            .read_memory(Request::new(p::ReadRequest {
                address: fixture_address(fixture),
                len: u32::try_from(fixture.byte_len()).expect("夹具长度"),
            }))
            .await
            .expect("独立读取 ECU 内存")
            .into_inner();
        decode_hex(&response.data_hex)
    }

    async fn read_values(
        &mut self,
        symbol: &str,
    ) -> Result<Response<p::CalibrationValues>, Status> {
        let request = signed(
            p::CalibrationSymbol {
                symbol: symbol.to_owned(),
            },
            &self.token,
        );
        self.view.read_values(request).await
    }

    async fn prepare(
        &mut self,
        values: p::CalibrationValues,
    ) -> Result<Response<p::WriteRequest>, Status> {
        let request = signed(values, &self.token);
        self.view.prepare(request).await
    }

    async fn write_batch(
        &mut self,
        writes: Vec<p::WriteRequest>,
    ) -> Result<Response<p::BatchWriteResult>, Status> {
        let request = signed(p::BatchWriteRequest { writes }, &self.token);
        self.calibration.write_batch(request).await
    }

    async fn stop(self) {
        drop((self.view, self.calibration, self.session, self.catalog));
        self.server.stop().await;
        self.slave.abort();
        let _ = self.slave.await;
        self.dir.cleanup().expect("清理测试工程与写入凭据");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fixture_matrix_edits_commits_and_reads_back_all_kinds() {
    let mut harness = Harness::start().await;
    let fixtures = calibration::fixtures();
    assert_eq!(fixtures.len(), 24);

    let items = harness.catalog_items().await;
    assert_eq!(
        items.len(),
        fixtures.len(),
        "A2L 应暴露全部 24 项夹具且不含大 Map"
    );
    for fixture in fixtures {
        let item = items
            .iter()
            .find(|item| item.id == fixture.name)
            .unwrap_or_else(|| panic!("清单缺少 {}", fixture.name));
        assert_eq!(item.name, fixture.name);
        assert_eq!(
            item.address,
            fixture_address(fixture),
            "{} 地址",
            fixture.name
        );
        assert_eq!(
            item.data_type,
            format!("{:?}", fixture.elem).to_ascii_lowercase(),
            "{} 类型",
            fixture.name
        );
        assert_eq!(item.unit, fixture.unit, "{} 单位", fixture.name);
        assert_eq!(item.shape.as_slice(), fixture.dims, "{} 形状", fixture.name);
        let axes: Vec<String> = fixture.axes.iter().map(|axis| (*axis).to_owned()).collect();
        assert_eq!(item.axis_names, axes, "{} 轴", fixture.name);
        assert_eq!(
            item.conversion,
            format!("CM_{}", fixture.name),
            "{} 换算",
            fixture.name
        );

        let initial_raw = harness.read_raw(fixture).await;
        assert_eq!(
            initial_raw.as_slice(),
            fixture.initial_raw,
            "{} 初始原始字节",
            fixture.name
        );
        if !view_unsupported(fixture) {
            let response = harness
                .read_values(fixture.name)
                .await
                .expect("读取初始物理值");
            let initial_physical = fixture.initial_physical_values().expect("夹具初始物理值");
            check_view_response(&response, fixture, fixture.initial_raw, &initial_physical);
        }
    }

    let mut writes = Vec::with_capacity(fixtures.len());
    let mut expected: Vec<(Vec<u8>, Option<Vec<f64>>)> = Vec::with_capacity(fixtures.len());
    for fixture in fixtures {
        if view_unsupported(fixture) {
            let target_physical = fixture.initial_physical_values().expect("初始物理值")[0] + 1.0;
            assert!(fixture.contains_physical(target_physical));
            let bytes = fixture
                .encode_physical(&[target_physical])
                .expect("64 位夹具目标可编码");
            assert_ne!(
                bytes.as_slice(),
                fixture.initial_raw,
                "{} 目标应变化",
                fixture.name
            );
            writes.push(p::WriteRequest {
                symbol: fixture.name.to_owned(),
                address: fixture_address(fixture),
                len: u32::try_from(fixture.byte_len()).expect("夹具长度"),
                value: Some(target_physical),
                ..Default::default()
            });
            expected.push((bytes, None));
            continue;
        }

        let bytes = edited_raw(fixture);
        let physical = fixture.decode_physical(&bytes).expect("编辑后物理值可解");
        let prepared = harness
            .prepare(p::CalibrationValues {
                symbol: fixture.name.to_owned(),
                shape: fixture.dims.to_vec(),
                values: physical.clone(),
            })
            .await
            .expect("预检编辑值")
            .into_inner();
        assert_eq!(prepared.symbol, fixture.name);
        assert_eq!(prepared.address, fixture_address(fixture));
        assert_eq!(
            prepared.len,
            u32::try_from(fixture.byte_len()).expect("夹具长度")
        );
        assert_eq!(
            prepared.data_hex,
            hex_spaced(&bytes),
            "{} 预检编码",
            fixture.name
        );
        writes.push(prepared);
        expected.push((bytes, Some(physical)));
    }

    let result = harness
        .write_batch(writes)
        .await
        .expect("提交全类型标定批次")
        .into_inner();
    assert!(result.committed, "{}", result.failure);
    assert!(result.unrestored.is_empty(), "{:?}", result.unrestored);
    assert_eq!(result.written.len(), fixtures.len());

    for (index, (fixture, response)) in fixtures.iter().zip(&result.written).enumerate() {
        let (raw, _) = &expected[index];
        assert_eq!(response.symbol, fixture.name);
        assert_eq!(response.address, fixture_address(fixture));
        assert_eq!(
            response.len,
            u32::try_from(fixture.byte_len()).expect("夹具长度")
        );
        assert!(response.range_checked, "{} 应做量程校验", fixture.name);
        let range = response.range.as_ref().expect("带量程响应");
        assert_close(
            range.min,
            fixture.min,
            &format!("{} 响应下限", fixture.name),
        );
        assert_close(
            range.max,
            fixture.max,
            &format!("{} 响应上限", fixture.name),
        );
        let first_physical = fixture.decode_physical(raw).expect("夹具物理值可解")[0];
        assert_close(
            range.physical,
            first_physical,
            &format!("{} 响应物理值", fixture.name),
        );
        assert_eq!(
            response.before_hex,
            hex_spaced(fixture.initial_raw),
            "{} 写前快照",
            fixture.name
        );
        assert_eq!(
            response.after_hex,
            hex_spaced(raw),
            "{} 写后字节",
            fixture.name
        );
    }

    for (index, fixture) in fixtures.iter().enumerate() {
        let (raw, physical) = &expected[index];
        let read_back = harness.read_raw(fixture).await;
        assert_eq!(
            read_back.as_slice(),
            raw.as_slice(),
            "{} 独立原始读回",
            fixture.name
        );
        if let Some(physical) = physical {
            let response = harness
                .read_values(fixture.name)
                .await
                .expect("独立物理值读回");
            check_view_response(&response, fixture, raw, physical);
        }
    }

    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fixture_matrix_rejects_invalid_edits_without_device_writes() {
    let mut harness = Harness::start().await;
    let representatives = [
        "cal_value_u16_battery",
        "cal_curve_f32",
        "cal_map_f32",
        "cal_val_blk_i32",
        "cal_ascii_label",
        "cal_axis_y3",
        "cal_multi_4d_i16",
    ];

    for symbol in representatives {
        let fixture = calibration::fixture(symbol).expect("代表夹具必须存在");
        let baseline_bytes = harness.read_raw(fixture).await;
        assert_eq!(
            baseline_bytes.as_slice(),
            fixture.initial_raw,
            "{symbol} 初始原始字节"
        );
        let baseline = harness
            .read_values(symbol)
            .await
            .expect("读取基线")
            .into_inner();
        assert_eq!(baseline.symbol, symbol);
        assert_eq!(baseline.shape.as_slice(), fixture.dims);
        let initial_physical = fixture.initial_physical_values().expect("初始物理值");
        assert_eq!(baseline.values.len(), initial_physical.len());
        for (actual, expected) in baseline.values.iter().zip(&initial_physical) {
            assert_close(*actual, *expected, &format!("{symbol} 初始物理值"));
        }

        let mut out_of_range = baseline.clone();
        let bad_index = out_of_range.values.len() - 1;
        out_of_range.values[bad_index] = fixture.max + 1.0;
        let error = harness
            .prepare(out_of_range)
            .await
            .expect_err("越界值应在预检阶段拒绝");
        assert_eq!(
            error.code(),
            Code::InvalidArgument,
            "{symbol}: {}",
            error.message()
        );
        assert!(
            error.message().contains(symbol),
            "{symbol}: {}",
            error.message()
        );
        let position = format!("第 {} 个值", bad_index + 1);
        assert!(
            error.message().contains(&position),
            "{symbol}: {}",
            error.message()
        );

        if fixture.kind == CalibrationKind::Ascii {
            let mut embedded_null = baseline.clone();
            embedded_null.values[1] = 0.0;
            let error = harness
                .prepare(embedded_null)
                .await
                .expect_err("ASCII 内嵌空字节应在预检阶段拒绝");
            assert_eq!(
                error.code(),
                Code::InvalidArgument,
                "{symbol}: {}",
                error.message()
            );
            assert!(
                error.message().contains(symbol),
                "{symbol}: {}",
                error.message()
            );
            assert!(
                error.message().contains("第 2 字节为空字节"),
                "{symbol}: {}",
                error.message()
            );
            assert!(
                error.message().contains("第 3 字节"),
                "{symbol}: {}",
                error.message()
            );
        }

        let mut wrong_shape = baseline.clone();
        if fixture.kind == CalibrationKind::MultiDim {
            wrong_shape.shape = fixture.dims.iter().rev().copied().collect();
            assert_ne!(wrong_shape.shape.as_slice(), fixture.dims);
        } else if let Some(first) = wrong_shape.shape.first_mut() {
            *first += 1;
        } else {
            wrong_shape.shape.push(1);
        }
        let error = harness
            .prepare(wrong_shape)
            .await
            .expect_err("维度不符应在预检阶段拒绝");
        assert_eq!(
            error.code(),
            Code::InvalidArgument,
            "{symbol}: {}",
            error.message()
        );
        assert!(
            error.message().contains("形状或元素数量"),
            "{symbol}: {}",
            error.message()
        );

        let mut short_values = baseline.clone();
        short_values.values.pop();
        let error = harness
            .prepare(short_values)
            .await
            .expect_err("元素数量不符应在预检阶段拒绝");
        assert_eq!(
            error.code(),
            Code::InvalidArgument,
            "{symbol}: {}",
            error.message()
        );
        assert!(
            error.message().contains("形状或元素数量"),
            "{symbol}: {}",
            error.message()
        );

        let bad_bytes = if fixture.kind == CalibrationKind::Ascii {
            let mut bytes = fixture.initial_raw.to_vec();
            bytes[3] = 0x1f;
            bytes
        } else {
            let mut physical = initial_physical.clone();
            physical[0] = fixture.max + 1.0;
            encode_physical_unchecked(fixture, &physical)
        };
        assert_eq!(bad_bytes.len(), fixture.byte_len());
        let bad_write = p::WriteRequest {
            symbol: fixture.name.to_owned(),
            address: fixture_address(fixture),
            len: u32::try_from(bad_bytes.len()).expect("字节长度"),
            data_hex: hex_spaced(&bad_bytes),
            ..Default::default()
        };
        let result = harness
            .write_batch(vec![bad_write])
            .await
            .expect("越界或非法内容应返回批次结果")
            .into_inner();
        assert!(!result.committed, "{} 应拒绝越界或非法内容", fixture.name);
        assert!(result.unrestored.is_empty(), "{:?}", result.unrestored);
        assert!(result.written.is_empty());
        assert!(
            result.failure.contains(fixture.name),
            "{}: {}",
            fixture.name,
            result.failure
        );
        if fixture.kind == CalibrationKind::Ascii {
            assert!(
                result.failure.contains("第 4 字节"),
                "{}: {}",
                fixture.name,
                result.failure
            );
        } else {
            assert!(
                result.failure.contains("第 1 个值"),
                "{}: {}",
                fixture.name,
                result.failure
            );
        }

        let short_bytes = &fixture.initial_raw[..fixture.byte_len() - 1];
        let width_write = p::WriteRequest {
            symbol: fixture.name.to_owned(),
            address: fixture_address(fixture),
            len: u32::try_from(short_bytes.len()).expect("短字节长度"),
            data_hex: hex_spaced(short_bytes),
            ..Default::default()
        };
        let result = harness
            .write_batch(vec![width_write])
            .await
            .expect("宽度不符应返回批次结果")
            .into_inner();
        assert!(!result.committed, "{} 应拒绝截短宽度", fixture.name);
        assert!(result.unrestored.is_empty(), "{:?}", result.unrestored);
        assert!(result.written.is_empty());
        assert!(
            result.failure.contains(&fixture_address(fixture)),
            "{}: {}",
            fixture.name,
            result.failure
        );

        let after = harness.read_raw(fixture).await;
        assert_eq!(
            after.as_slice(),
            baseline_bytes.as_slice(),
            "{} 拒绝后设备字节必须保持不变",
            fixture.name
        );
    }

    for symbol in ["cal_value_u64_odometer", "cal_value_i64_balance"] {
        let fixture = calibration::fixture(symbol).expect("64 位夹具必须存在");
        let before = harness.read_raw(fixture).await;
        assert_eq!(
            before.as_slice(),
            fixture.initial_raw,
            "{symbol} 初始原始字节"
        );

        let read_error = harness
            .read_values(symbol)
            .await
            .expect_err("64 位夹具读取应明确拒绝");
        assert_eq!(
            read_error.code(),
            Code::FailedPrecondition,
            "{symbol}: {}",
            read_error.message()
        );
        assert!(
            read_error.message().contains(symbol),
            "{symbol}: {}",
            read_error.message()
        );
        assert!(
            read_error.message().contains("无法无损编辑"),
            "{symbol}: {}",
            read_error.message()
        );

        let prepare_error = harness
            .prepare(p::CalibrationValues {
                symbol: symbol.to_owned(),
                shape: fixture.dims.to_vec(),
                values: fixture.initial_physical_values().expect("初始物理值"),
            })
            .await
            .expect_err("64 位夹具预检应明确拒绝");
        assert_eq!(
            prepare_error.code(),
            Code::FailedPrecondition,
            "{symbol}: {}",
            prepare_error.message()
        );
        assert!(
            prepare_error.message().contains("无法无损编辑"),
            "{symbol}: {}",
            prepare_error.message()
        );

        let after = harness.read_raw(fixture).await;
        assert_eq!(after.as_slice(), before.as_slice());
    }

    harness.stop().await;
}

#[tokio::test]
async fn parameterized_maps_preserve_every_neighbour_and_reject_invalid_shapes() {
    for (rows, cols) in [(13_usize, 19_usize), (64, 64)] {
        let definition = format!(
            r#"
    /begin AXIS_PTS win_x "" 0xB100 NO_INPUT_QUANTITY RL_UWORD 0 NO_COMPU_METHOD {cols} 0 65535
    /end AXIS_PTS
    /begin AXIS_PTS win_y "" 0xB200 NO_INPUT_QUANTITY RL_UWORD 0 NO_COMPU_METHOD {rows} 0 65535
    /end AXIS_PTS
    /begin CHARACTERISTIC window_map "" MAP 0x9000 RL_UWORD 0 NO_COMPU_METHOD 0 65535
      MATRIX_DIM {cols} {rows}
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD {cols} 0 65535
        AXIS_PTS_REF win_x
      /end AXIS_DESCR
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD {rows} 0 65535
        AXIS_PTS_REF win_y
      /end AXIS_DESCR
    /end CHARACTERISTIC
  /end MODULE"#
        );
        let mut h =
            Harness::with_a2l(calibration_matrix_a2l().replace("  /end MODULE", &definition)).await;
        let mut map = h
            .read_values("window_map")
            .await
            .expect("原生 Map")
            .into_inner();
        assert_eq!(map.shape, [rows as u32, cols as u32]);
        let mut expected = vec![0_u16; rows * cols];
        for (r, c, height, width, base) in [
            (0, 0, rows, cols, 100),
            (rows - 1, 0, 1, cols, 9000),
            (1, cols - 8, 12, 8, 12000),
        ] {
            for y in r..r + height {
                for x in c..c + width {
                    let index = y * cols + x;
                    expected[index] = base + index as u16;
                    map.values[index] = f64::from(expected[index]);
                }
            }
            let request = h.prepare(map.clone()).await.expect("预检").into_inner();
            let result = h
                .write_batch(vec![request])
                .await
                .expect("写入")
                .into_inner();
            assert!(result.committed, "{}", result.failure);
            let bytes = h.read_raw(calibration::big_map()).await;
            let encoded: Vec<_> = expected.iter().flat_map(|v| v.to_le_bytes()).collect();
            assert_eq!(bytes[..encoded.len()], encoded);
            assert_eq!(
                bytes[encoded.len()..],
                calibration::big_map().initial_raw[encoded.len()..]
            );
        }
        let baseline = h.read_raw(calibration::big_map()).await;
        let mut bad_shape = map.clone();
        bad_shape.shape[0] += 1;
        let mut extra = map.clone();
        extra.values.push(1.);
        map.values[rows * cols - 1] = 65536.;
        for invalid in [bad_shape, extra, map] {
            assert!(h.prepare(invalid).await.is_err());
            assert_eq!(h.read_raw(calibration::big_map()).await, baseline);
        }
        h.stop().await;
    }
}
