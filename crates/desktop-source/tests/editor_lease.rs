//! 写权过期保留草稿、重新申请、提交前重读冲突与 MCP 身份归属。
#![allow(clippy::expect_used)]

use openape_desktop_source::editor::{Action, Editor};
use openape_proto::{
    self as p,
    calibration_server::{Calibration, CalibrationServer},
    calibration_view_server::{CalibrationView, CalibrationViewServer},
    write_lease_server::{WriteLease, WriteLeaseServer},
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status, metadata::MetadataValue, transport::Server};

const LEASE_HEADER: &str = "x-openape-lease";
const REASON_HEADER: &str = "x-openape-reason";
const ACTION_HEADER: &str = "x-openape-action";

#[derive(Clone, Default)]
struct State {
    device: HashMap<String, p::CalibrationValues>,
    maxs: HashMap<String, f64>,
    active_token: Option<String>,
    taken_over: bool,
    next_token: u64,
    expire_after_prepare: bool,
    acquired: Vec<p::ActorRequest>,
    take_overs: Vec<p::ActorRequest>,
    reads: Vec<(String, Option<String>)>,
    prepares: Vec<(p::CalibrationValues, Option<String>)>,
    prepared_values: HashMap<String, p::CalibrationValues>,
    batches: Vec<(p::BatchWriteRequest, Option<String>)>,
    committed: Vec<p::BatchWriteRequest>,
}

#[derive(Clone)]
struct Mock {
    state: Arc<Mutex<State>>,
}

impl Mock {
    fn new(state: State) -> Self {
        Self {
            state: Arc::new(Mutex::new(state)),
        }
    }

    fn snapshot(&self) -> State {
        self.state.lock().expect("模拟状态锁").clone()
    }

    fn expire(&self) {
        self.state.lock().expect("模拟状态锁").active_token = None;
    }

    fn mark_taken_over(&self) {
        let mut state = self.state.lock().expect("模拟状态锁");
        state.active_token = None;
        state.taken_over = true;
    }

    fn set_device(&self, symbol: &str, values: Vec<f64>) {
        self.state
            .lock()
            .expect("模拟状态锁")
            .device
            .insert(symbol.to_owned(), calibration(symbol, values));
    }

    fn set_max(&self, symbol: &str, max: f64) {
        self.state
            .lock()
            .expect("模拟状态锁")
            .maxs
            .insert(symbol.to_owned(), max);
    }
}

fn lease_header<T>(request: &Request<T>) -> Option<String> {
    request
        .metadata()
        .get(LEASE_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

fn expired_status() -> Status {
    let mut status = Status::permission_denied("写权租约已超时，该令牌不能再用于写入");
    status
        .metadata_mut()
        .insert(REASON_HEADER, MetadataValue::from_static("lease_expired"));
    status
        .metadata_mut()
        .insert(ACTION_HEADER, MetadataValue::from_static("acquire_lease"));
    let diagnostic = openape_diag::Diagnostic::new(
        openape_diag::FaultCode::from_const(openape_diag::Domain::Session, 21),
        openape_diag::Severity::Error,
        status.message(),
    )
    .with_execution(openape_diag::ExecutionState::Rejected)
    .with_actual("lease_expired")
    .with_retry(openape_diag::RetryCondition::after_condition(
        "acquire_lease",
    ));
    status.metadata_mut().insert_bin(
        "x-openape-diagnostic-bin",
        MetadataValue::from_bytes(&serde_json::to_vec(&diagnostic).expect("编码诊断")),
    );
    status
}

fn taken_over_status() -> Status {
    let mut status = Status::permission_denied("写权已被其他会话接管");
    status.metadata_mut().insert(
        REASON_HEADER,
        MetadataValue::from_static("lease_taken_over"),
    );
    status.metadata_mut().insert(
        ACTION_HEADER,
        MetadataValue::from_static("wait_or_takeover"),
    );
    status
}

fn authorize(state: &State, lease: Option<&str>) -> Result<(), Status> {
    if state.active_token.as_deref().is_some() && state.active_token.as_deref() == lease {
        Ok(())
    } else if state.taken_over {
        Err(taken_over_status())
    } else {
        Err(expired_status())
    }
}

fn calibration(symbol: &str, values: Vec<f64>) -> p::CalibrationValues {
    p::CalibrationValues {
        symbol: symbol.to_owned(),
        shape: vec![u32::try_from(values.len()).unwrap_or(u32::MAX)],
        values,
    }
}

fn state_with(symbols: &[(&str, Vec<f64>)]) -> State {
    State {
        device: symbols
            .iter()
            .map(|(symbol, values)| ((*symbol).to_owned(), calibration(symbol, values.clone())))
            .collect(),
        ..Default::default()
    }
}

#[tonic::async_trait]
impl WriteLease for Mock {
    async fn acquire(
        &self,
        request: Request<p::ActorRequest>,
    ) -> Result<Response<p::LeaseGrant>, Status> {
        let actor = request.into_inner();
        if !matches!(actor.kind.as_str(), "human" | "ai" | "cli")
            || actor.name.trim().is_empty()
            || actor.name.len() > 128
            || actor.name.chars().any(char::is_control)
            || actor.name.contains('@')
        {
            return Err(Status::invalid_argument("驱动者类别或名称不合法"));
        }
        let mut state = self.state.lock().expect("模拟状态锁");
        state.acquired.push(actor.clone());
        state.taken_over = false;
        state.next_token += 1;
        let token = format!("lease-{}", state.next_token);
        state.active_token = Some(token.clone());
        let holder = p::LeaseHolder {
            actor: format!("{}:{}@session-{}", actor.kind, actor.name, state.next_token),
            remaining_ms: 60_000,
        };
        Ok(Response::new(p::LeaseGrant {
            token,
            holder: Some(holder),
        }))
    }

    async fn take_over(
        &self,
        request: Request<p::ActorRequest>,
    ) -> Result<Response<p::LeaseGrant>, Status> {
        self.state
            .lock()
            .expect("模拟状态锁")
            .take_overs
            .push(request.into_inner());
        Err(Status::permission_denied("takeover disabled"))
    }

    async fn release(&self, request: Request<p::Empty>) -> Result<Response<p::Empty>, Status> {
        let lease = lease_header(&request);
        let mut state = self.state.lock().expect("模拟状态锁");
        authorize(&state, lease.as_deref())?;
        state.active_token = None;
        Ok(Response::new(p::Empty {}))
    }

    async fn get_holder(&self, _: Request<p::Empty>) -> Result<Response<p::LeaseHolder>, Status> {
        Ok(Response::new(p::LeaseHolder::default()))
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
        let (values, max) = {
            let mut state = self.state.lock().expect("模拟状态锁");
            state.reads.push((symbol.clone(), lease.clone()));
            authorize(&state, lease.as_deref())?;
            let values = state
                .device
                .get(&symbol)
                .cloned()
                .ok_or_else(|| Status::invalid_argument("unknown symbol"))?;
            (values, state.maxs.get(&symbol).copied())
        };
        let mut response = Response::new(values);
        if let Some(max) = max {
            response.metadata_mut().insert(
                "x-openape-max",
                MetadataValue::try_from(max.to_string()).expect("量程元数据"),
            );
        }
        Ok(response)
    }

    async fn prepare(
        &self,
        request: Request<p::CalibrationValues>,
    ) -> Result<Response<p::WriteRequest>, Status> {
        let lease = lease_header(&request);
        let input = request.into_inner();
        let mut state = self.state.lock().expect("模拟状态锁");
        state.prepares.push((input.clone(), lease.clone()));
        authorize(&state, lease.as_deref())?;
        state
            .prepared_values
            .insert(input.symbol.clone(), input.clone());
        if state.expire_after_prepare {
            state.expire_after_prepare = false;
            state.active_token = None;
        }
        Ok(Response::new(p::WriteRequest {
            symbol: input.symbol,
            address: "0x1000".to_owned(),
            len: u32::try_from(input.values.len()).unwrap_or(u32::MAX),
            data_hex: "00".repeat(input.values.len()),
            value: input.values.first().copied(),
            ..Default::default()
        }))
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
        let mut state = self.state.lock().expect("模拟状态锁");
        state.batches.push((batch.clone(), lease.clone()));
        authorize(&state, lease.as_deref())?;
        let updates = batch
            .writes
            .iter()
            .filter_map(|write| {
                state
                    .prepared_values
                    .get(&write.symbol)
                    .cloned()
                    .map(|values| (write.symbol.clone(), values))
            })
            .collect::<Vec<_>>();
        for (symbol, values) in updates {
            state.device.insert(symbol, values);
        }
        state.committed.push(batch);
        Ok(Response::new(p::BatchWriteResult {
            committed: true,
            ..Default::default()
        }))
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

async fn start(state: State) -> Harness {
    let mock = Mock::new(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定回环端口");
    let port = listener.local_addr().expect("读取回环端口").port();
    let service = mock.clone();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(WriteLeaseServer::new(service.clone()))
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

#[tokio::test]
async fn for_mcp_acquires_as_ai_actor_and_stays_distinct_from_human() {
    let harness = start(state_with(&[("a", vec![1.0, 2.0])])).await;
    let mut mcp = Editor::for_mcp(harness.port);
    let output = call(&mut mcp, Action::Acquire)
        .await
        .expect("MCP 申请写权应成功");
    assert!(output.contains("ai:mcp@session-1"), "{output}");
    call(&mut mcp, Action::Release)
        .await
        .expect("释放写权应成功");

    let mut human = Editor::new(harness.port);
    let output = call(&mut human, Action::Acquire)
        .await
        .expect("人工申请写权应成功");
    assert!(output.contains("human:desktop@session-2"), "{output}");

    let state = harness.mock.snapshot();
    assert_eq!(
        state.acquired,
        [
            p::ActorRequest {
                kind: "ai".to_owned(),
                name: "mcp".to_owned(),
            },
            p::ActorRequest {
                kind: "human".to_owned(),
                name: "desktop".to_owned(),
            },
        ]
    );
    assert!(state.take_overs.is_empty());
}

#[tokio::test]
async fn expired_lease_reacquire_preserves_draft_and_commit_uses_new_lease() {
    let mut state = state_with(&[("a", vec![1.0, 2.0]), ("b", vec![3.0, 4.0])]);
    state.maxs.insert("a".to_owned(), 100.0);
    let harness = start(state).await;
    let mut editor = Editor::new(harness.port);
    call(&mut editor, Action::Acquire)
        .await
        .expect("申请写权应成功");
    call(&mut editor, Action::Read("a b".to_owned()))
        .await
        .expect("读取应成功");
    assert_eq!(editor.stage("a = 5 6").expect("暂存应成功"), 1);
    let metadata_before = editor.metadata("a").cloned().expect("读取元数据");

    harness.mock.expire();
    let reacquired = call(&mut editor, Action::Acquire)
        .await
        .expect("过期后重新申请写权应成功");
    assert!(reacquired.contains("session-2"), "{reacquired}");
    assert_eq!(editor.draft("a").expect("草稿应保留").1, [1.0, 2.0]);
    assert_eq!(editor.staged_text(), "a = 5 6");
    assert_eq!(editor.staged_values("a"), Some(&[5.0, 6.0][..]));
    assert_eq!(editor.metadata("a"), Some(&metadata_before));

    call(&mut editor, Action::Commit("a = 5 6".to_owned()))
        .await
        .expect("重新申请后的提交应成功");
    let state = harness.mock.snapshot();
    assert_eq!(state.acquired.len(), 2);
    let commit_reads = state
        .reads
        .iter()
        .filter(|(symbol, _)| symbol == "a")
        .collect::<Vec<_>>();
    assert_eq!(commit_reads.len(), 2, "提交前应重读核对");
    assert_eq!(
        commit_reads.last().expect("提交前重读").1.as_deref(),
        Some("lease-2")
    );
    assert!(
        state
            .prepares
            .iter()
            .all(|(_, lease)| lease.as_deref() == Some("lease-2"))
    );
    assert_eq!(state.batches.len(), 1);
    assert_eq!(state.batches[0].1.as_deref(), Some("lease-2"));
    assert_eq!(state.committed.len(), 1);
    assert_eq!(
        state.device.get("a").expect("设备值").values.as_slice(),
        [5.0, 6.0]
    );
    assert!(editor.draft("a").is_none());
    assert_eq!(editor.staged_text(), "");

    call(&mut editor, Action::Read("a".to_owned()))
        .await
        .expect("提交后重新读取");
    editor.stage("a = 7 8").expect("再次暂存");
    harness.mock.expire();
    let error = call(&mut editor, Action::Commit("a = 7 8".to_owned()))
        .await
        .expect_err("提交时过期不得自动重新申请写权");
    assert!(error.contains("写权已过期"), "{error}");
    assert!(
        error.contains("[4021]") && error.contains("lease_expired"),
        "{error}"
    );
    assert!(error.contains("本地草稿已保留"), "{error}");
    let state = harness.mock.snapshot();
    assert_eq!(state.acquired.len(), 2, "不得自动重新申请");
    assert_eq!(state.batches.len(), 1);
    assert_eq!(editor.draft("a").expect("草稿保留").1, [5.0, 6.0]);
    assert_eq!(editor.staged_text(), "a = 7 8");

    call(&mut editor, Action::Acquire)
        .await
        .expect("显式重新申请写权应成功");
    call(&mut editor, Action::Commit("a = 7 8".to_owned()))
        .await
        .expect("显式重新申请后提交应成功");
    let state = harness.mock.snapshot();
    assert_eq!(state.acquired.len(), 3);
    assert_eq!(state.batches.len(), 2);
    assert_eq!(state.batches[1].1.as_deref(), Some("lease-3"));
    assert_eq!(state.committed.len(), 2);
    assert_eq!(
        state.device.get("a").expect("设备值").values.as_slice(),
        [7.0, 8.0]
    );
}

#[tokio::test]
async fn commit_never_reacquires_and_blocks_conflict_after_explicit_reacquire() {
    let harness = start(state_with(&[("a", vec![1.0, 2.0]), ("b", vec![3.0, 4.0])])).await;
    let mut editor = Editor::new(harness.port);
    call(&mut editor, Action::Acquire)
        .await
        .expect("申请写权应成功");
    call(&mut editor, Action::Read("a b".to_owned()))
        .await
        .expect("读取应成功");
    editor.stage("a = 5 6").expect("暂存应成功");
    harness.mock.expire();
    harness.mock.set_device("a", vec![9.0, 9.0]);

    let error = call(&mut editor, Action::Commit("a = 5 6".to_owned()))
        .await
        .expect_err("过期令牌不得自动重新申请或写入");
    assert!(error.contains("写权已过期"), "{error}");
    assert!(
        error.contains("[4021]") && error.contains("lease_expired"),
        "{error}"
    );
    assert!(error.contains("本地草稿已保留"), "{error}");
    let state = harness.mock.snapshot();
    assert_eq!(state.acquired.len(), 1, "提交不得自动重新申请写权");
    assert!(state.prepares.is_empty());
    assert!(state.batches.is_empty());
    assert_eq!(editor.draft("a").expect("过期保留基线").1, [1.0, 2.0]);
    assert_eq!(editor.staged_text(), "a = 5 6");

    call(&mut editor, Action::Acquire)
        .await
        .expect("显式重新申请写权应成功");
    let error = call(&mut editor, Action::Commit("a = 5 6".to_owned()))
        .await
        .expect_err("外部改值必须阻止覆盖");
    assert!(error.contains("冲突"), "{error}");
    assert!(error.contains("阻止覆盖"), "{error}");
    let state = harness.mock.snapshot();
    assert_eq!(state.acquired.len(), 2);
    assert!(state.prepares.is_empty());
    assert!(state.batches.is_empty());
    assert!(state.committed.is_empty());
    assert_eq!(editor.draft("a").expect("冲突保留基线").1, [1.0, 2.0]);
    assert_eq!(editor.staged_text(), "a = 5 6");
    assert_eq!(editor.staged_values("a"), Some(&[5.0, 6.0][..]));
}

#[tokio::test]
async fn read_never_reacquires_and_preserves_draft_on_conflict_after_explicit_reacquire() {
    let harness = start(state_with(&[("a", vec![1.0, 2.0])])).await;
    let mut editor = Editor::for_mcp(harness.port);
    call(&mut editor, Action::Acquire)
        .await
        .expect("申请写权应成功");
    call(&mut editor, Action::Read("a".to_owned()))
        .await
        .expect("读取应成功");
    editor.stage("a = 5 6").expect("暂存应成功");
    harness.mock.expire();
    harness.mock.set_device("a", vec![7.0, 8.0]);

    let error = call(&mut editor, Action::Read("a".to_owned()))
        .await
        .expect_err("过期令牌读取应要求显式重新申请");
    assert!(error.contains("写权已过期"), "{error}");
    assert!(
        error.contains("[4021]") && error.contains("lease_expired"),
        "{error}"
    );
    assert!(error.contains("本地草稿已保留"), "{error}");
    assert_eq!(
        harness.mock.snapshot().acquired.len(),
        1,
        "读取不得自动重新申请写权"
    );
    assert_eq!(editor.draft("a").expect("过期保留原基线").1, [1.0, 2.0]);
    assert_eq!(editor.staged_text(), "a = 5 6");

    call(&mut editor, Action::Acquire)
        .await
        .expect("显式重新申请写权应成功");
    let error = call(&mut editor, Action::Read("a".to_owned()))
        .await
        .expect_err("重读冲突应拒绝");
    assert!(error.contains("设备值或定义已改变"), "{error}");
    assert_eq!(
        harness.mock.snapshot().acquired.len(),
        2,
        "显式重新申请一次"
    );
    assert_eq!(editor.draft("a").expect("冲突保留原基线").1, [1.0, 2.0]);
    assert_eq!(editor.staged_text(), "a = 5 6");

    assert_eq!(editor.stage("a = 1 2").expect("恢复原值应撤销暂存"), 0);
    call(&mut editor, Action::Read("a".to_owned()))
        .await
        .expect("丢弃暂存后重读应成功");
    assert_eq!(editor.draft("a").expect("新基线").1, [7.0, 8.0]);
}

#[tokio::test]
async fn taken_over_lease_does_not_reacquire_and_preserves_draft() {
    let harness = start(state_with(&[("a", vec![1.0, 2.0])])).await;
    let mut editor = Editor::for_mcp(harness.port);
    call(&mut editor, Action::Acquire)
        .await
        .expect("申请写权应成功");
    call(&mut editor, Action::Read("a".to_owned()))
        .await
        .expect("读取应成功");
    editor.stage("a = 5 6").expect("暂存应成功");
    harness.mock.mark_taken_over();

    let error = call(&mut editor, Action::Read("a".to_owned()))
        .await
        .expect_err("被接管令牌不得读取");
    assert!(error.contains("接管"), "{error}");
    assert_eq!(harness.mock.snapshot().acquired.len(), 1);
    assert_eq!(editor.draft("a").expect("接管保留基线").1, [1.0, 2.0]);
    assert_eq!(editor.staged_text(), "a = 5 6");

    let error = call(&mut editor, Action::Commit("a = 5 6".to_owned()))
        .await
        .expect_err("被接管令牌不得提交");
    assert!(error.contains("接管"), "{error}");
    let state = harness.mock.snapshot();
    assert_eq!(state.acquired.len(), 1, "被接管后不得自动重新申请");
    assert!(state.prepares.is_empty());
    assert!(state.batches.is_empty());
    assert_eq!(editor.draft("a").expect("接管保留基线").1, [1.0, 2.0]);
    assert_eq!(editor.staged_text(), "a = 5 6");
    assert_eq!(editor.staged_values("a"), Some(&[5.0, 6.0][..]));
}

#[tokio::test]
async fn commit_blocks_overwrite_when_definition_metadata_changes() {
    let mut state = state_with(&[("a", vec![1.0, 2.0])]);
    state.maxs.insert("a".to_owned(), 100.0);
    let harness = start(state).await;
    let mut editor = Editor::new(harness.port);
    call(&mut editor, Action::Acquire)
        .await
        .expect("申请写权应成功");
    call(&mut editor, Action::Read("a".to_owned()))
        .await
        .expect("读取应成功");
    editor.stage("a = 5 6").expect("暂存应成功");
    harness.mock.set_max("a", 200.0);

    let error = call(&mut editor, Action::Commit("a = 5 6".to_owned()))
        .await
        .expect_err("定义元数据变化必须阻止覆盖");
    assert!(error.contains("定义或元数据"), "{error}");
    assert!(error.contains("阻止覆盖"), "{error}");
    let state = harness.mock.snapshot();
    assert!(state.prepares.is_empty());
    assert!(state.batches.is_empty());
    assert!(state.committed.is_empty());
    assert_eq!(editor.draft("a").expect("保留原基线").1, [1.0, 2.0]);
    assert_eq!(editor.staged_text(), "a = 5 6");
}

#[tokio::test]
async fn expired_lease_rejected_at_write_batch_preserves_draft_without_write() {
    let mut state = state_with(&[("a", vec![1.0, 2.0])]);
    state.expire_after_prepare = true;
    let harness = start(state).await;
    let mut editor = Editor::new(harness.port);
    call(&mut editor, Action::Acquire)
        .await
        .expect("申请写权应成功");
    call(&mut editor, Action::Read("a".to_owned()))
        .await
        .expect("读取应成功");
    editor.stage("a = 5 6").expect("暂存应成功");

    let error = call(&mut editor, Action::Commit("a = 5 6".to_owned()))
        .await
        .expect_err("批次遇过期必须报错");
    assert!(error.contains("未写入"), "{error}");
    assert!(error.contains("本地草稿已保留"), "{error}");
    let state = harness.mock.snapshot();
    assert_eq!(state.prepares.len(), 1);
    assert_eq!(state.batches.len(), 1);
    assert!(state.committed.is_empty());
    assert_eq!(
        state
            .device
            .get("a")
            .expect("设备保持原值")
            .values
            .as_slice(),
        [1.0, 2.0]
    );
    assert_eq!(editor.draft("a").expect("保留草稿").1, [1.0, 2.0]);
    assert_eq!(editor.staged_text(), "a = 5 6");
    assert_eq!(editor.staged_values("a"), Some(&[5.0, 6.0][..]));
}
