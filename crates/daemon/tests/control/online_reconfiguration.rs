use super::{capture, empty, support::TestDir};
use clap::Parser;
use openape_daemon::{boot, service::OpenApeService};
use openape_diag::Metrics;
use openape_proto::{
    self as p, adapter_config_server::AdapterConfig as _, adapter_server::Adapter,
    control_server::Control as _, session_server::Session as _, telemetry_server::Telemetry,
};
use openape_sim_ecu::{FaultPoint, ScenarioFault, SimEcu, SimEcuConfig, SimScenario};
use openape_xcp_proto::{Command, CommandCode, ErrorCode};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::UdpSocket, sync::mpsc, time::timeout};
use tokio_stream::StreamExt;
use tonic::{Code, Request};

const LIMIT: Duration = Duration::from_secs(2);
const FLAGS: &str = "xcp:obs_flags";
const RPM: &str = "xcp:obs_rpm";
type Trace = Arc<Mutex<Vec<Command>>>;

// 同 serve_udp 的 Headerless 路径，命令与数据共享同一 socket。
// 只替换时钟，DAQ 编排、读内存、故障注入与响应仍由 SimEcu 执行。
async fn serve(mut ecu: SimEcu, socket: UdpSocket, trace: Trace, mut ticks: mpsc::Receiver<u8>) {
    let mut buffer = [0; 2048];
    let mut peer = None;
    loop {
        tokio::select! {
            received = socket.recv_from(&mut buffer) => {
                let (len, from) = received.expect("接收 XCP 命令");
                peer = Some(from);
                let bytes = &buffer[..len];
                let command = Command::decode(bytes).expect("完整命令");
                trace.lock().expect("设备轨迹").push(command);
                let response = ecu.handle_scenario(bytes).expect("本场景不丢响应");
                socket.send_to(&response.encode(), from).await.expect("命令响应");
            }
            tick = ticks.recv() => {
                let Some(mark) = tick else { return };
                ecu.poke(0x403c, &[mark, 2]);
                ecu.poke(0x4040, &[mark, 4, 5, 6]);
                let out = ecu.on_tick();
                assert_eq!(out.dropped, 0);
                assert_eq!(out.frames.len(), 1);
                socket.send_to(&out.frames[0].data, peer.expect("先连接"))
                    .await.expect("发送本拍 DTO");
            }
        }
    }
}

// 一个 ODT、一个条目。被拒的 SET_DAQ_LIST_MODE 后不能启动新表。
fn check_commands(trace: &Trace, plans: &[(u32, u8, bool)]) {
    let commands = std::mem::take(&mut *trace.lock().expect("设备轨迹"));
    println!("DAQ 设备调用数={} 轨迹={commands:?}", commands.len());
    let mut commands = commands.iter();
    for &(address, size, started) in plans {
        for code in [
            CommandCode::FreeDaq,
            CommandCode::AllocDaq,
            CommandCode::AllocOdt,
            CommandCode::AllocOdtEntry,
            CommandCode::SetDaqPtr,
        ] {
            assert_eq!(commands.next().map(Command::code), Some(code));
        }
        assert!(matches!(
            commands.next(),
            Some(Command::WriteDaq { address: a, size: n, .. }) if (*a, *n) == (address, size)
        ));
        assert!(matches!(
            commands.next(),
            Some(Command::SetDaqListMode {
                daq_list: 0,
                event: 0,
                prescaler: 1,
                ..
            })
        ));
        if started {
            assert!(matches!(
                commands.next(),
                Some(Command::StartStopDaqList {
                    daq_list: 0,
                    mode: 1
                })
            ));
        }
    }
    assert!(commands.next().is_none(), "不能重发或夹带其他设备命令");
}

// 连同空目录和文件内容一起比较，避免账本等长改写或快照增删漏检。
fn state_files(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut files = BTreeMap::new();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(dir).expect("状态目录") {
            let entry = entry.expect("目录条目");
            let path = entry.path();
            let kind = entry.file_type().expect("条目类型");
            let data = if kind.is_dir() {
                pending.push(path.clone());
                None
            } else {
                assert!(kind.is_file());
                Some(std::fs::read(&path).expect("读取状态文件"))
            };
            files.insert(path, data);
        }
    }
    files
}

struct Streams {
    dto: <OpenApeService as Adapter>::SubscribeVersionedStream,
    segmented: <OpenApeService as Telemetry>::StreamValuesStream,
    previous: Option<p::AdapterEvent>,
}

impl Streams {
    async fn subscribe(service: &OpenApeService, epoch: u64) -> Self {
        let dto = service
            .subscribe_versioned(Request::new(p::VersionedSubscribeRequest {
                versions: vec![1],
                capabilities: vec!["dto_stream".into()],
                source_id: "default".into(),
                expected_epoch: Some(epoch),
            }))
            .await
            .expect("按当前代次订阅")
            .into_inner();
        let mut request = Request::new(p::MixedRequest::default());
        request
            .metadata_mut()
            .insert("x-openape-segments", "1".parse().expect("元数据"));
        let segmented = service
            .stream_values(request)
            .await
            .expect("分段流")
            .into_inner();
        Self {
            dto,
            segmented,
            previous: None,
        }
    }

    async fn sample(
        &mut self,
        caps: &p::AdapterCapabilities,
        payload: &[u8],
        id: &str,
        boundary: bool,
    ) {
        let event = self.dto.next().await.expect("事件流").expect("版本化事件");
        assert_eq!(event.version, 1);
        assert_eq!(event.instance_id, caps.instance_id);
        assert_eq!(event.source_id, "default");
        assert_eq!(event.connection_epoch, caps.connection_epoch);
        assert_eq!(event.config_revision, u64::from(caps.config_revision));
        if let Some(previous) = &self.previous {
            assert_eq!(event.delivery_seq, previous.delivery_seq + 1);
            assert!(event.seq > previous.seq);
            assert!(event.timestamp_us >= previous.timestamp_us);
        } else {
            assert_eq!(event.delivery_seq, 1);
        }
        let Some(p::adapter_event::Payload::XcpDto(dto)) = &event.payload else {
            panic!("不应有缺口或其他载荷：{event:?}");
        };
        assert_eq!(dto.payload.as_slice(), payload);
        if boundary {
            let cut = self.segmented.next().await.expect("分段流").expect("断点");
            assert!(cut.frame.expect("断点帧").sample.is_none() && cut.values.is_empty());
        }
        let batch = self.segmented.next().await.expect("分段流").expect("采样");
        let Some(p::observation_sample::Sample::Daq(sample)) = batch.frame.expect("帧").sample
        else {
            panic!("未切换布局或已给出断点时不应再插入断点");
        };
        assert_eq!(sample.pid, dto.pid);
        assert_eq!(sample.payload.as_slice(), payload);
        assert_eq!(batch.values.len(), 1);
        assert_eq!(batch.values[0].id, id);
        println!("DAQ 流事件={event:?} 量={id} 布局边界={boundary}");
        self.previous = Some(event);
    }

    async fn closed(&mut self) {
        timeout(LIMIT, async {
            assert!(self.dto.next().await.is_none(), "停泵后版本化流应结束");
            assert!(self.segmented.next().await.is_none(), "停泵后分段流应结束");
        })
        .await
        .expect("旧订阅应在断开连接前结束");
    }
}

pub(super) async fn exercise(restore: bool) {
    let socket = UdpSocket::bind("127.0.0.1:0").await.expect("模拟端口");
    let addr = socket.local_addr().expect("地址");
    let scenario = SimScenario::new().with_fault(FaultPoint::times(
        CommandCode::SetDaqListMode,
        1,
        if restore { 1 } else { 2 },
        ScenarioFault::RejectUnlock(ErrorCode::AccessDenied),
    ));
    let ecu = SimEcu::new(SimEcuConfig::default_ids()).with_scenario(scenario);
    let trace = Trace::default();
    let (tick, ticks) = mpsc::channel(1);
    let task = tokio::spawn(serve(ecu, socket, Arc::clone(&trace), ticks));
    let dir = TestDir::create("control-reconfigure");
    let args = boot::Args::parse_from([
        "openaped",
        "--xcp-udp",
        &addr.to_string(),
        "--a2l",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/a2l/elf-export-golden.a2l"
        ),
        "--state-dir",
        dir.path().to_str().expect("目录"),
    ]);
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("连接模拟 ECU");
    let service = OpenApeService::new(Arc::clone(&state));
    trace.lock().expect("设备轨迹").clear();
    service
        .set_capture(capture(0, 1, &[FLAGS]))
        .await
        .expect("旧表");
    check_commands(&trace, &[(0x403c, 2, true)]);
    let caps = service
        .query_capabilities(empty())
        .await
        .expect("能力")
        .into_inner();
    assert_eq!(caps.active_source, "xcp-udp");
    assert!(caps.connection_epoch > 0 && !caps.instance_id.is_empty());
    let before = service
        .effective(empty())
        .await
        .expect("有效配置")
        .into_inner();
    assert_eq!(before.config_revision, u64::from(caps.config_revision));
    let files = state_files(dir.path());
    let old = {
        let link = state.link().await;
        let session = link.session().expect("会话").lock().await;
        session.active_lists().expect("活动列表").to_vec()
    };
    assert_eq!(old.len(), 1);
    assert_eq!(old[0].signals[0].address.get(), 0x403c);
    let mut streams = Streams::subscribe(&service, caps.connection_epoch).await;
    tick.send(1).await.expect("旧表出帧");
    timeout(LIMIT, streams.sample(&caps, &[1, 2], FLAGS, false))
        .await
        .expect("初始样本");

    let failure = service
        .set_capture(capture(0, 1, &[RPM]))
        .await
        .expect_err("目标模式应被拒绝");
    assert_eq!(failure.code(), Code::FailedPrecondition);
    println!("DAQ 重配失败={failure:?}");
    check_commands(&trace, &[(0x4040, 4, false), (0x403c, 2, restore)]);
    let report = service
        .get_session(empty())
        .await
        .expect("恢复状态")
        .into_inner();
    assert!(report.linked);
    assert_eq!(report.capturing, restore);
    println!(
        "DAQ 恢复后 linked={} capturing={}",
        report.linked, report.capturing
    );
    {
        let link = state.link().await;
        let session = link.session().expect("会话").lock().await;
        println!("DAQ 重配前={old:?} 失败后={:?}", session.active_lists());
        assert_eq!(session.active_lists(), restore.then_some(old.as_slice()));
        assert_eq!(session.active_daq().is_some(), restore);
    }
    assert_eq!(
        service
            .effective(empty())
            .await
            .expect("恢复后配置")
            .into_inner(),
        before
    );
    assert_eq!(
        state_files(dir.path()),
        files,
        "失败不得改变快照、账本或审计"
    );
    if restore {
        assert!(failure.message().contains("已恢复旧配置"));
        tick.send(7).await.expect("恢复后出帧");
        timeout(LIMIT, streams.sample(&caps, &[7, 2], FLAGS, false))
            .await
            .expect("原订阅继续使用旧表");
        service
            .set_capture(capture(0, 1, &[RPM]))
            .await
            .expect("重试");
        check_commands(&trace, &[(0x4040, 4, true)]);
        {
            let link = state.link().await;
            let session = link.session().expect("会话").lock().await;
            let lists = session.active_lists().expect("重试后活动列表");
            assert_eq!(lists.len(), 1);
            assert_eq!(lists[0].signals[0].address.get(), 0x4040);
        }
        for mark in [8, 9] {
            tick.send(mark).await.expect("新表出帧");
            timeout(
                LIMIT,
                streams.sample(&caps, &[mark, 4, 5, 6], RPM, mark == 8),
            )
            .await
            .expect("同一订阅仅在新表首帧前有一个断点");
        }
    } else {
        assert!(failure.message().contains("旧配置恢复失败"));
        assert!(failure.message().contains("采集已停止"));
        streams.closed().await;
        println!("DAQ 恢复失败，两条旧流在主动断开前均已结束");
    }
    assert_eq!(streams.dto.stale_events(), 0);
    assert_eq!(streams.dto.stale_upstream_skipped(), 0);
    let after = service
        .query_capabilities(empty())
        .await
        .expect("末态能力")
        .into_inner();
    assert_eq!(after.instance_id, caps.instance_id);
    assert_eq!(after.active_source, caps.active_source);
    assert_eq!(after.connection_epoch, caps.connection_epoch);
    assert_eq!(after.config_revision, caps.config_revision);
    assert_eq!(
        service
            .effective(empty())
            .await
            .expect("末态配置")
            .into_inner(),
        before
    );
    assert_eq!(state_files(dir.path()), files, "采集操作不得改动持久状态");
    check_commands(&trace, &[]);
    println!(
        "DAQ 有效摘要={} 版本={} 快照、账本和审计无差异",
        before.digest, before.config_revision
    );
    service.disconnect(empty()).await.expect("断开");
    drop(streams);
    drop(service);
    drop(state);
    drop(tick);
    timeout(LIMIT, task)
        .await
        .expect("从站结束")
        .expect("从站未异常退出");
    UdpSocket::bind(addr)
        .await
        .expect("模拟从站原地址可重新绑定");
    dir.cleanup().expect("清理状态");
}
