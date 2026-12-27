//! P7 标定视图集成回归：五维上限、ASCII 校验与读取元数据。
#![allow(clippy::expect_used)]

mod support;

use clap::Parser;
use openape_daemon::boot;
use openape_diag::Metrics;
use openape_proto::{
    self as p, calibration_client::CalibrationClient,
    calibration_view_client::CalibrationViewClient, write_lease_client::WriteLeaseClient,
};
use openape_sim_ecu::{SimEcu, SimEcuConfig};
use openape_xcp::eth::HeaderMode;
use std::sync::Arc;
use support::TestDir;
use tokio::{net::UdpSocket, task::JoinHandle};
use tonic::{
    Code, Request, Response, Status,
    transport::{Channel, Endpoint},
};

const ASCII_ADDR: u32 = 0xC000;
const ASCII_NULL_ADDR: u32 = 0xC020;
const ASCII_HIGH_ADDR: u32 = 0xC030;
const FIVE_DIM_ADDR: u32 = 0xC100;
const FIVE_DIM_LARGE_ADDR: u32 = 0xC200;
const SIX_DIM_ADDR: u32 = 0xC300;
const U64_ADDR: u32 = 0xC400;
const I64_ADDR: u32 = 0xC410;
const NO_RANGE_ADDR: u32 = 0xC500;

const ASCII_INITIAL: &[u8] = b"OPENAPE-CAL-001\0";
const ASCII_EDITED: &[u8] = b"OPENAPE-EDT-02\0\0";
const ASCII_FULL: &[u8] = b"OPENAPE-EDIT-002";
const ASCII_NULL_BYTES: [u8; 4] = [b'A', 0, b'B', 0];
const ASCII_HIGH_BYTES: [u8; 4] = [b'A', 0x80, 0, 0];

const A2L: &str = r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
  /begin MODULE ECU ""
    /begin MOD_COMMON ""
      BYTE_ORDER MSB_FIRST
    /end MOD_COMMON
    /begin RECORD_LAYOUT RL_U8
      FNC_VALUES 1 UBYTE ROW_DIR DIRECT
    /end RECORD_LAYOUT
    /begin RECORD_LAYOUT RL_F32
      FNC_VALUES 1 FLOAT32_IEEE ROW_DIR DIRECT
    /end RECORD_LAYOUT
    /begin RECORD_LAYOUT RL_U64
      FNC_VALUES 1 A_UINT64 ROW_DIR DIRECT
    /end RECORD_LAYOUT
    /begin RECORD_LAYOUT RL_I64
      FNC_VALUES 1 A_INT64 ROW_DIR DIRECT
    /end RECORD_LAYOUT
    /begin CHARACTERISTIC cal_ascii "ascii" ASCII 0x0000C000 RL_U8 0 NO_COMPU_METHOD 0 255
      MATRIX_DIM 16
    /end CHARACTERISTIC
    /begin CHARACTERISTIC cal_ascii_null "bad ascii" ASCII 0x0000C020 RL_U8 0 NO_COMPU_METHOD 0 255
      MATRIX_DIM 4
    /end CHARACTERISTIC
    /begin CHARACTERISTIC cal_ascii_high "bad ascii" ASCII 0x0000C030 RL_U8 0 NO_COMPU_METHOD 0 255
      MATRIX_DIM 4
    /end CHARACTERISTIC
    /begin CHARACTERISTIC cal_5d "five dims" VAL_BLK 0x0000C100 RL_F32 0 NO_COMPU_METHOD -10.0 10.0
      MATRIX_DIM 2 2 2 2 2
    /end CHARACTERISTIC
    /begin CHARACTERISTIC cal_5d_large "large five dims" VAL_BLK 0x0000C200 RL_F32 0 NO_COMPU_METHOD -10.0 10.0
      MATRIX_DIM 3 2 2 2 2
    /end CHARACTERISTIC
    /begin CHARACTERISTIC cal_6d "six dims" VAL_BLK 0x0000C300 RL_F32 0 NO_COMPU_METHOD -10.0 10.0
      MATRIX_DIM 2 2 2 2 2 2
    /end CHARACTERISTIC
    /begin CHARACTERISTIC cal_u64 "u64" VALUE 0x0000C400 RL_U64 0 NO_COMPU_METHOD 0 1000000
    /end CHARACTERISTIC
    /begin CHARACTERISTIC cal_i64 "i64" VALUE 0x0000C410 RL_I64 0 NO_COMPU_METHOD -1000000 1000000
    /end CHARACTERISTIC
    /begin CHARACTERISTIC cal_no_range "no range" VALUE 0x0000C500 RL_F32 0 NO_COMPU_METHOD 10.0 0.0
    /end CHARACTERISTIC
  /end MODULE
/end PROJECT
"#;

fn five_dim_values() -> Vec<f32> {
    (0..32).map(|index| (index as f32 - 16.0) * 0.25).collect()
}

fn f32_le_bytes(values: &[f32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn f64_values(values: &[f32]) -> Vec<f64> {
    values.iter().copied().map(f64::from).collect()
}

fn spaced_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn signed<T>(message: T, token: &str) -> Request<T> {
    let mut request = Request::new(message);
    request
        .metadata_mut()
        .insert("x-openape-lease", token.parse().expect("写权令牌"));
    request
}

fn metadata<'a>(response: &'a Response<p::CalibrationValues>, key: &str) -> Option<&'a str> {
    response
        .metadata()
        .get(key)
        .and_then(|value| value.to_str().ok())
}

struct Harness {
    dir: TestDir,
    server: JoinHandle<()>,
    slave: JoinHandle<()>,
    view: CalibrationViewClient<Channel>,
    calibration: CalibrationClient<Channel>,
    token: String,
}

impl Harness {
    async fn start() -> Self {
        let dir = TestDir::create("daemon-editor");
        let a2l_path = dir.path().join("editor.a2l");
        std::fs::write(&a2l_path, A2L).expect("写入 A2L 夹具");

        let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
        ecu.poke(ASCII_ADDR, ASCII_INITIAL);
        ecu.poke(ASCII_NULL_ADDR, &ASCII_NULL_BYTES);
        ecu.poke(ASCII_HIGH_ADDR, &ASCII_HIGH_BYTES);
        let five_values = five_dim_values();
        let five_bytes = f32_le_bytes(&five_values);
        assert_eq!(five_bytes.len(), 128);
        ecu.poke(FIVE_DIM_ADDR, &five_bytes);
        ecu.poke(FIVE_DIM_LARGE_ADDR, &[0u8; 192]);
        ecu.poke(SIX_DIM_ADDR, &[0u8; 256]);
        ecu.poke(U64_ADDR, &[0u8; 8]);
        ecu.poke(I64_ADDR, &[0u8; 8]);
        ecu.poke(NO_RANGE_ADDR, &0.5f32.to_le_bytes());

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
        let server = tokio::spawn(async move {
            axum::serve(prepared.listener, prepared.app)
                .await
                .expect("gRPC 服务");
        });

        let channel = Endpoint::from_shared(url)
            .expect("gRPC 地址")
            .connect()
            .await
            .expect("连接 daemon gRPC");
        let mut lease = WriteLeaseClient::new(channel.clone());
        let token = lease
            .acquire(p::ActorRequest {
                kind: "human".into(),
                name: "editor-integration".into(),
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
            calibration: CalibrationClient::new(channel),
            token,
        }
    }

    async fn read(&mut self, symbol: &str) -> Result<Response<p::CalibrationValues>, Status> {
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
        self.server.abort();
        self.slave.abort();
        let _ = self.server.await;
        let _ = self.slave.await;
        self.dir.cleanup().expect("清理测试工程与写入凭据");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn calibration_view_reads_ascii_and_five_dimensions_with_metadata() {
    let mut harness = Harness::start().await;

    let ascii = harness.read("cal_ascii").await.expect("读取 ASCII");
    assert_eq!(ascii.get_ref().symbol, "cal_ascii");
    assert_eq!(ascii.get_ref().shape, vec![16]);
    assert_eq!(
        ascii.get_ref().values,
        ASCII_INITIAL
            .iter()
            .copied()
            .map(f64::from)
            .collect::<Vec<_>>()
    );
    assert_eq!(metadata(&ascii, "x-openape-ascii"), Some("1"));
    let ascii_hex = spaced_hex(ASCII_INITIAL);
    assert_eq!(
        metadata(&ascii, "x-openape-raw-hex"),
        Some(ascii_hex.as_str())
    );
    assert_eq!(metadata(&ascii, "x-openape-min"), Some("0"));
    assert_eq!(metadata(&ascii, "x-openape-max"), Some("255"));

    let five_values = five_dim_values();
    let five = harness.read("cal_5d").await.expect("读取五维标定量");
    assert_eq!(five.get_ref().symbol, "cal_5d");
    assert_eq!(five.get_ref().shape, vec![2, 2, 2, 2, 2]);
    assert_eq!(five.get_ref().values, f64_values(&five_values));
    assert!(five.metadata().get("x-openape-ascii").is_none());
    let five_hex = spaced_hex(&f32_le_bytes(&five_values));
    assert_eq!(
        metadata(&five, "x-openape-raw-hex"),
        Some(five_hex.as_str()),
        "128 字节仍应携带 raw-hex"
    );
    assert_eq!(metadata(&five, "x-openape-min"), Some("-10"));
    assert_eq!(metadata(&five, "x-openape-max"), Some("10"));

    let large = harness
        .read("cal_5d_large")
        .await
        .expect("读取超长五维标定量");
    assert_eq!(large.get_ref().shape, vec![2, 2, 2, 2, 3]);
    assert!(large.metadata().get("x-openape-raw-hex").is_none());
    assert_eq!(metadata(&large, "x-openape-min"), Some("-10"));
    assert_eq!(metadata(&large, "x-openape-max"), Some("10"));

    let no_range = harness.read("cal_no_range").await.expect("读取无量程项");
    assert_eq!(no_range.get_ref().values, vec![0.5]);
    assert!(no_range.metadata().get("x-openape-min").is_none());
    assert!(no_range.metadata().get("x-openape-max").is_none());

    for symbol in ["cal_ascii_null", "cal_ascii_high"] {
        let error = harness
            .read(symbol)
            .await
            .expect_err("非法 ASCII 内存应拒绝读取");
        assert_eq!(
            error.code(),
            Code::InvalidArgument,
            "{symbol}: {}",
            error.message()
        );
        assert!(
            error.message().contains("ASCII"),
            "{symbol}: {}",
            error.message()
        );
    }

    for symbol in ["cal_6d", "cal_u64", "cal_i64"] {
        let error = harness
            .read(symbol)
            .await
            .expect_err("六维与 64 位标定量应保持拒绝");
        assert_eq!(
            error.code(),
            Code::FailedPrecondition,
            "{symbol}: {}",
            error.message()
        );
    }

    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn calibration_view_validates_ascii_and_writes_five_dimensions() {
    let mut harness = Harness::start().await;
    let ascii_before = harness
        .read("cal_ascii")
        .await
        .expect("读取 ASCII 基线")
        .into_inner();

    let ascii_draft = p::CalibrationValues {
        symbol: "cal_ascii".into(),
        shape: vec![16],
        values: ASCII_EDITED.iter().copied().map(f64::from).collect(),
    };
    let ascii_write = harness
        .prepare(ascii_draft)
        .await
        .expect("ASCII 预检")
        .into_inner();
    assert_eq!(ascii_write.symbol, "cal_ascii");
    assert_eq!(ascii_write.len, 16);
    assert_eq!(ascii_write.data_hex, spaced_hex(ASCII_EDITED));

    let full_printable = p::CalibrationValues {
        symbol: "cal_ascii".into(),
        shape: vec![16],
        values: ASCII_FULL.iter().copied().map(f64::from).collect(),
    };
    let full_write = harness
        .prepare(full_printable)
        .await
        .expect("无零填充可打印 ASCII 预检")
        .into_inner();
    assert_eq!(full_write.data_hex, spaced_hex(ASCII_FULL));

    assert!(
        harness
            .prepare(p::CalibrationValues {
                symbol: "cal_ascii".into(),
                shape: vec![16],
                values: vec![0.0; 16],
            })
            .await
            .is_ok(),
        "全零 ASCII 项应可用"
    );

    let mut embedded_null = vec![0.0; 16];
    embedded_null[0] = f64::from(b'A');
    embedded_null[2] = f64::from(b'B');
    let mut control = vec![0.0; 16];
    control[0] = 31.0;
    let mut high = vec![0.0; 16];
    high[0] = 128.0;
    let mut beyond_byte = vec![0.0; 16];
    beyond_byte[0] = 256.0;
    let mut negative = vec![0.0; 16];
    negative[0] = -1.0;
    for (reason, values) in [
        ("内嵌空", embedded_null),
        ("控制字节", control),
        ("高位字节", high),
        ("字节上界", beyond_byte),
        ("负数", negative),
    ] {
        let error = harness
            .prepare(p::CalibrationValues {
                symbol: "cal_ascii".into(),
                shape: vec![16],
                values,
            })
            .await
            .expect_err("非法 ASCII 应在预检阶段拒绝");
        assert_eq!(
            error.code(),
            Code::InvalidArgument,
            "{reason}: {}",
            error.message()
        );
    }
    assert_eq!(
        harness
            .read("cal_ascii")
            .await
            .expect("预检不写入")
            .into_inner(),
        ascii_before,
        "预检与拒绝都不得改动设备"
    );

    let five_values = five_dim_values();
    let mut five_draft = harness
        .read("cal_5d")
        .await
        .expect("读取五维基线")
        .into_inner();
    five_draft.values[0] = 7.5;
    five_draft.values[31] = -3.25;
    let five_write = harness
        .prepare(five_draft.clone())
        .await
        .expect("五维预检")
        .into_inner();
    let mut expected_five = five_values;
    expected_five[0] = 7.5;
    expected_five[31] = -3.25;
    assert_eq!(five_write.len, 128);
    assert_eq!(
        five_write.data_hex,
        spaced_hex(&f32_le_bytes(&expected_five))
    );

    let mut wrong_shape = five_draft;
    wrong_shape.shape = vec![2, 2, 2, 2];
    let error = harness
        .prepare(wrong_shape)
        .await
        .expect_err("维度不符应拒绝");
    assert_eq!(error.code(), Code::InvalidArgument);

    let unsupported: [(&str, Vec<u32>, Vec<f64>); 3] = [
        ("cal_6d", vec![2; 6], vec![0.0; 64]),
        ("cal_u64", Vec::new(), vec![0.0]),
        ("cal_i64", Vec::new(), vec![0.0]),
    ];
    for (symbol, shape, values) in unsupported {
        let error = harness
            .prepare(p::CalibrationValues {
                symbol: symbol.into(),
                shape,
                values,
            })
            .await
            .expect_err("六维与 64 位标定量应保持拒绝");
        assert_eq!(
            error.code(),
            Code::FailedPrecondition,
            "{symbol}: {}",
            error.message()
        );
    }

    let result = harness
        .write_batch(vec![ascii_write, five_write])
        .await
        .expect("提交预检批次")
        .into_inner();
    assert!(result.committed, "{}", result.failure);
    assert!(result.unrestored.is_empty());
    assert_eq!(result.written.len(), 2);

    let ascii_after = harness.read("cal_ascii").await.expect("ASCII 读回");
    assert_eq!(
        ascii_after.get_ref().values,
        ASCII_EDITED
            .iter()
            .copied()
            .map(f64::from)
            .collect::<Vec<_>>()
    );
    assert_eq!(metadata(&ascii_after, "x-openape-ascii"), Some("1"));
    let edited_hex = spaced_hex(ASCII_EDITED);
    assert_eq!(
        metadata(&ascii_after, "x-openape-raw-hex"),
        Some(edited_hex.as_str())
    );

    let five_after = harness.read("cal_5d").await.expect("五维读回");
    assert_eq!(five_after.get_ref().shape, vec![2, 2, 2, 2, 2]);
    assert_eq!(five_after.get_ref().values, f64_values(&expected_five));

    harness.stop().await;
}
