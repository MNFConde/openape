//! P2.02 / P6.02 生产计数专项：共享订阅、解码历史与标定读取的引用行为。
use super::*;
use openape_proto::{
    calibration_view_server::{CalibrationView, CalibrationViewServer},
    observation_sample::Sample,
    telemetry_server::{Telemetry, TelemetryServer},
    write_lease_server::{WriteLease, WriteLeaseServer},
};
use openape_workbench::Raw;
use std::sync::Mutex;
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::{Response, transport::Server};

const CAN_ID: &str = "can:00000100:EngineSpeed";
const FLAGS_ID: &str = "xcp:obs_flags";
const RPM_ID: &str = "xcp:obs_rpm";

#[derive(Default)]
struct TelemetryState {
    stream_calls: usize,
    active_streams: usize,
    requests: Vec<Vec<String>>,
    senders: Vec<mpsc::Sender<Result<p::TelemetryBatch, Status>>>,
    batches: usize,
}

#[derive(Clone, Default)]
struct MockTelemetry {
    state: Arc<Mutex<TelemetryState>>,
}

impl MockTelemetry {
    fn counts(&self) -> (usize, usize) {
        let state = self.state.lock().expect("模拟遥测状态锁");
        (state.stream_calls, state.active_streams)
    }

    fn stream_calls(&self) -> usize {
        self.counts().0
    }

    fn active_streams(&self) -> usize {
        self.counts().1
    }

    fn requests(&self) -> Vec<Vec<String>> {
        self.state.lock().expect("模拟遥测状态锁").requests.clone()
    }

    fn batches(&self) -> usize {
        self.state.lock().expect("模拟遥测状态锁").batches
    }

    async fn send(&self, batch: p::TelemetryBatch) {
        let sender = {
            let mut state = self.state.lock().expect("模拟遥测状态锁");
            let sender = state
                .senders
                .iter()
                .rev()
                .find(|sender| !sender.is_closed())
                .cloned()
                .expect("模拟遥测应已有活动流");
            state.batches += 1;
            sender
        };
        sender.send(Ok(batch)).await.expect("模拟遥测应能发送批次");
    }
}

#[tonic::async_trait]
impl Telemetry for MockTelemetry {
    type StreamValuesStream = ReceiverStream<Result<p::TelemetryBatch, Status>>;

    async fn stream_values(
        &self,
        request: Request<p::MixedRequest>,
    ) -> Result<Response<Self::StreamValuesStream>, Status> {
        let can_ids = request.into_inner().can_ids;
        let (tx, rx) = mpsc::channel(16);
        {
            let mut state = self.state.lock().expect("模拟遥测状态锁");
            state.stream_calls += 1;
            state.active_streams += 1;
            state.requests.push(can_ids);
            state.senders.push(tx.clone());
        }
        let state = Arc::clone(&self.state);
        tokio::spawn(async move {
            tx.closed().await;
            let mut state = state.lock().expect("模拟遥测状态锁");
            state.active_streams = state.active_streams.saturating_sub(1);
            state.senders.retain(|sender| !sender.is_closed());
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}

fn can_batch(id: &str, timestamp_us: u64, raw: i64, physical: f64) -> p::TelemetryBatch {
    p::TelemetryBatch {
        frame: Some(p::ObservationSample {
            sample: Some(Sample::Can(p::CanValue {
                id: id.to_owned(),
                timestamp_us,
                raw,
                physical,
            })),
        }),
        values: Vec::new(),
    }
}

fn daq_batch(timestamp_us: u64, values: &[(&str, f64, f64)]) -> p::TelemetryBatch {
    p::TelemetryBatch {
        frame: Some(p::ObservationSample {
            sample: Some(Sample::Daq(p::DaqSample {
                pid: 1,
                timestamp_us,
                payload: vec![0x34, 0x12],
            })),
        }),
        values: values
            .iter()
            .map(|(id, raw, physical)| p::DaqValue {
                id: (*id).to_owned(),
                raw: *raw,
                physical: *physical,
            })
            .collect(),
    }
}

async fn push_cycle(mock: &MockTelemetry, cycle: u64) {
    let timestamp_us = (cycle + 1) * 1_000;
    mock.send(can_batch(
        CAN_ID,
        timestamp_us,
        10_000 + i64::try_from(cycle).unwrap_or(i64::MAX),
        2_500.0 + cycle as f64,
    ))
    .await;
    mock.send(daq_batch(
        timestamp_us,
        &[
            (FLAGS_ID, 4_660.0 + cycle as f64, 4_660.0 + cycle as f64),
            (RPM_ID, 3_000.0 + cycle as f64, 3_000.0 + cycle as f64),
        ],
    ))
    .await;
}

async fn wait_telemetry_state(mock: &MockTelemetry, stream_calls: usize, active_streams: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if mock.counts() == (stream_calls, active_streams) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("模拟遥测流状态应在限时内达到预期");
}

async fn start_telemetry(mock: MockTelemetry) -> (u16, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定模拟遥测端口");
    let port = listener.local_addr().expect("读取模拟遥测端口").port();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(TelemetryServer::new(mock))
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await
            .expect("模拟遥测服务应正常结束");
    });
    (port, server)
}

async fn receive_cycle(
    events: &mut mpsc::Receiver<Event>,
    prefix: &str,
    workbenches: &mut [&mut Workbench],
) -> Vec<(String, Point)> {
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut values = Vec::new();
        loop {
            match events.recv().await {
                Some(Event::Value(id, point)) => {
                    let full = format!("{prefix}/{id}");
                    for workbench in workbenches.iter_mut() {
                        workbench.apply(Event::Value(full.clone(), point));
                    }
                    values.push((full, point));
                }
                Some(Event::DaqReceived) => {
                    for workbench in workbenches.iter_mut() {
                        workbench.apply(Event::DaqReceived);
                    }
                    break;
                }
                Some(Event::End) => panic!("共享订阅不应正常结束"),
                Some(Event::Failed(reason)) => panic!("共享订阅失败：{reason}"),
                None => panic!("共享订阅不应提前关闭"),
            }
        }
        values
    })
    .await
    .expect("限时内应收到 CAN+DAQ 周期")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_and_multi_page_can_daq_share_one_stream_and_decoded_history() {
    let mock = MockTelemetry::default();
    let (port, server) = start_telemetry(mock.clone()).await;
    let generation = Generation {
        instance: 1,
        epoch: 1,
        revision: 1,
    };
    let shared_key = DataKey {
        project: "counts".to_owned(),
        source: "mock-telemetry".to_owned(),
        channel: "A".to_owned(),
        kind: Kind::Can,
        object: CAN_ID.to_owned(),
    };
    let mut subscriptions: Registry<mpsc::Receiver<Event>> = Registry::default();
    let mut created = 0usize;
    for view in [1, 2, 3, 11, 12] {
        assert!(
            subscriptions.attach(shared_key.clone(), generation, view, || {
                created += 1;
                subscribe(port, vec![CAN_ID.to_owned()])
            })
        );
    }
    assert_eq!(created, 1, "三页两图只应登记一次生产订阅");
    wait_telemetry_state(&mock, 1, 1).await;
    assert_eq!(mock.stream_calls(), 1);
    assert_eq!(mock.requests(), vec![vec![CAN_ID.to_owned()]]);

    let ids = vec![
        format!("A/{CAN_ID}"),
        format!("A/{FLAGS_ID}"),
        format!("A/{RPM_ID}"),
    ];
    let mut single = Workbench::new(NonZeroUsize::new(64).expect("历史容量"));
    single
        .restore_pages(vec![("单页".to_owned(), ids.clone())], 0)
        .expect("单页引用");
    let mut many = Workbench::new(NonZeroUsize::new(64).expect("历史容量"));
    many.restore_pages_with_shared(
        vec![
            ("工况 1".to_owned(), ids.clone()),
            ("工况 2".to_owned(), ids.iter().rev().cloned().collect()),
            ("工况 3".to_owned(), ids.clone()),
        ],
        vec![
            vec![format!("A/{RPM_ID}"), format!("A/{FLAGS_ID}")],
            vec![format!("A/{CAN_ID}")],
            Vec::new(),
        ],
        0,
    )
    .expect("三页同名引用");

    for cycle in 0..3 {
        push_cycle(&mock, cycle).await;
        let values = {
            let events = subscriptions
                .receive(&shared_key, generation)
                .expect("共享订阅节点应在当前代次");
            receive_cycle(events, "A", &mut [&mut single, &mut many]).await
        };
        assert_eq!(values.len(), 3, "每周期应只解码一个 CAN 点和两个 DAQ 点");
        if cycle == 0 {
            let can = values.iter().find(|(id, _)| id == &ids[0]).expect("CAN 点");
            assert_eq!(can.1.raw, Raw::Can(10_000));
            let daq = values.iter().find(|(id, _)| id == &ids[1]).expect("DAQ 点");
            assert_eq!(daq.1.raw, Raw::Daq(4_660.0));
        }
    }
    assert_eq!(mock.stream_calls(), 1);
    assert_eq!(mock.active_streams(), 1);
    assert_eq!(single.counts(), (3, 0));
    assert_eq!(many.counts(), (3, 0), "多页不应重复计 DaqReceived");
    assert_eq!(single.table().row_count(), 3);
    assert_eq!(many.table().row_count(), 3);
    for id in &ids {
        let one = single.curve(id).expect("单页历史");
        let shared = many.curve(id).expect("多页历史");
        assert_eq!(one.len(), 3);
        assert_eq!(one, shared, "{id} 单页与多页历史应一致");
        assert_eq!(many.history(id), Some(one));
    }
    for page in 0..3 {
        assert!(many.show_page(page));
        for id in &ids {
            assert_eq!(
                many.curve(id).expect("切页共享历史"),
                single.curve(id).expect("单页历史")
            );
        }
    }
    assert!(many.show_page(0));

    many.set_preview_paused(true);
    push_cycle(&mock, 3).await;
    let values = {
        let events = subscriptions
            .receive(&shared_key, generation)
            .expect("共享订阅节点应在当前代次");
        receive_cycle(events, "A", &mut [&mut single, &mut many]).await
    };
    assert_eq!(values.len(), 3);
    assert_eq!(single.counts(), (4, 0));
    assert_eq!(many.counts(), (4, 0));
    for id in &ids {
        assert_eq!(many.curve(id).expect("暂停视图").len(), 3);
        assert_eq!(single.curve(id).expect("单页继续接收").len(), 4);
    }
    many.set_preview_paused(false);
    for id in &ids {
        assert_eq!(many.curve(id).expect("恢复后共享历史").len(), 4);
        assert_eq!(many.curve(id), single.curve(id));
    }

    assert!(subscriptions.detach(&shared_key, 1).is_none());
    assert!(subscriptions.detach(&shared_key, 11).is_none());
    assert!(subscriptions.get(&shared_key, 1).is_none());
    assert!(subscriptions.get(&shared_key, 2).is_some());
    assert!(subscriptions.get(&shared_key, 12).is_some());
    assert_eq!(mock.stream_calls(), 1);
    assert_eq!(mock.active_streams(), 1);
    push_cycle(&mock, 4).await;
    let values = {
        let events = subscriptions
            .receive(&shared_key, generation)
            .expect("剩余引用共享节点");
        receive_cycle(events, "A", &mut [&mut single, &mut many]).await
    };
    assert_eq!(values.len(), 3);
    assert_eq!(single.counts(), (5, 0));
    assert_eq!(many.counts(), (5, 0));
    for id in &ids {
        assert_eq!(single.curve(id).expect("关闭部分引用后单页继续").len(), 5);
        assert_eq!(many.curve(id).expect("关闭部分引用后多页继续").len(), 5);
        assert_eq!(many.curve(id), single.curve(id));
    }
    assert_eq!(mock.batches(), 10);
    drop(subscriptions);
    wait_telemetry_state(&mock, 1, 0).await;
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn last_reference_release_closes_shared_stream_and_reattach_reopens() {
    let mock = MockTelemetry::default();
    let (port, server) = start_telemetry(mock.clone()).await;
    let generation = Generation {
        instance: 1,
        epoch: 1,
        revision: 1,
    };
    let key = DataKey {
        project: "release".to_owned(),
        source: "mock-telemetry".to_owned(),
        channel: "A".to_owned(),
        kind: Kind::Can,
        object: CAN_ID.to_owned(),
    };
    let mut subscriptions: Registry<mpsc::Receiver<Event>> = Registry::default();
    let mut created = 0usize;
    for view in [1, 2, 3, 11, 12] {
        assert!(subscriptions.attach(key.clone(), generation, view, || {
            created += 1;
            subscribe(port, vec![CAN_ID.to_owned()])
        }));
    }
    assert_eq!(created, 1);
    wait_telemetry_state(&mock, 1, 1).await;
    assert_eq!(mock.requests(), vec![vec![CAN_ID.to_owned()]]);

    for view in [1, 2, 3, 11] {
        assert!(subscriptions.detach(&key, view).is_none());
        assert!(subscriptions.get(&key, view).is_none());
        assert!(subscriptions.get(&key, 12).is_some());
        assert_eq!(mock.counts(), (1, 1), "非最后引用离开不应释放共享流");
    }
    let last = subscriptions
        .detach(&key, 12)
        .expect("最后一份引用离开才返回共享句柄");
    assert!(subscriptions.get(&key, 12).is_none());
    wait_telemetry_state(&mock, 1, 1).await;
    drop(last);
    wait_telemetry_state(&mock, 1, 0).await;

    assert!(subscriptions.attach(key.clone(), generation, 1, || {
        created += 1;
        subscribe(port, vec![CAN_ID.to_owned()])
    }));
    assert_eq!(created, 2, "释放后重新登记应建立新订阅");
    wait_telemetry_state(&mock, 2, 1).await;
    push_cycle(&mock, 0).await;
    let mut fresh = Workbench::new(NonZeroUsize::new(64).expect("历史容量"));
    let values = {
        let events = subscriptions
            .receive(&key, generation)
            .expect("新建共享节点应在当前代次");
        receive_cycle(events, "A", &mut [&mut fresh]).await
    };
    assert_eq!(values.len(), 3);
    assert_eq!(fresh.counts(), (1, 0));
    for id in [
        format!("A/{CAN_ID}"),
        format!("A/{FLAGS_ID}"),
        format!("A/{RPM_ID}"),
    ] {
        assert_eq!(fresh.curve(&id).expect("新订阅历史").len(), 1);
    }
    let last = subscriptions.detach(&key, 1).expect("新订阅最后引用");
    drop(last);
    wait_telemetry_state(&mock, 2, 0).await;
    server.abort();
}

#[derive(Default)]
struct CalibrationState {
    acquired: Vec<p::ActorRequest>,
    active_token: Option<String>,
    reads: Vec<(String, Option<String>)>,
}

#[derive(Clone, Default)]
struct MockCalibration {
    state: Arc<Mutex<CalibrationState>>,
}

impl MockCalibration {
    fn acquired(&self) -> Vec<p::ActorRequest> {
        self.state.lock().expect("模拟标定状态锁").acquired.clone()
    }

    fn reads(&self) -> Vec<(String, Option<String>)> {
        self.state.lock().expect("模拟标定状态锁").reads.clone()
    }
}

#[tonic::async_trait]
impl WriteLease for MockCalibration {
    async fn acquire(
        &self,
        request: Request<p::ActorRequest>,
    ) -> Result<Response<p::LeaseGrant>, Status> {
        let actor = request.into_inner();
        if actor.kind.trim().is_empty() || actor.name.trim().is_empty() {
            return Err(Status::invalid_argument("actor invalid"));
        }
        let mut state = self.state.lock().expect("模拟标定状态锁");
        state.acquired.push(actor.clone());
        let token = format!("mock-lease-{}", state.acquired.len());
        state.active_token = Some(token.clone());
        Ok(Response::new(p::LeaseGrant {
            token,
            holder: Some(p::LeaseHolder {
                actor: format!("{}:{}@mock", actor.kind, actor.name),
                remaining_ms: 60_000,
            }),
        }))
    }

    async fn take_over(
        &self,
        _request: Request<p::ActorRequest>,
    ) -> Result<Response<p::LeaseGrant>, Status> {
        Err(Status::permission_denied("takeover disabled"))
    }

    async fn release(&self, _request: Request<p::Empty>) -> Result<Response<p::Empty>, Status> {
        self.state.lock().expect("模拟标定状态锁").active_token = None;
        Ok(Response::new(p::Empty {}))
    }

    async fn get_holder(
        &self,
        _request: Request<p::Empty>,
    ) -> Result<Response<p::LeaseHolder>, Status> {
        Ok(Response::new(p::LeaseHolder::default()))
    }
}

#[tonic::async_trait]
impl CalibrationView for MockCalibration {
    async fn read_values(
        &self,
        request: Request<p::CalibrationSymbol>,
    ) -> Result<Response<p::CalibrationValues>, Status> {
        let token = request
            .metadata()
            .get("x-openape-lease")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let symbol = request.into_inner().symbol;
        {
            let mut state = self.state.lock().expect("模拟标定状态锁");
            state.reads.push((symbol.clone(), token.clone()));
            if token.is_none() || token != state.active_token {
                return Err(Status::permission_denied("missing or stale lease"));
            }
        }
        let values = match symbol.as_str() {
            "cal_kp" => vec![1.5],
            "cal_axis_x" => vec![1.0, 2.0, 3.0],
            _ => return Err(Status::invalid_argument("unknown symbol")),
        };
        Ok(Response::new(p::CalibrationValues {
            symbol,
            shape: vec![u32::try_from(values.len()).unwrap_or(u32::MAX)],
            values,
        }))
    }

    async fn prepare(
        &self,
        _request: Request<p::CalibrationValues>,
    ) -> Result<Response<p::WriteRequest>, Status> {
        Err(Status::unimplemented(
            "prepare not needed for read counting",
        ))
    }
}

async fn start_calibration(mock: MockCalibration) -> (u16, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定模拟标定端口");
    let port = listener.local_addr().expect("读取模拟标定端口").port();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(CalibrationViewServer::new(mock.clone()))
            .add_service(WriteLeaseServer::new(mock))
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await
            .expect("模拟标定服务应正常结束");
    });
    (port, server)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_calibration_references_do_not_multiply_read_values_rpcs() {
    let mock = MockCalibration::default();
    let (port, server) = start_calibration(mock.clone()).await;
    let cal_a = vec!["cal_kp".to_owned(), "cal_axis_x".to_owned()];
    let cal_b = vec!["cal_axis_x".to_owned()];
    let mut single = Workbench::new(NonZeroUsize::new(64).expect("历史容量"));
    single
        .restore_pages_with_shared_and_calibrations(
            vec![("单页".to_owned(), Vec::new())],
            Vec::new(),
            vec![cal_a.clone()],
            vec![cal_b.clone()],
            0,
        )
        .expect("单页标定引用");
    let mut many = Workbench::new(NonZeroUsize::new(64).expect("历史容量"));
    many.restore_pages_with_shared_and_calibrations(
        vec![
            ("工况 1".to_owned(), Vec::new()),
            ("工况 2".to_owned(), Vec::new()),
            ("工况 3".to_owned(), Vec::new()),
        ],
        Vec::new(),
        vec![cal_a.clone(), cal_a.clone(), cal_a.clone()],
        vec![cal_b.clone(), Vec::new(), cal_b.clone()],
        0,
    )
    .expect("三页同名标定引用");
    assert_eq!(single.page_calibrations("A"), cal_a.as_slice());
    assert_eq!(single.page_calibrations("B"), cal_b.as_slice());
    assert_eq!(
        single.all_page_calibrations("A").expect("单页 A 通道引用"),
        cal_a
    );
    assert_eq!(
        single.all_page_calibrations("B").expect("单页 B 通道引用"),
        cal_b
    );
    for page in 0..3 {
        assert!(many.show_page(page));
        assert_eq!(many.page_calibrations("A"), cal_a.as_slice());
        if page == 1 {
            assert!(many.page_calibrations("B").is_empty());
        } else {
            assert_eq!(many.page_calibrations("B"), cal_b.as_slice());
        }
    }
    assert!(many.show_page(0));
    assert_eq!(
        many.all_page_calibrations("A").expect("跨页 A 通道去重"),
        cal_a
    );
    assert_eq!(
        many.all_page_calibrations("B")
            .expect("跨页 B 通道同名独立"),
        cal_b
    );
    assert!(many.all_page_calibrations("C").is_err());
    assert!(mock.reads().is_empty(), "页面标定引用本身不应发起读取");

    let mut editor = Editor::new(port);
    call(&mut editor, Action::Acquire)
        .await
        .expect("申请写权应成功");
    assert_eq!(
        mock.acquired(),
        vec![p::ActorRequest {
            kind: "human".to_owned(),
            name: "desktop".to_owned(),
        }]
    );
    let symbols_a = many.all_page_calibrations("A").expect("读取 A 通道引用");
    assert_eq!(symbols_a, cal_a);
    let output = call(&mut editor, Action::Read(symbols_a.join(" ")))
        .await
        .expect("读取 A 通道应成功");
    assert_eq!(output, "cal_kp = 1.5\ncal_axis_x = 1 2 3");
    let reads = mock.reads();
    assert_eq!(reads.len(), 2, "三页 A 通道六处引用应只读取两个唯一符号");
    assert_eq!(reads[0].0, "cal_kp");
    assert_eq!(reads[1].0, "cal_axis_x");
    assert!(
        reads
            .iter()
            .all(|(_, token)| token.as_deref() == Some("mock-lease-1"))
    );

    let symbols_b = many.all_page_calibrations("B").expect("读取 B 通道引用");
    assert_eq!(symbols_b, cal_b);
    let output = call(&mut editor, Action::Read(symbols_b.join(" ")))
        .await
        .expect("读取 B 通道应成功");
    assert_eq!(output, "cal_axis_x = 1 2 3");
    let reads = mock.reads();
    assert_eq!(
        reads.len(),
        3,
        "B 通道同名标量应独立读取，不得与 A 通道去重合并"
    );
    assert_eq!(
        reads
            .iter()
            .filter(|(symbol, _)| symbol.as_str() == "cal_kp")
            .count(),
        1
    );
    assert_eq!(
        reads
            .iter()
            .filter(|(symbol, _)| symbol.as_str() == "cal_axis_x")
            .count(),
        2
    );
    assert_eq!(reads[2].0, "cal_axis_x");
    assert!(
        reads
            .iter()
            .all(|(_, token)| token.as_deref() == Some("mock-lease-1"))
    );

    let (shape, values) = editor.draft("cal_kp").expect("标量草稿");
    assert_eq!(shape, &[1_u32][..]);
    assert_eq!(values, &[1.5][..]);
    let (shape, values) = editor.draft("cal_axis_x").expect("轴向草稿");
    assert_eq!(shape, &[3_u32][..]);
    assert_eq!(values, &[1.0, 2.0, 3.0][..]);
    assert_eq!(editor.stage("cal_kp = 2.5").expect("暂存"), 1);
    assert!(
        editor
            .preview("cal_kp = 2.5")
            .expect("预览")
            .contains("cal_kp")
    );
    for page in 0..3 {
        assert!(many.show_page(page));
        assert_eq!(many.page_calibrations("A"), cal_a.as_slice());
    }
    assert_eq!(mock.reads().len(), 3, "切页、暂存和预览不得重发读取 RPC");

    assert!(many.show_page(0));
    many.set_page_calibrations("A", vec!["cal_axis_x".into()])
        .expect("移除第一页 cal_kp 引用");
    let partial = many
        .all_page_calibrations("A")
        .expect("部分移除后的 A 通道引用");
    assert_eq!(partial.len(), 2, "其他页仍引用 cal_kp 时不得从汇总消失");
    assert!(partial.iter().any(|symbol| symbol.as_str() == "cal_kp"));
    assert!(partial.iter().any(|symbol| symbol.as_str() == "cal_axis_x"));
    for page in 1..3 {
        assert!(many.show_page(page));
        many.set_page_calibrations("A", vec!["cal_axis_x".into()])
            .expect("移除其余页 cal_kp 引用");
    }
    let remaining_a = many.all_page_calibrations("A").expect("移除后 A 通道引用");
    assert_eq!(remaining_a, vec!["cal_axis_x".to_owned()]);
    assert_eq!(
        many.all_page_calibrations("B")
            .expect("移除 A 引用不影响 B 通道"),
        cal_b
    );
    let output = call(&mut editor, Action::Read(remaining_a.join(" ")))
        .await
        .expect("引用移除后读取应成功");
    assert_eq!(output, "cal_axis_x = 1 2 3");
    let reads = mock.reads();
    assert_eq!(reads.len(), 4, "移除引用后不得再为 cal_kp 发起读取");
    assert_eq!(
        reads
            .iter()
            .filter(|(symbol, _)| symbol.as_str() == "cal_kp")
            .count(),
        1
    );
    assert_eq!(
        reads
            .iter()
            .filter(|(symbol, _)| symbol.as_str() == "cal_axis_x")
            .count(),
        3
    );
    assert_eq!(reads[3].0, "cal_axis_x");

    for page in 0..3 {
        assert!(many.show_page(page));
        many.set_page_calibrations("B", Vec::new())
            .expect("移除 B 通道引用");
    }
    assert!(
        many.all_page_calibrations("B")
            .expect("移除后 B 通道引用")
            .is_empty()
    );
    assert_eq!(
        many.all_page_calibrations("A")
            .expect("移除 B 引用不影响 A"),
        remaining_a
    );
    assert_eq!(mock.reads().len(), 4, "引用移除本身不得发起读取 RPC");
    call(&mut editor, Action::Release)
        .await
        .expect("释放写权应成功");
    assert_eq!(mock.reads().len(), 4);
    server.abort();
}

const DBC_FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/dbc/typical.dbc"
);

struct ReplayHarness {
    port: u16,
    dir: Option<PathBuf>,
    server: JoinHandle<()>,
}

impl ReplayHarness {
    async fn start(name: &str, frames: &[(u64, u16)]) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "openape-desktop-source-can-replay-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("创建 CAN 回放状态目录");
        let log = dir.join("can.asc");
        std::fs::write(&log, asc_log(frames)).expect("写入 CAN 回放日志");
        let args = replay_args(&dir, &log);
        let prepared = boot::prepare(&args, Arc::new(Metrics::new()))
            .await
            .expect("启动真实 CAN 回放 daemon");
        let port = prepared.address.port();
        let server = tokio::spawn(async move {
            axum::serve(prepared.listener, prepared.app)
                .await
                .expect("CAN 回放 daemon 应正常服务");
        });
        Self {
            port,
            dir: Some(dir),
            server,
        }
    }

    async fn stop(mut self) {
        self.server.abort();
        let _ = (&mut self.server).await;
        if let Some(dir) = self.dir.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

impl Drop for ReplayHarness {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn replay_args(dir: &Path, log: &Path) -> Args {
    let mut args = demo_args(dir);
    args.demo = false;
    args.dbc = Some(PathBuf::from(DBC_FIXTURE));
    args.replay = Some(log.to_owned());
    args
}

fn asc_log(frames: &[(u64, u16)]) -> String {
    let mut text = String::from("Begin Triggerblock\n0.000000 1 Tx 111 1 00\n");
    for &(offset_ms, raw) in frames {
        let [low, high] = raw.to_le_bytes();
        let seconds = offset_ms / 1_000;
        let micros = (offset_ms % 1_000) * 1_000;
        text.push_str(&format!(
            "{seconds}.{micros:06} 1 Rx 100 8 {low:02X} {high:02X} 00 00 00 00 00 00\n"
        ));
    }
    text.push_str("End TriggerBlock\n");
    text
}

async fn next_replay_can(events: &mut mpsc::Receiver<Event>, id: &str) -> Point {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await {
                Some(Event::Value(actual, point)) => {
                    assert_eq!(actual, id, "回放 CAN 订阅应只返回请求的信号");
                    assert!(point.value.is_finite());
                    return point;
                }
                Some(Event::DaqReceived) => {}
                Some(Event::End) => panic!("CAN 回放订阅不应提前结束"),
                Some(Event::Failed(reason)) => panic!("CAN 回放订阅失败：{reason}"),
                None => panic!("CAN 回放订阅不应提前关闭"),
            }
        }
    })
    .await
    .expect("限时内应收到回放 CAN 样本")
}

async fn record_replay_can(
    events: &mut mpsc::Receiver<Event>,
    recorder: &mut Recorder,
    data: &mut Workbench,
    prefix: &str,
) -> (String, Point) {
    let point = next_replay_can(events, CAN_ID).await;
    let id = format!("{prefix}/{CAN_ID}");
    data.apply(Event::Value(id.clone(), point));
    recorder.observe(&Event::Value(id.clone(), point));
    (id, point)
}

fn assert_can_point(point: Point, time_us: u64, raw: i64, physical: f64) {
    assert_eq!(point.time_us, time_us);
    assert_eq!(point.raw, Raw::Can(raw));
    assert_eq!(point.value, physical);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replay_can_dual_channels_keep_same_named_values_and_recording_isolated() {
    let frames_a = [
        (1_500, 10_000_u16),
        (1_700, 12_000),
        (1_900, 14_000),
        (2_100, 16_000),
    ];
    let frames_b = [
        (1_500, 20_000_u16),
        (1_700, 22_000),
        (1_900, 24_000),
        (2_100, 26_000),
    ];
    let a = ReplayHarness::start("dual-can-a", &frames_a).await;
    let b = ReplayHarness::start("dual-can-b", &frames_b).await;
    let record_root = std::env::temp_dir().join(format!(
        "openape-desktop-source-can-record-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&record_root);
    std::fs::create_dir_all(&record_root).expect("创建 CAN 录制根目录");
    let ids = [format!("A/{CAN_ID}"), format!("B/{CAN_ID}")];
    let mut left = subscribe(a.port, vec![CAN_ID.to_owned()]);
    let mut right = subscribe(b.port, vec![CAN_ID.to_owned()]);
    let mut recorder = Recorder::start(record_root.clone(), &ids).expect("开始双路 CAN 录制");
    let mut data = Workbench::new(NonZeroUsize::new(64).expect("历史容量"));

    let (id_a1, a1) = record_replay_can(&mut left, &mut recorder, &mut data, "A").await;
    let (id_b1, b1) = record_replay_can(&mut right, &mut recorder, &mut data, "B").await;
    assert_eq!(id_a1, ids[0]);
    assert_eq!(id_b1, ids[1]);
    assert_can_point(a1, 1_500_000, 10_000, 2_500.0);
    assert_can_point(b1, 1_500_000, 20_000, 5_000.0);

    let (id_a2, a2) = record_replay_can(&mut left, &mut recorder, &mut data, "A").await;
    let (id_b2, b2) = record_replay_can(&mut right, &mut recorder, &mut data, "B").await;
    assert_eq!(id_a2, ids[0]);
    assert_eq!(id_b2, ids[1]);
    assert_can_point(a2, 1_700_000, 12_000, 3_000.0);
    assert_can_point(b2, 1_700_000, 22_000, 5_500.0);
    assert_eq!(data.curve(&ids[0]).expect("A 同名 CAN 历史").len(), 2);
    assert_eq!(data.curve(&ids[1]).expect("B 同名 CAN 历史").len(), 2);
    assert!(
        data.curve(CAN_ID).is_none(),
        "未加通道前缀的同名 CAN 不应混入"
    );

    drop(left);
    a.stop().await;

    let (_, b3) = record_replay_can(&mut right, &mut recorder, &mut data, "B").await;
    let (_, b4) = record_replay_can(&mut right, &mut recorder, &mut data, "B").await;
    assert_can_point(b3, 1_900_000, 24_000, 6_000.0);
    assert_can_point(b4, 2_100_000, 26_000, 6_500.0);
    assert_eq!(data.curve(&ids[0]).expect("A 断开后历史保留").len(), 2);
    let b_curve: Vec<Point> = data
        .curve(&ids[1])
        .expect("A 断开后 B 继续出值")
        .iter()
        .copied()
        .collect();
    assert_eq!(b_curve.len(), 4);
    assert_eq!(
        b_curve.iter().map(|point| point.value).collect::<Vec<_>>(),
        vec![5_000.0, 5_500.0, 6_000.0, 6_500.0]
    );
    let a_curve: Vec<Point> = data
        .curve(&ids[0])
        .expect("A 断开后历史保留")
        .iter()
        .copied()
        .collect();
    assert_eq!(
        a_curve.iter().map(|point| point.raw).collect::<Vec<_>>(),
        vec![Raw::Can(10_000), Raw::Can(12_000)],
        "A 路历史不应混入 B 路原始值"
    );
    assert_eq!(
        a_curve.iter().map(|point| point.value).collect::<Vec<_>>(),
        vec![2_500.0, 3_000.0],
        "A 路历史不应混入 B 路物理值"
    );
    assert_eq!(data.counts(), (0, 0));

    drop(right);
    b.stop().await;
    let done = recorder.finish().expect("CAN 双路录制正常收尾");
    assert_eq!(done.counts.received, 6);
    assert_eq!(done.counts.written, 6);
    assert_eq!(done.counts.dropped, 0);
    let tracks = open_playback(&done.dir).expect("重开双路 CAN 录制");
    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[0].id, ids[0]);
    assert_eq!(tracks[1].id, ids[1]);
    assert_eq!(
        tracks[0].points,
        vec![(1_500_000, 2_500.0), (1_700_000, 3_000.0)]
    );
    assert_eq!(
        tracks[1].points,
        vec![
            (1_500_000, 5_000.0),
            (1_700_000, 5_500.0),
            (1_900_000, 6_000.0),
            (2_100_000, 6_500.0),
        ]
    );
    let _ = std::fs::remove_dir_all(&record_root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_pump_keeps_one_history_until_the_last_page_drops_its_reference() {
    let mock = MockTelemetry::default();
    let (port, server) = start_telemetry(mock.clone()).await;
    let mut events = subscribe(port, Vec::new());
    wait_telemetry_state(&mock, 1, 1).await;
    let ids = [CAN_ID, FLAGS_ID, RPM_ID].map(|id| format!("A/{id}"));
    let mut work = Workbench::new(NonZeroUsize::new(64).expect("容量"));
    work.restore_pages(
        (0..16)
            .map(|i| (format!("工况{i}"), ids.to_vec()))
            .collect(),
        0,
    )
    .expect("多页");
    for cycle in 0..18 {
        if (1..16).contains(&cycle) {
            assert!(work.close_page());
        } else if cycle == 16 {
            work.clear();
        } else if cycle == 17 {
            for id in &ids {
                assert!(work.toggle(id));
            }
        }
        push_cycle(&mock, cycle).await;
        let values = receive_cycle(&mut events, "A", &mut [&mut work]).await;
        assert_eq!(values.len(), ids.len());
        for id in &ids {
            let history = work.history(id).expect("共享历史");
            assert_eq!(
                history.len() as u64,
                if cycle < 16 { cycle + 1 } else { cycle - 15 }
            );
            assert_eq!(
                history.back().expect("表格实时值").time_us,
                (cycle + 1) * 1000
            );
        }
    }
    assert_eq!(mock.counts(), (1, 1));
    assert_eq!(mock.batches(), 36);
    assert_eq!(work.counts(), (18, 0));
    drop(events);
    wait_telemetry_state(&mock, 1, 0).await;
    server.abort();
}
