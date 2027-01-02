//! 验收（M9-01）：统一适配模型的三方组合与线上形状。
//!
//! 一个夹具（回放日志）三条路径：直连（同进程读事件流）、线格式往返（编码
//! 解码再读回来）、旧客户端（旧 RPC）。组合各测一次：
//!
//! - 新客户端对旧服务：旧服务只认旧 RPC，新调用拿回 `Unimplemented`，只允许
//!   明确等价的旧只读投影，缺控制或写入能力直接拒绝。
//! - 旧客户端对新服务：`Observation` 的 daq=1/can=2 与旧样本流原样保留。
//! - 新客户端对新服务：能力查询、版本协商、带版本订阅。
#![allow(clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use openape_cal_core::adapter::{
    Capability, CapabilitySet, EventData, LegacyProjection, LegacyRefusal, SourceId,
    legacy_projection,
};
use openape_daemon::adapter::{from_proto, to_proto};
use openape_daemon::{boot, server::build_router, service::OpenApeService};
use openape_diag::Metrics;
use openape_proto::{
    self as p, adapter_config_client::AdapterConfigClient, adapter_server::Adapter as _,
    observation_sample::Sample, observation_server::Observation as _,
    recording_server::Recording as _,
};
use prost::Message as _;
use tokio_stream::StreamExt;
use tonic::{Code, Request};

const DBC: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/dbc/typical.dbc"
);

/// 一份夹具：CAN 信号帧 + 一条 DTO。时间差 50 ms 是要核的间隔。
const LOG: &str = "Begin Triggerblock
0.000000 1 Tx 111 1 00
0.150000 1 Rx 100 8 10 27 50 00 00 00 00 00
0.200000 1 Rx 601 3 00 34 12
End TriggerBlock
";

/// 起一台回放模式的 daemon。每次调用都是一次新的"启动"。
async fn replay_state(
    dir_name: &str,
) -> (Arc<openape_daemon::service::AppState>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("{dir_name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("目录");
    let path = dir.join("adapter.asc");
    std::fs::write(&path, LOG).expect("日志");
    let args = boot::Args::parse_from([
        "openaped",
        "--dbc",
        DBC,
        "--sample",
        "0x403c:2",
        "--replay",
        path.to_str().expect("路径"),
        "--state-dir",
        dir.to_str().expect("目录"),
    ]);
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("装载");
    (state, dir)
}

fn subscribe_request(
    versions: Vec<u32>,
    capabilities: &[&str],
) -> Request<p::VersionedSubscribeRequest> {
    Request::new(p::VersionedSubscribeRequest {
        versions,
        capabilities: capabilities
            .iter()
            .map(|label| (*label).to_owned())
            .collect(),
        source_id: String::new(),
        expected_epoch: None,
    })
}

#[tokio::test]
async fn a_new_service_declares_its_capabilities_and_negotiates() {
    let (state, dir) = replay_state("openape-adapter-caps").await;
    let service = OpenApeService::new(Arc::clone(&state));
    let caps = service
        .query_capabilities(Request::new(p::Empty {}))
        .await
        .expect("能力查询")
        .into_inner();

    assert_eq!(caps.instance_id, state.instance().to_string());
    assert_eq!(caps.versions, vec![1], "本版流模型版本");
    assert_eq!(caps.config_revision, 0, "启动时代次为 0");
    assert_eq!(caps.connection_epoch, 1, "首次建链代次为 1");
    assert_eq!(caps.active_source, "replay");

    let socketcan = caps
        .sources
        .iter()
        .find(|source| source.source_id == "socketcan")
        .expect("硬件后端要登记");
    assert!(
        socketcan
            .capabilities
            .iter()
            .any(|cap| cap == "raw_transmit")
    );
    assert_eq!(
        socketcan.capabilities.iter().any(|cap| cap == "enumerate"),
        openape_assembly::backend::Backend::SocketCan.supports_enumeration(),
        "枚举能力与后端自己说的一致"
    );
    let zlg = caps
        .sources
        .iter()
        .find(|source| source.source_id == "zlg")
        .expect("周立功后端要登记");
    assert!(
        !zlg.capabilities.iter().any(|cap| cap == "enumerate"),
        "没有非侵入发现接口就不声明枚举"
    );
    assert_eq!(zlg.enumeration, "unsupported");
    assert!(!zlg.diagnostic.is_empty(), "不支持要说清原因");
    let replay = caps
        .sources
        .iter()
        .find(|source| source.source_id == "replay")
        .expect("回放要登记");
    assert!(replay.capabilities.iter().any(|cap| cap == "raw_receive"));
    assert!(
        !replay.capabilities.iter().any(|cap| cap == "raw_transmit"),
        "回放是单向观察"
    );
    assert_eq!(replay.enumeration, "unsupported");
    assert!(
        caps.sources
            .iter()
            .any(|source| source.source_id == "a2l"
                && source.capabilities.iter().any(|c| c == "write")),
        "描述文件来源也要声明写入能力"
    );

    // 版本协商取交集最高项；空版本不是"随便"。
    assert!(
        service
            .subscribe_versioned(subscribe_request(vec![1], &["dto_stream"]))
            .await
            .is_ok()
    );
    let empty_versions = service
        .subscribe_versioned(subscribe_request(Vec::new(), &["dto_stream"]))
        .await
        .expect_err("空版本要拒绝");
    assert_eq!(empty_versions.code(), Code::FailedPrecondition);
    assert!(
        empty_versions.message().contains("版本"),
        "{empty_versions}"
    );
    let no_common = service
        .subscribe_versioned(subscribe_request(vec![2], &["dto_stream"]))
        .await
        .expect_err("没有共同版本要拒绝");
    assert!(no_common.message().contains("共同"), "{no_common}");

    let mut absent = subscribe_request(vec![1], &["dto_stream"]);
    absent.get_mut().source_id = "missing-source".into();
    assert_eq!(
        service
            .subscribe_versioned(absent)
            .await
            .expect_err("未接入来源不能占用名额")
            .code(),
        Code::NotFound,
    );
    // 未知标签点名、空选择拒绝、缺能力点名。
    let unknown = service
        .subscribe_versioned(subscribe_request(vec![1], &["nope"]))
        .await
        .expect_err("未知标签");
    assert_eq!(unknown.code(), Code::InvalidArgument);
    assert!(unknown.message().contains("nope"), "{unknown}");
    let empty = service
        .subscribe_versioned(subscribe_request(vec![1], &[]))
        .await
        .expect_err("空选择");
    assert_eq!(empty.code(), Code::InvalidArgument);
    assert!(empty.message().contains("至少一项"), "{empty}");
    let missing = service
        .subscribe_versioned(subscribe_request(vec![1], &["write"]))
        .await
        .expect_err("回放没有写入能力");
    assert_eq!(missing.code(), Code::FailedPrecondition);
    assert!(missing.message().contains("write"), "{missing}");

    let command = service
        .subscribe_versioned(subscribe_request(vec![1], &["xcp_commands"]))
        .await
        .expect_err("控制命令不能作为观测流订阅");
    assert_eq!(command.code(), Code::FailedPrecondition);
    assert!(command.message().contains("xcp_commands"));
    // 陈旧代次：请求来自重连之前，直接拒绝。
    let stale = service
        .subscribe_versioned(Request::new(p::VersionedSubscribeRequest {
            versions: vec![1],
            capabilities: vec!["dto_stream".to_owned()],
            source_id: String::new(),
            expected_epoch: Some(99),
        }))
        .await
        .expect_err("旧代次");
    assert_eq!(stale.code(), Code::FailedPrecondition);
    assert!(stale.message().contains("99"), "{stale}");

    drop(service);
    drop(state);
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test]
async fn direct_and_wire_paths_agree_on_one_fixture() {
    let (state, dir) = replay_state("openape-adapter-wire").await;
    let service = OpenApeService::new(Arc::clone(&state));

    // 两条路都在回放结束前订阅：广播流只送订阅之后的事件。
    let mut direct_reader = {
        let link = state.link().await;
        link.capture()
            .expect("回放有采集")
            .events()
            .expect("回放带了事件流")
            .subscribe()
    };
    let mut stream = service
        .subscribe_versioned(subscribe_request(
            vec![1],
            &["raw_receive", "dto_stream", "signal_values"],
        ))
        .await
        .expect("订阅")
        .into_inner();

    // 直连：同进程读采集泵的事件流，不经 gRPC。
    let direct = {
        let mut collected = Vec::new();
        while let Ok(Some(record)) =
            tokio::time::timeout(Duration::from_millis(200), direct_reader.recv()).await
        {
            collected.push(record.event().clone());
        }
        collected
    };
    // DBC 绑定了全部信号：EngineData 的四条都解出来，各占一条事件。
    assert_eq!(
        direct
            .iter()
            .map(|event| event.data().label())
            .collect::<Vec<_>>(),
        vec![
            "raw_can", "raw_can", "signal", "signal", "signal", "signal", "raw_can", "xcp_dto"
        ],
        "原始帧、已解析信号与 DTO 在同一条流上，顺序固定"
    );
    assert_eq!(
        direct
            .iter()
            .map(|event| event.identity().seq().get())
            .collect::<Vec<_>>(),
        (0..8).collect::<Vec<_>>(),
        "序号从 0 起，扇出前分配"
    );
    assert_eq!(
        direct
            .iter()
            .map(|event| event.timestamp_us())
            .collect::<Vec<_>>(),
        vec![
            0, 150_000, 150_000, 150_000, 150_000, 150_000, 200_000, 200_000
        ],
        "同一夹具的相对时间差：0、150 ms、200 ms，后两帧间隔 50 ms"
    );
    match direct[2].data() {
        EventData::Signal(value) => {
            assert_eq!(value.measurement().as_str(), "can:00000100:EngineSpeed");
            assert_eq!(value.raw(), Some(10_000));
            assert!((value.physical() - 2500.0).abs() < 1e-9);
            assert_eq!(value.unit(), "rpm");
        }
        other => panic!("第二条应是信号，实际 {}", other.label()),
    }
    match direct[7].data() {
        EventData::XcpDto(dto) => {
            assert_eq!(dto.pid(), 0);
            assert_eq!(dto.payload(), &[0x34, 0x12]);
        }
        other => panic!("最后一条应是 DTO，实际 {}", other.label()),
    }

    // 线格式：收包、编码解码、再读回域事件。
    let mut over_the_wire = Vec::new();
    let mut rounds = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(result) = stream.next().await {
            let message = result.expect("事件");
            assert_eq!(message.version, 1, "版本号写在每条消息上");
            // 真上线一遍：编码、解码、再转回域类型。
            let bytes = message.encode_to_vec();
            let decoded = p::AdapterEvent::decode(bytes.as_slice()).expect("线格式要解得回来");
            assert_eq!(decoded, message, "编码解码不能丢字段");
            let record = from_proto(&decoded).expect("域事件要读得回来");
            let mut roundtrip = to_proto(1, &record);
            // 交付序号属于订阅，域记录只保存来源序号。
            assert_eq!(message.delivery_seq, rounds.len() as u64 + 1);
            roundtrip.delivery_seq = message.delivery_seq;
            assert_eq!(roundtrip, message, "域类型与线格式来回一趟必须一致");
            over_the_wire.push(record.event().clone());
            rounds.push(message);
        }
    })
    .await
    .expect("流要收尾");
    assert_eq!(rounds.len(), 8, "八条事件一条不少");

    for (index, (wire, local)) in over_the_wire.iter().zip(direct.iter()).enumerate() {
        assert_eq!(
            wire, local,
            "第 {index} 条在直连与线格式两条路上必须一模一样"
        );
    }
    assert_eq!(
        over_the_wire[0].identity().instance(),
        state.instance(),
        "实例标识来自流元数据"
    );
    assert_eq!(over_the_wire[0].identity().source().as_str(), "default");
    assert_eq!(over_the_wire[0].identity().epoch().get(), 1);
    assert_eq!(over_the_wire[0].config_revision().get(), 0);
    assert_eq!(
        over_the_wire[0].time().origin().label(),
        "replay_origin",
        "回放沿用 D-25 原点"
    );
    assert!(over_the_wire[0].time().anomaly().is_none(), "时间正常");

    drop(service);
    drop(state);
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test]
async fn an_old_client_keeps_its_legacy_shape_on_the_new_service() {
    let (state, dir) = replay_state("openape-adapter-legacy").await;
    let service = OpenApeService::new(Arc::clone(&state));

    // 两条旧流都在回放结束前订阅：广播流只送订阅之后的样本。
    let mut samples = service
        .stream_samples(Request::new(p::StreamRequest {}))
        .await
        .expect("旧流照旧")
        .into_inner();
    let mut mixed = service
        .stream_mixed(Request::new(p::MixedRequest {
            can_ids: vec!["can:00000100:EngineSpeed".to_owned()],
        }))
        .await
        .expect("旧观测照旧")
        .into_inner();

    // 旧客户端的第一条路：旧样本流（Recording.StreamSamples）。
    let sample = tokio::time::timeout(Duration::from_secs(2), samples.next())
        .await
        .expect("不该超时")
        .expect("有一条")
        .expect("样本");
    assert_eq!(sample.pid, 0, "旧样本流的 pid 语义不变");
    assert_eq!(sample.payload, vec![0x34, 0x12]);
    assert_eq!(sample.timestamp_us, 200_000, "旧流时间戳照旧");

    // 旧客户端的第二条路：混合观测，daq=1 与 can=2 原样保留。
    let mut seen = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(result) = mixed.next().await {
            match result.expect("样本").sample.expect("来源") {
                Sample::Can(value) => seen.push((
                    "can",
                    value.id,
                    value.raw,
                    value.physical,
                    value.timestamp_us,
                )),
                Sample::Daq(value) => {
                    assert_eq!(value.pid, 0);
                    assert_eq!(value.payload, vec![0x34, 0x12]);
                    seen.push(("daq", String::new(), 0, 0.0, value.timestamp_us));
                }
            }
        }
    })
    .await
    .expect("流要收尾");
    assert_eq!(seen.len(), 2, "旧观测仍只有 daq 与 can 两种样本");
    // 两个独立订阅同时就绪时 select! 可以先返回任一来源。旧协议保证采集时标，
    // 不保证跨队列的唤醒顺序。按时标对齐后仍逐条核对来源、信号和值。
    seen.sort_by_key(|sample| sample.4);
    assert_eq!(seen[0].0, "can");
    assert_eq!(seen[0].1, "can:00000100:EngineSpeed");
    assert_eq!(seen[0].2, 10_000, "旧字段的原值不变");
    assert!((seen[0].3 - 2500.0).abs() < 1e-9, "旧字段的物理值不变");
    assert_eq!(seen[0].4, 150_000);
    assert_eq!(seen[1].0, "daq");
    assert_eq!(seen[1].4, 200_000);

    // 旧观测里的未知信号仍是一条明确诊断，不是空流。
    let unknown = service
        .stream_mixed(Request::new(p::MixedRequest {
            can_ids: vec!["can:00000100:NoSuchSignal".to_owned()],
        }))
        .await
        .expect_err("未知信号要报错");
    assert_eq!(unknown.code(), Code::InvalidArgument);

    drop(service);
    drop(state);
    std::fs::remove_dir_all(dir).expect("清理");
}

/// 旧服务：只认旧 RPC，新 RPC 一律回 `Unimplemented`。
struct OldService;

#[tonic::async_trait]
impl p::adapter_server::Adapter for OldService {
    type SubscribeVersionedStream =
        tokio_stream::wrappers::ReceiverStream<Result<p::AdapterEvent, tonic::Status>>;

    async fn query_capabilities(
        &self,
        _request: Request<p::Empty>,
    ) -> Result<tonic::Response<p::AdapterCapabilities>, tonic::Status> {
        Err(tonic::Status::unimplemented("旧版本没有能力查询"))
    }

    async fn subscribe_versioned(
        &self,
        _request: Request<p::VersionedSubscribeRequest>,
    ) -> Result<tonic::Response<Self::SubscribeVersionedStream>, tonic::Status> {
        Err(tonic::Status::unimplemented("旧版本没有带版本订阅"))
    }
}

#[tokio::test]
async fn a_new_client_on_an_old_service_only_accepts_the_equivalent_projection() {
    // 新客户端先问能力：旧服务回 Unimplemented。
    let error = OldService
        .query_capabilities(Request::new(p::Empty {}))
        .await
        .expect_err("旧服务没有这个 RPC");
    assert_eq!(error.code(), Code::Unimplemented);

    // 只读 DTO 流：明确等价，允许退到旧样本流。
    let only_dto = CapabilitySet::of([Capability::DtoStream]);
    let projection = legacy_projection(&only_dto, false).expect("等价投影");
    assert_eq!(projection, LegacyProjection::DtoStream);
    assert_eq!(projection.rpc(), "openape.v1.Recording/StreamSamples");

    // 要事件身份：旧投影给不出，拒绝而不是静默丢字段。
    assert_eq!(
        legacy_projection(&only_dto, true),
        Err(LegacyRefusal::IdentityNotProjectable)
    );

    // 缺控制或写入能力：直接拒绝。
    for capability in [
        Capability::XcpCommands,
        Capability::Write,
        Capability::RawTransmit,
        Capability::RawReceive,
    ] {
        let refusal = legacy_projection(&CapabilitySet::of([capability]), false)
            .expect_err("缺能力不给旧投影");
        assert_eq!(refusal, LegacyRefusal::Missing { capability });
        assert!(
            refusal.to_string().contains(capability.label()),
            "{refusal}"
        );
    }

    // 空选择也不是"随便给点什么"。
    assert_eq!(
        legacy_projection(&CapabilitySet::new(), false),
        Err(LegacyRefusal::NothingRequested)
    );

    // 已解析信号 + DTO 走旧混合观测，两者都在旧服务上。
    let mixed = CapabilitySet::of([Capability::DtoStream, Capability::SignalValues]);
    assert_eq!(
        legacy_projection(&mixed, false).expect("等价投影"),
        LegacyProjection::MixedObservation
    );
}

#[tokio::test]
async fn a_restarted_daemon_is_a_new_instance_on_the_same_source() {
    let (first, dir) = replay_state("openape-adapter-restart").await;
    let (second, _) = replay_state("openape-adapter-restart").await;
    assert_ne!(
        first.instance(),
        second.instance(),
        "两次启动是两个实例，靠实例标识区分"
    );
    assert_eq!(first.active_source(), &SourceId::constant("replay"));
    assert_eq!(
        first.active_source(),
        second.active_source(),
        "同一夹具来源不变"
    );
    // 两边的事件来源都是旧单源的固定投影，不是来源名本身。
    let events = first
        .link()
        .await
        .capture()
        .expect("采集")
        .events()
        .expect("事件流")
        .metadata()
        .clone();
    assert_eq!(events.source().as_str(), "default");
    assert_eq!(events.epoch().get(), 1, "新实例的代次从 1 起");
    assert_eq!(events.config_revision().get(), 0);
    drop((first, second));
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_real_router_exposes_adapter_config_effective_over_grpc() {
    let (state, dir) = replay_state("openape-adapter-router").await;
    let app = build_router(Arc::clone(&state), &dir.join("empty"));
    // 先绑定监听口再起服务：连接就绪由已监听的套接字保证，不靠等待。
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("gRPC 绑端口");
    let url = format!("http://{}", listener.local_addr().expect("gRPC 地址"));
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = stopped.await;
            })
            .await
            .expect("gRPC 服务");
    });

    let mut client = AdapterConfigClient::connect(url)
        .await
        .expect("连接真实路由上的 gRPC");
    let effective = client
        .effective(Request::new(p::Empty {}))
        .await
        .expect("AdapterConfig/Effective 必须通过 build_router 暴露")
        .into_inner();

    assert_eq!(effective.schema_version, 2);
    assert_eq!(effective.config_revision, 0, "启动时有效配置代次为 0");
    assert_eq!(effective.source_id, "default", "回放沿用旧单源投影");
    assert!(
        effective.fields.is_empty(),
        "启动时没有字段映射：{:?}",
        effective.fields
    );
    assert_eq!(effective.digest.len(), 64, "摘要应为 sha256 十六进制");
    assert!(
        effective.toml.starts_with("schema_version = 2\n"),
        "{}",
        effective.toml
    );
    assert_eq!(
        effective.backend,
        openape_assembly::backend::default_backend().label(),
        "有效配置回读要带上当前后端"
    );
    assert!(
        effective.channel.is_empty(),
        "回放不是 CAN 通道：{}",
        effective.channel
    );

    // 终止监听任务不会等待已接受的连接。连接还持有路由和历史库，
    // Windows 会拒绝删除仍在使用的 SQLite 文件。
    drop(client);
    stop.send(()).expect("发送停服请求");
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("等待所有连接退出")
        .expect("路由任务退出");
    let state = Arc::try_unwrap(state).unwrap_or_else(|_| panic!("仍有路由持有状态"));
    drop(state);
    std::fs::remove_dir_all(dir).expect("清理");
}
