//! 桌面标定编辑动作的真实回环契约。
#![allow(clippy::expect_used)]

use openape_desktop_source::editor::{Action, Editor};
use openape_proto::{
    self as p,
    calibration_server::{Calibration, CalibrationServer},
    calibration_view_server::{CalibrationView, CalibrationViewServer},
    catalog_server::{Catalog, CatalogServer},
    write_lease_server::{WriteLease, WriteLeaseServer},
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status, transport::Server};

const LEASE_HEADER: &str = "x-openape-lease";
const SMALL_TOKEN: &str = "lease-token";
const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    GetHolder,
    ListCharacteristics,
    Acquire,
    Read,
    Prepare,
    WrongLength,
    MissingAddress,
    Batch,
    BatchRejected,
    Release,
}

#[derive(Clone, Default)]
struct MockState {
    token: String,
    holder: p::LeaseHolder,
    characteristics: p::ProjectItems,
    responses: HashMap<String, p::CalibrationValues>,
    result: p::BatchWriteResult,
    batch_diagnostic: Option<openape_diag::Diagnostic>,
    fault: Option<Fault>,
    calls: Vec<String>,
    actors: Vec<p::ActorRequest>,
    reads_seen: Vec<(String, Option<String>)>,
    read_leases: Vec<Option<String>>,
    prepares: Vec<(p::CalibrationValues, Option<String>)>,
    prepared: Vec<p::WriteRequest>,
    batches: Vec<(p::BatchWriteRequest, Option<String>)>,
    release_leases: Vec<Option<String>>,
}

#[derive(Clone)]
struct Mock {
    state: Arc<Mutex<MockState>>,
}

impl Mock {
    fn new(state: MockState) -> Self {
        Self {
            state: Arc::new(Mutex::new(state)),
        }
    }

    fn snapshot(&self) -> MockState {
        self.state.lock().expect("模拟服务状态锁").clone()
    }

    fn clear(&self) {
        let mut state = self.state.lock().expect("模拟服务状态锁");
        state.calls.clear();
        state.actors.clear();
        state.reads_seen.clear();
        state.read_leases.clear();
        state.prepares.clear();
        state.prepared.clear();
        state.batches.clear();
        state.release_leases.clear();
    }
}

fn failed(state: &MockState, fault: Fault) -> Result<(), Status> {
    if state.fault == Some(fault) {
        Err(Status::unavailable("injected"))
    } else {
        Ok(())
    }
}

fn lease_header<T>(request: &Request<T>) -> Option<String> {
    request
        .metadata()
        .get(LEASE_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

#[tonic::async_trait]
impl WriteLease for Mock {
    async fn acquire(
        &self,
        request: Request<p::ActorRequest>,
    ) -> Result<Response<p::LeaseGrant>, Status> {
        let actor = request.into_inner();
        let mut state = self.state.lock().expect("模拟服务状态锁");
        state.calls.push("acquire".to_owned());
        state.actors.push(actor);
        failed(&state, Fault::Acquire)?;
        let grant = p::LeaseGrant {
            token: state.token.clone(),
            holder: Some(state.holder.clone()),
        };
        Ok(Response::new(grant))
    }

    async fn take_over(
        &self,
        request: Request<p::ActorRequest>,
    ) -> Result<Response<p::LeaseGrant>, Status> {
        let mut state = self.state.lock().expect("模拟服务状态锁");
        state.calls.push("take_over".to_owned());
        state.actors.push(request.into_inner());
        Err(Status::permission_denied("takeover disabled"))
    }

    async fn release(&self, request: Request<p::Empty>) -> Result<Response<p::Empty>, Status> {
        let lease = lease_header(&request);
        let mut state = self.state.lock().expect("模拟服务状态锁");
        state.calls.push("release".to_owned());
        state.release_leases.push(lease);
        failed(&state, Fault::Release)?;
        Ok(Response::new(p::Empty {}))
    }

    async fn get_holder(&self, _: Request<p::Empty>) -> Result<Response<p::LeaseHolder>, Status> {
        let mut state = self.state.lock().expect("模拟服务状态锁");
        state.calls.push("get_holder".to_owned());
        failed(&state, Fault::GetHolder)?;
        Ok(Response::new(state.holder.clone()))
    }
}

#[tonic::async_trait]
impl Catalog for Mock {
    async fn list_measurements(
        &self,
        _: Request<p::Empty>,
    ) -> Result<Response<p::ProjectItems>, Status> {
        self.state
            .lock()
            .expect("模拟服务状态锁")
            .calls
            .push("list_measurements".to_owned());
        Ok(Response::new(p::ProjectItems::default()))
    }

    async fn list_characteristics(
        &self,
        _: Request<p::Empty>,
    ) -> Result<Response<p::ProjectItems>, Status> {
        let mut state = self.state.lock().expect("模拟服务状态锁");
        state.calls.push("list_characteristics".to_owned());
        failed(&state, Fault::ListCharacteristics)?;
        Ok(Response::new(state.characteristics.clone()))
    }
}

#[tonic::async_trait]
impl CalibrationView for Mock {
    async fn read_values(
        &self,
        request: Request<p::CalibrationSymbol>,
    ) -> Result<Response<p::CalibrationValues>, Status> {
        let lease = lease_header(&request);
        let symbol = request.into_inner().symbol;
        let mut state = self.state.lock().expect("模拟服务状态锁");
        state.calls.push(format!("read_values:{symbol}"));
        state.reads_seen.push((symbol.clone(), lease.clone()));
        state.read_leases.push(lease);
        failed(&state, Fault::Read)?;
        let values = state
            .responses
            .get(&symbol)
            .cloned()
            .ok_or_else(|| Status::invalid_argument("unknown symbol"))?;
        Ok(Response::new(values))
    }

    async fn prepare(
        &self,
        request: Request<p::CalibrationValues>,
    ) -> Result<Response<p::WriteRequest>, Status> {
        let lease = lease_header(&request);
        let input = request.into_inner();
        let mut state = self.state.lock().expect("模拟服务状态锁");
        state.calls.push(format!("prepare:{}", input.symbol));
        state.prepares.push((input.clone(), lease));
        failed(&state, Fault::Prepare)?;

        let mut write = p::WriteRequest {
            symbol: input.symbol,
            address: format!("0x{:08x}", 0x1000 + input.values.len()),
            len: u32::try_from(input.values.len()).unwrap_or(u32::MAX),
            data_hex: "00"
                .repeat(input.values.len() + usize::from(state.fault == Some(Fault::WrongLength))),
            value: input.values.first().copied(),
            ..Default::default()
        };
        if state.fault == Some(Fault::MissingAddress) {
            write.address.clear();
        }
        state.prepared.push(write.clone());
        Ok(Response::new(write))
    }
}

#[tonic::async_trait]
impl Calibration for Mock {
    async fn write_batch(
        &self,
        request: Request<p::BatchWriteRequest>,
    ) -> Result<Response<p::BatchWriteResult>, Status> {
        let lease = lease_header(&request);
        let batch = request.into_inner();
        let mut state = self.state.lock().expect("模拟服务状态锁");
        state.calls.push("write_batch".to_owned());
        state.batches.push((batch, lease));
        failed(&state, Fault::Batch)?;

        let mut result = state.result.clone();
        if state.fault == Some(Fault::BatchRejected) {
            result.committed = false;
            result.failure = "rejected".to_owned();
        }
        let mut response = Response::new(result);
        if let Some(diagnostic) = &state.batch_diagnostic {
            let encoded = openape_diag::encode_diagnostic(diagnostic);
            let metadata = response.metadata_mut();
            for (key, value) in encoded.headers() {
                metadata.insert(
                    key,
                    tonic::metadata::MetadataValue::try_from(value).expect("摘要头"),
                );
            }
            metadata.insert_bin(
                openape_diag::DIAGNOSTIC_PAYLOAD_HEADER,
                tonic::metadata::MetadataValue::from_bytes(encoded.payload().expect("诊断载荷")),
            );
            if diagnostic.execution() == openape_diag::ExecutionState::Rejected {
                return Err(Status::with_metadata(
                    tonic::Code::FailedPrecondition,
                    diagnostic.message(),
                    metadata.clone(),
                ));
            }
        }
        if !response.get_ref().unrestored.is_empty() {
            response.metadata_mut().insert(
                p::TRANSACTION_HEADER,
                "batch-recovery".parse().expect("有效的批次元数据"),
            );
            response.metadata_mut().insert_bin(
                p::RECOVERY_HEADER,
                tonic::metadata::MetadataValue::from_bytes(&[0, 1]),
            );
        }
        Ok(response)
    }
}

struct Harness {
    port: u16,
    mock: Mock,
    server: JoinHandle<()>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn start(state: MockState) -> Harness {
    let mock = Mock::new(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定回环端口");
    let port = listener.local_addr().expect("读取回环端口").port();
    let service = mock.clone();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(WriteLeaseServer::new(service.clone()))
            .add_service(CatalogServer::new(service.clone()))
            .add_service(CalibrationViewServer::new(service.clone()))
            .add_service(CalibrationServer::new(service))
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await
            .expect("模拟 daemon 应正常结束");
    });
    Harness { port, mock, server }
}

async fn call(editor: &mut Editor, action: Action) -> Result<String, String> {
    tokio::time::timeout(Duration::from_secs(5), editor.run(action))
        .await
        .expect("桌面编辑动作应在限时内返回")
}

async fn acquired(harness: &Harness) -> Editor {
    let mut editor = Editor::new(harness.port);
    call(&mut editor, Action::Acquire)
        .await
        .expect("申请写权应成功");
    harness.mock.clear();
    editor
}

async fn seeded(harness: &Harness) -> Editor {
    let mut editor = acquired(harness).await;
    call(&mut editor, Action::Read("cal_kp".to_owned()))
        .await
        .expect("提交前读取应成功");
    harness.mock.clear();
    editor
}

fn source_state() -> MockState {
    MockState {
        token: SMALL_TOKEN.to_owned(),
        holder: p::LeaseHolder {
            actor: "human:alice@session".to_owned(),
            remaining_ms: 12_345,
        },
        characteristics: p::ProjectItems {
            items: vec![p::ProjectItem {
                id: "cal_kp".to_owned(),
                name: "cal_kp".to_owned(),
                alias: "比例增益".to_owned(),
                unit: "1".to_owned(),
                shape: vec![2],
                ..Default::default()
            }],
            ..Default::default()
        },
        responses: HashMap::from([
            (
                "cal_kp".to_owned(),
                p::CalibrationValues {
                    symbol: "cal_kp".to_owned(),
                    shape: vec![2],
                    values: vec![1.0, 2.0],
                },
            ),
            (
                "table".to_owned(),
                p::CalibrationValues {
                    symbol: "table".to_owned(),
                    shape: vec![2, 2],
                    values: vec![3.0, 4.0, 5.0, 6.0],
                },
            ),
        ]),
        result: p::BatchWriteResult {
            committed: true,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn integration_state() -> MockState {
    MockState {
        token: TOKEN.to_owned(),
        holder: p::LeaseHolder {
            actor: "human:alice@laptop".to_owned(),
            remaining_ms: 60_000,
        },
        characteristics: p::ProjectItems {
            items: vec![
                p::ProjectItem {
                    id: "cal_kp".to_owned(),
                    name: "cal_kp".to_owned(),
                    alias: "cal_kp".to_owned(),
                    unit: "ratio".to_owned(),
                    shape: vec![1],
                    ..Default::default()
                },
                p::ProjectItem {
                    id: "cal_axis".to_owned(),
                    name: "cal_axis".to_owned(),
                    alias: "cal_axis".to_owned(),
                    unit: "count".to_owned(),
                    shape: vec![3],
                    ..Default::default()
                },
            ],
            ..Default::default()
        },
        responses: HashMap::from([
            (
                "cal_kp".to_owned(),
                p::CalibrationValues {
                    symbol: "cal_kp".to_owned(),
                    shape: vec![1],
                    values: vec![1.5],
                },
            ),
            (
                "cal_axis".to_owned(),
                p::CalibrationValues {
                    symbol: "cal_axis".to_owned(),
                    shape: vec![3],
                    values: vec![1.0, 2.0, 3.0],
                },
            ),
        ]),
        result: p::BatchWriteResult {
            committed: true,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn fault_state(fault: Fault) -> MockState {
    let mut state = integration_state();
    state.fault = Some(fault);
    state
}

#[tokio::test]
async fn inspect_and_human_lease_stay_on_loopback_without_takeover() {
    let harness = start(source_state()).await;
    let mut editor = Editor::new(harness.port);

    let denied = call(&mut editor, Action::Read("cal_kp".to_owned()))
        .await
        .expect_err("未持写权不能读取");
    assert!(denied.contains("写权"));

    let inspected = call(&mut editor, Action::Inspect)
        .await
        .expect("检查应成功");
    assert!(inspected.contains("human:alice@session"));
    assert!(inspected.contains("cal_kp"));
    assert!(inspected.contains("比例增益"));
    assert!(matches!(
        editor.lease_observation(),
        Some(("human:alice@session", 1..=12_345))
    ));

    let acquired = call(&mut editor, Action::Acquire)
        .await
        .expect("申请写权应成功");
    assert!(acquired.contains("human:alice@session"));

    let released = call(&mut editor, Action::Release)
        .await
        .expect("释放写权应成功");
    assert_eq!(released, "已释放写权");
    assert_eq!(editor.lease_observation(), None);

    let state = harness.mock.snapshot();
    assert_eq!(
        state.calls,
        vec!["get_holder", "list_characteristics", "acquire", "release"]
    );
    assert_eq!(
        state.actors,
        vec![p::ActorRequest {
            kind: "human".to_owned(),
            name: "desktop".to_owned(),
        }]
    );
    assert_eq!(state.release_leases, vec![Some(SMALL_TOKEN.to_owned())]);
    assert!(!state.calls.iter().any(|call| call == "take_over"));
}

#[tokio::test]
async fn read_formats_values_and_caches_original_shape_and_values() {
    let harness = start(source_state()).await;
    let mut editor = Editor::new(harness.port);
    call(&mut editor, Action::Acquire).await.expect("申请写权");

    let output = call(&mut editor, Action::Read("cal_kp table".to_owned()))
        .await
        .expect("读取应成功");
    assert_eq!(output, "cal_kp = 1 2\ntable = 3 4 5 6");
    assert!(editor.preview(&output).is_err());
    assert_eq!(
        editor
            .preview("cal_kp = 1 2\ntable = 3 4 5 10")
            .expect("仅提交变化项"),
        "table = 3 4 5 10"
    );
    assert!(editor.run(Action::Commit(output.clone())).await.is_err());
    assert!(harness.mock.snapshot().prepares.is_empty());
    let (shape, values) = editor.draft("table").expect("二维表");
    assert_eq!(shape, [2, 2]);
    assert_eq!(values, [3., 4., 5., 6.]);
    assert!(editor.draft("absent").is_none());
    let excessive = (0..257)
        .map(|i| format!("id{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(editor.run(Action::Read(excessive)).await.is_err());
    let state = harness.mock.snapshot();
    assert_eq!(
        state.reads_seen,
        vec![
            ("cal_kp".to_owned(), Some(SMALL_TOKEN.to_owned())),
            ("table".to_owned(), Some(SMALL_TOKEN.to_owned())),
        ]
    );

    assert!(
        call(&mut editor, Action::Read("cal_kp cal_kp".to_owned()))
            .await
            .is_err()
    );
    assert_eq!(harness.mock.snapshot().read_leases.len(), 2);

    assert!(
        call(&mut editor, Action::Commit("cal_kp = 9".to_owned()))
            .await
            .is_err()
    );
    let output = call(
        &mut editor,
        Action::Commit("cal_kp = 9 10\ntable = 11 12 13 14".to_owned()),
    )
    .await
    .expect("读取缓存的形状和数量应保留到提交");
    assert!(output.contains("审计:"));

    let state = harness.mock.snapshot();
    assert_eq!(
        state
            .prepares
            .iter()
            .map(|(value, _)| value.clone())
            .collect::<Vec<_>>(),
        vec![
            p::CalibrationValues {
                symbol: "cal_kp".to_owned(),
                shape: vec![2],
                values: vec![9.0, 10.0],
            },
            p::CalibrationValues {
                symbol: "table".to_owned(),
                shape: vec![2, 2],
                values: vec![11.0, 12.0, 13.0, 14.0],
            },
        ]
    );
}

#[tokio::test]
async fn commit_rejects_ambiguous_duplicate_unknown_wrong_count_and_nonfinite() {
    let harness = start(source_state()).await;
    let mut editor = Editor::new(harness.port);
    call(&mut editor, Action::Acquire).await.expect("申请写权");
    call(&mut editor, Action::Read("cal_kp".to_owned()))
        .await
        .expect("读取应成功");

    for input in [
        "cal_kp",
        "cal_kp = 1 = 2",
        "cal_kp = 3 4\ncal_kp = 5 6",
        "unknown = 1 2",
        "cal_kp = 1",
        "cal_kp = NaN 2",
    ] {
        assert!(
            call(&mut editor, Action::Commit(input.to_owned()))
                .await
                .is_err(),
            "应拒绝提交: {input:?}"
        );
    }

    let state = harness.mock.snapshot();
    assert!(state.prepares.is_empty());
    assert!(state.batches.is_empty());

    call(&mut editor, Action::Commit("cal_kp = 7 8".to_owned()))
        .await
        .expect("非法提交不能破坏已读取的草稿");
    assert_eq!(harness.mock.snapshot().prepares.len(), 1);
}

#[tokio::test]
async fn commit_prepares_each_then_writes_one_leased_batch_and_clears_draft() {
    let mut state = source_state();
    state.result = p::BatchWriteResult {
        committed: true,
        written: vec![
            p::WriteResponse {
                symbol: "cal_kp".to_owned(),
                address: "0x1000".to_owned(),
                before_hex: "01 02".to_owned(),
                after_hex: "07 08".to_owned(),
                audited_at: "2026-12-21T01:02:03Z".to_owned(),
                ..Default::default()
            },
            p::WriteResponse {
                symbol: "table".to_owned(),
                address: "0x1002".to_owned(),
                before_hex: "03 04 05 06".to_owned(),
                after_hex: "09 0a 0b 0c".to_owned(),
                audited_at: "2026-12-21T01:02:04Z".to_owned(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let harness = start(state).await;
    let mut editor = Editor::new(harness.port);
    call(&mut editor, Action::Acquire).await.expect("申请写权");
    call(&mut editor, Action::Read("cal_kp table".to_owned()))
        .await
        .expect("读取应成功");

    let input = "cal_kp = 7 8\ntable = 9 10 11 12";
    let output = call(&mut editor, Action::Commit(input.to_owned()))
        .await
        .expect("提交应成功");
    assert!(output.contains("审计:"));
    assert!(output.contains("2026-12-21T01:02:03Z"));
    assert!(output.contains("失败: 无"));
    assert!(output.contains("未恢复: 无"));

    let state = harness.mock.snapshot();
    assert_eq!(
        state
            .prepares
            .iter()
            .map(|(value, _)| value.clone())
            .collect::<Vec<_>>(),
        vec![
            p::CalibrationValues {
                symbol: "cal_kp".to_owned(),
                shape: vec![2],
                values: vec![7.0, 8.0],
            },
            p::CalibrationValues {
                symbol: "table".to_owned(),
                shape: vec![2, 2],
                values: vec![9.0, 10.0, 11.0, 12.0],
            },
        ]
    );
    assert!(
        state
            .prepares
            .iter()
            .all(|(_, lease)| lease.as_deref() == Some(SMALL_TOKEN))
    );
    assert_eq!(state.batches.len(), 1);
    assert_eq!(state.batches[0].0.writes.len(), 2);
    assert_eq!(
        state.batches[0]
            .0
            .writes
            .iter()
            .map(|write| write.symbol.as_str())
            .collect::<Vec<_>>(),
        vec!["cal_kp", "table"]
    );
    assert_eq!(state.batches[0].1.as_deref(), Some(SMALL_TOKEN));

    let calls = state.calls.len();
    assert!(
        call(&mut editor, Action::Commit(input.to_owned()))
            .await
            .is_err()
    );
    assert_eq!(harness.mock.snapshot().calls.len(), calls);
}

#[tokio::test]
async fn failed_batch_hides_private_text_and_unrestored_without_retry() {
    let mut state = source_state();
    state.result = p::BatchWriteResult {
        committed: false,
        failure: "读取 /home/private/snapshot 失败".to_owned(),
        unrestored: vec!["0x1002 /home/private/snapshot token=private-token".to_owned()],
        written: vec![p::WriteResponse {
            symbol: "cal_kp".to_owned(),
            address: "0x1000".to_owned(),
            before_hex: "01 02".to_owned(),
            after_hex: "07 08".to_owned(),
            audited_at: "2026-12-21T02:03:04Z".to_owned(),
            ..Default::default()
        }],
    };
    let (plain, mut plain_rx) = tokio::sync::mpsc::unbounded_channel();
    let (timed, mut timed_rx) = tokio::sync::mpsc::unbounded_channel();
    let harness = start(state).await;
    let mut editor = Editor::new(harness.port)
        .with_commits(plain)
        .with_timed_commits(timed);
    call(&mut editor, Action::Acquire).await.expect("申请写权");
    call(&mut editor, Action::Read("cal_kp".to_owned()))
        .await
        .expect("读取应成功");

    let error = call(&mut editor, Action::Commit("cal_kp = 7 8".to_owned()))
        .await
        .expect_err("未提交必须返回错误");
    assert!(error.contains("审计:"));
    assert!(error.contains("2026-12-21T02:03:04Z"));
    assert!(error.contains("失败: 批量写入失败，回滚未完成"));
    assert!(error.contains("批次: batch-recovery"));
    assert!(error.contains("恢复: cal_kp · 已回写并核对"));
    assert!(error.contains("未恢复: 未报告可公开的未恢复项"));
    assert!(!error.contains("/home/private"));
    assert!(!error.contains("private-token"));
    assert!(
        plain_rx.try_recv().is_err(),
        "失败或回滚不得进入成功提交时间轴"
    );
    assert!(timed_rx.try_recv().is_err(), "失败或回滚不得发送回读时标");

    assert_eq!(harness.mock.snapshot().batches.len(), 1, "禁止自动重试");
    let calls = harness.mock.snapshot().calls.len();
    assert!(
        call(&mut editor, Action::Commit("cal_kp = 7 8".to_owned()))
            .await
            .is_err()
    );
    assert_eq!(harness.mock.snapshot().calls.len(), calls);
    assert!(plain_rx.try_recv().is_err(), "重试失败不得产生成功事件");
    assert!(timed_rx.try_recv().is_err(), "重试失败不得产生回读事件");
}

#[tokio::test]
async fn all_actions_use_real_loopback_rpcs_and_commit_in_one_batch() {
    let harness = start(integration_state()).await;
    let mut editor = Editor::new(harness.port);

    let inspected = call(&mut editor, Action::Inspect)
        .await
        .expect("检查应成功");
    assert!(inspected.contains("human:alice@laptop"));
    assert!(inspected.contains("cal_kp"));
    assert!(inspected.contains("cal_axis"));
    let mut calls = harness.mock.snapshot().calls;
    calls.sort();
    assert_eq!(calls, ["get_holder", "list_characteristics"]);
    harness.mock.clear();

    call(&mut editor, Action::Acquire)
        .await
        .expect("申请写权应成功");
    let observed = harness.mock.snapshot();
    assert_eq!(observed.actors.len(), 1);
    assert_eq!(observed.actors[0].kind, "human");
    assert!(!observed.actors[0].name.is_empty());
    assert!(!observed.calls.iter().any(|call| call == "take_over"));
    harness.mock.clear();

    let output = call(&mut editor, Action::Read("cal_kp cal_axis".to_owned()))
        .await
        .expect("读取应成功");
    assert_eq!(
        output.lines().collect::<Vec<_>>(),
        ["cal_kp = 1.5", "cal_axis = 1 2 3"]
    );
    let observed = harness.mock.snapshot();
    assert_eq!(
        observed
            .reads_seen
            .iter()
            .map(|(symbol, _)| symbol.as_str())
            .collect::<Vec<_>>(),
        ["cal_kp", "cal_axis"]
    );
    assert!(
        observed
            .reads_seen
            .iter()
            .all(|(_, lease)| lease.as_deref() == Some(TOKEN))
    );
    harness.mock.clear();

    call(
        &mut editor,
        Action::Commit("cal_kp = 2.5\ncal_axis = 4 5 6".to_owned()),
    )
    .await
    .expect("提交应成功");
    let observed = harness.mock.snapshot();
    assert_eq!(
        observed
            .prepares
            .iter()
            .map(|(values, _)| values.symbol.as_str())
            .collect::<Vec<_>>(),
        ["cal_kp", "cal_axis"]
    );
    assert_eq!(
        observed
            .prepares
            .iter()
            .map(|(values, _)| values.values.clone())
            .collect::<Vec<_>>(),
        [vec![2.5], vec![4.0, 5.0, 6.0]]
    );
    assert!(
        observed
            .prepares
            .iter()
            .all(|(_, lease)| lease.as_deref() == Some(TOKEN))
    );
    assert_eq!(observed.batches.len(), 1);
    assert_eq!(observed.batches[0].0.writes, observed.prepared);
    assert_eq!(observed.batches[0].1.as_deref(), Some(TOKEN));
    let batch = observed
        .calls
        .iter()
        .position(|call| call == "write_batch")
        .expect("提交批次");
    assert!(
        observed
            .calls
            .iter()
            .enumerate()
            .filter(|(_, call)| call.starts_with("prepare:"))
            .all(|(index, _)| index < batch)
    );
    harness.mock.clear();

    call(&mut editor, Action::Release)
        .await
        .expect("释放写权应成功");
    assert_eq!(
        harness.mock.snapshot().release_leases,
        [Some(TOKEN.to_owned())]
    );
}

#[tokio::test]
async fn invalid_inputs_and_missing_lease_are_rejected_without_rpcs() {
    let harness = start(integration_state()).await;
    let mut editor = Editor::new(harness.port);

    assert!(
        call(&mut editor, Action::Read("cal_kp".to_owned()))
            .await
            .is_err()
    );
    assert!(
        call(&mut editor, Action::Commit("cal_kp = 2.5".to_owned()))
            .await
            .is_err()
    );
    assert!(harness.mock.snapshot().calls.is_empty());

    call(&mut editor, Action::Acquire)
        .await
        .expect("申请写权应成功");
    harness.mock.clear();
    assert!(
        call(&mut editor, Action::Read(" \t\n".to_owned()))
            .await
            .is_err()
    );
    assert!(harness.mock.snapshot().calls.is_empty());

    call(&mut editor, Action::Read("cal_kp".to_owned()))
        .await
        .expect("读取应成功");
    harness.mock.clear();
    for input in ["", "cal_kp", "cal_kp = two", "cal_kp = 1 2", "unknown = 1"] {
        assert!(
            call(&mut editor, Action::Commit(input.to_owned()))
                .await
                .is_err(),
            "非法输入不能提交: {input:?}"
        );
    }
    let observed = harness.mock.snapshot();
    assert!(observed.calls.is_empty());
    assert!(observed.prepares.is_empty());
    assert!(observed.batches.is_empty());
}

#[tokio::test]
async fn inconsistent_legacy_success_never_publishes_a_commit_or_retries() {
    for result in [
        p::BatchWriteResult {
            failure: "private-device-detail".into(),
            ..Default::default()
        },
        p::BatchWriteResult {
            unrestored: vec!["cal_kp".into()],
            ..Default::default()
        },
        p::BatchWriteResult {
            written: vec![p::WriteResponse::default(); 2],
            ..Default::default()
        },
    ] {
        let mut state = integration_state();
        state.result = p::BatchWriteResult {
            committed: true,
            ..result
        };
        let harness = start(state).await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut editor = seeded(&harness).await.with_commits(tx);
        let error = call(&mut editor, Action::Commit("cal_kp = 2.5".into()))
            .await
            .expect_err("矛盾回执");
        assert!(error.contains("结果未知"), "{error}");
        assert!(!error.contains("private-device-detail"));
        assert!(rx.try_recv().is_err());
        assert_eq!(harness.mock.snapshot().batches.len(), 1);
        assert!(editor.draft("cal_kp").is_none());
    }
}

#[tokio::test]
async fn prepared_symbol_without_address_never_reaches_batch_write() {
    let harness = start(fault_state(Fault::MissingAddress)).await;
    let mut editor = seeded(&harness).await;
    let error = call(&mut editor, Action::Commit("cal_kp = 2.5".to_owned()))
        .await
        .expect_err("无地址不能提交");
    assert!(error.contains("预检返回内容与提交不一致"), "{error}");
    let observed = harness.mock.snapshot();
    assert_eq!(observed.prepares.len(), 1);
    assert!(observed.batches.is_empty());
    assert!(editor.draft("cal_kp").is_some());
}

#[tokio::test]
async fn rpc_failures_and_rejected_batches_are_not_retried() {
    let harness = start(fault_state(Fault::GetHolder)).await;
    let mut editor = Editor::new(harness.port);
    assert!(call(&mut editor, Action::Inspect).await.is_err());
    assert_eq!(
        harness
            .mock
            .snapshot()
            .calls
            .iter()
            .filter(|call| call.as_str() == "get_holder")
            .count(),
        1
    );

    let harness = start(fault_state(Fault::ListCharacteristics)).await;
    let mut editor = Editor::new(harness.port);
    assert!(call(&mut editor, Action::Inspect).await.is_err());
    assert_eq!(
        harness
            .mock
            .snapshot()
            .calls
            .iter()
            .filter(|call| call.as_str() == "list_characteristics")
            .count(),
        1
    );

    let harness = start(fault_state(Fault::Acquire)).await;
    let mut editor = Editor::new(harness.port);
    assert!(call(&mut editor, Action::Acquire).await.is_err());
    let observed = harness.mock.snapshot();
    assert_eq!(observed.actors.len(), 1);
    assert_eq!(
        observed
            .calls
            .iter()
            .filter(|call| call.as_str() == "acquire")
            .count(),
        1
    );
    assert!(!observed.calls.iter().any(|call| call == "take_over"));

    let harness = start(fault_state(Fault::Read)).await;
    let mut editor = acquired(&harness).await;
    assert!(
        call(&mut editor, Action::Read("cal_kp".to_owned()))
            .await
            .is_err()
    );
    assert_eq!(harness.mock.snapshot().reads_seen.len(), 1);

    for fault in [Fault::Prepare, Fault::WrongLength] {
        let (plain, mut plain_rx) = tokio::sync::mpsc::unbounded_channel();
        let (timed, mut timed_rx) = tokio::sync::mpsc::unbounded_channel();
        let harness = start(fault_state(fault)).await;
        let mut editor = seeded(&harness)
            .await
            .with_commits(plain)
            .with_timed_commits(timed);
        assert!(
            call(&mut editor, Action::Commit("cal_kp = 2.5".to_owned()))
                .await
                .is_err()
        );
        let observed = harness.mock.snapshot();
        assert_eq!(observed.prepares.len(), 1);
        assert!(observed.batches.is_empty());
        assert!(plain_rx.try_recv().is_err(), "预检失败不得触发成功事件");
        assert!(timed_rx.try_recv().is_err(), "预检失败不得发送回读时标");

        assert!(editor.draft("cal_kp").is_some(), "预检失败仍可修订");
    }
    for fault in [Fault::Batch, Fault::BatchRejected] {
        let (plain, mut plain_rx) = tokio::sync::mpsc::unbounded_channel();
        let (timed, mut timed_rx) = tokio::sync::mpsc::unbounded_channel();
        let harness = start(fault_state(fault)).await;
        let mut editor = seeded(&harness)
            .await
            .with_commits(plain)
            .with_timed_commits(timed);
        assert!(
            call(&mut editor, Action::Commit("cal_kp = 2.5".to_owned()))
                .await
                .is_err()
        );
        let observed = harness.mock.snapshot();
        assert_eq!(observed.prepares.len(), 1);
        assert!(editor.draft("cal_kp").is_none(), "批次发出后不得复用旧草稿");
        assert_eq!(observed.batches.len(), 1);
        assert!(
            plain_rx.try_recv().is_err(),
            "RPC 失败或拒收不得触发成功事件"
        );
        assert!(
            timed_rx.try_recv().is_err(),
            "RPC 失败或拒收不得发送回读时标"
        );
    }

    let harness = start(fault_state(Fault::Release)).await;
    let mut editor = acquired(&harness).await;
    assert!(call(&mut editor, Action::Release).await.is_err());
    assert_eq!(harness.mock.snapshot().release_leases.len(), 1);
}

async fn approved_batch_diagnostic(port: u16) -> openape_diag::Diagnostic {
    use openape_desktop_source::assist::Intent;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("监听");
    let mut client = tokio::net::TcpStream::connect(listener.local_addr().expect("地址"))
        .await
        .expect("连接");
    let action = p::AssistedAction::CalibrationBatchWrite {
        changes: vec![p::BatchChange {
            symbol: "cal_kp".into(),
            shape: vec![2],
            expected: vec![1.0, 2.0],
            values: vec![7.0, 8.0],
        }],
    };
    let mut request = serde_json::to_vec(&action).expect("编码");
    request.push(b'\n');
    client.write_all(&request).await.expect("发送");
    let intent = Intent::accept(listener).await.expect("意图");
    let (_stop, rx) = tokio::sync::oneshot::channel();
    let (result, wire) = tokio::join!(intent.approve(port, rx), async {
        let mut probe = [0; 31];
        client.read_exact(&mut probe).await.expect("探测");
        assert!(probe.starts_with(b"OPENAPE-CHECK "));
        client.write_all(&probe).await.expect("回送");
        let mut wire = Vec::new();
        client.read_to_end(&mut wire).await.expect("读回");
        wire
    });
    assert!(result.is_err());
    let reply: Result<String, Box<openape_diag::Diagnostic>> =
        serde_json::from_slice(&wire).expect("脱敏回执");
    *reply.expect_err("故障诊断")
}

#[tokio::test]
async fn editor_and_approved_mcp_batch_share_four_loopback_failures() {
    use openape_diag::{Diagnostic, Domain, ExecutionState, FaultCode, Severity, Target};
    let target = Target::variable("cal_kp").with_field("values[0]");
    let failures = [
        Diagnostic::out_of_range(
            FaultCode::from_const(Domain::Session, 15),
            Severity::Error,
            "越界",
            target.clone(),
            "0..=5".into(),
            "7".into(),
        ),
        Diagnostic::lease_expired(
            FaultCode::from_const(Domain::Session, 21),
            Severity::Error,
            "写权到期",
            Target::session("lease").with_field("token"),
            "lease_expired",
        ),
        Diagnostic::timeout(
            FaultCode::from_const(Domain::Xcp, 1),
            Severity::Error,
            "超时",
            Some(target.clone()),
            "无回执",
        ),
        Diagnostic::rollback_failed(
            FaultCode::from_const(Domain::Session, 13),
            Severity::Error,
            "回滚失败",
            Some(target),
            ["cal_kp"],
            [openape_diag::Cause::new("读回失败")],
        ),
    ];
    for diagnostic in failures {
        let mut state = source_state();
        state.batch_diagnostic = Some(diagnostic.clone());
        state.result.committed = false;
        state.result.failure = "token=private-token".into();
        if diagnostic.execution() == ExecutionState::Partial {
            state.result.unrestored = vec!["cal_kp".into()];
        }
        let harness = start(state).await;
        let mut editor = seeded(&harness).await;
        let error = editor
            .run_detailed(Action::Commit("cal_kp = 7 8".into()))
            .await
            .expect_err("人工提交应失败");
        let json = error.diagnostic_json().expect("复制诊断");
        assert_eq!(
            serde_json::from_str::<Diagnostic>(&json).expect("解析"),
            diagnostic
        );
        assert!(error.report().contains(&diagnostic.to_string()));
        assert!(!error.report().contains("private-token"));
        assert_eq!(
            editor.draft("cal_kp").is_some(),
            diagnostic.execution() == ExecutionState::Rejected
        );
        assert_eq!(harness.mock.snapshot().batches.len(), 1);
        call(&mut editor, Action::Release).await.expect("释放");
        harness.mock.clear();
        let public = tokio::time::timeout(
            Duration::from_secs(10),
            approved_batch_diagnostic(harness.port),
        )
        .await
        .expect("协作限时");
        assert_eq!(public, diagnostic.for_assisted_batch(&["cal_kp"]));
        assert!(!public.auto_retry_allowed());
        let history = harness.mock.snapshot();
        assert_eq!(history.batches.len(), 1);
        assert_eq!(history.actors.len(), 1);
        assert_eq!(history.release_leases.len(), 1);
    }
}
