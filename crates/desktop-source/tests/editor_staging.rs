//! 跨批读取后的统一暂存：顺序、去重更新、基线保护、原子校验与清理。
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
use tonic::{Request, Response, Status, transport::Server};

const TOKEN: &str = "editor-staging-token";

#[derive(Clone, Default)]
struct State {
    responses: HashMap<String, p::CalibrationValues>,
    write_fail: bool,
    prepares: Vec<String>,
    batches: Vec<p::BatchWriteRequest>,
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

    fn set_response(&self, symbol: &str, values: Vec<f64>) {
        self.state
            .lock()
            .expect("模拟状态锁")
            .responses
            .insert(symbol.to_owned(), calibration(symbol, values));
    }

    fn set_write_fail(&self, write_fail: bool) {
        self.state.lock().expect("模拟状态锁").write_fail = write_fail;
    }
}

#[tonic::async_trait]
impl WriteLease for Mock {
    async fn acquire(
        &self,
        _: Request<p::ActorRequest>,
    ) -> Result<Response<p::LeaseGrant>, Status> {
        Ok(Response::new(p::LeaseGrant {
            token: TOKEN.to_owned(),
            holder: Some(p::LeaseHolder {
                actor: "human:test".to_owned(),
                remaining_ms: 60_000,
            }),
        }))
    }

    async fn take_over(
        &self,
        _: Request<p::ActorRequest>,
    ) -> Result<Response<p::LeaseGrant>, Status> {
        Err(Status::permission_denied("takeover disabled"))
    }

    async fn release(&self, _: Request<p::Empty>) -> Result<Response<p::Empty>, Status> {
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
        let symbol = request.into_inner().symbol;
        let values = self
            .state
            .lock()
            .expect("模拟状态锁")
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
        let input = request.into_inner();
        self.state
            .lock()
            .expect("模拟状态锁")
            .prepares
            .push(input.symbol.clone());
        Ok(Response::new(p::WriteRequest {
            symbol: input.symbol,
            address: "0x1000".to_owned(),
            len: u32::try_from(input.values.len()).unwrap_or(u32::MAX),
            data_hex: "00".repeat(input.values.len()),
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
        let batch = request.into_inner();
        let mut state = self.state.lock().expect("模拟状态锁");
        state.batches.push(batch);
        if state.write_fail {
            return Err(Status::unavailable("response lost"));
        }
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

async fn acquired(harness: &Harness) -> Editor {
    let mut editor = Editor::new(harness.port);
    call(&mut editor, Action::Acquire)
        .await
        .expect("申请写权应成功");
    editor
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
        responses: symbols
            .iter()
            .map(|(symbol, values)| ((*symbol).to_owned(), calibration(symbol, values.clone())))
            .collect(),
        ..Default::default()
    }
}

#[tokio::test]
async fn stage_collects_in_first_order_updates_duplicates_and_keeps_baseline() {
    let harness = start(state_with(&[
        ("a", vec![1.0, 2.0]),
        ("b", vec![3.0, 4.0]),
        ("c", vec![5.0]),
    ]))
    .await;
    let mut editor = acquired(&harness).await;
    call(&mut editor, Action::Read("a b".to_owned()))
        .await
        .expect("首批读取");

    assert_eq!(editor.stage("a = 2 2\nb = 4 4").expect("首批修改应暂存"), 2);
    assert_eq!(editor.staged_text(), "a = 2 2\nb = 4 4");

    harness.mock.set_response("a", vec![8.0, 9.0]);
    assert!(
        call(&mut editor, Action::Read("a c".to_owned()))
            .await
            .is_err()
    );
    assert_eq!(editor.staged_text(), "a = 2 2\nb = 4 4");
    call(&mut editor, Action::Read("c".to_owned()))
        .await
        .expect("后续读取不得覆盖已读基线");
    assert_eq!(editor.draft("a").expect("基线保留").1, [1.0, 2.0]);
    assert_eq!(editor.stage("c = 6").expect("跨批暂存"), 3);
    assert_eq!(editor.staged_text(), "a = 2 2\nb = 4 4\nc = 6");

    assert_eq!(editor.stage("a = 7 8").expect("重复项原位更新"), 3);
    assert_eq!(editor.staged_text(), "a = 7 8\nb = 4 4\nc = 6");
    assert_eq!(
        editor
            .stage("a = 1 2\nc = 9")
            .expect("恢复原值会撤销对应暂存"),
        2
    );
    assert_eq!(editor.staged_text(), "b = 4 4\nc = 9");
    assert_eq!(editor.draft("b").expect("原始基线").1, [3.0, 4.0]);

    assert!(editor.unstage("b"));
    assert!(!editor.unstage("b"));
    assert_eq!(editor.staged_text(), "c = 9");
    editor.clear_staged();
    assert_eq!(editor.staged_text(), "");
    assert!(editor.draft("b").is_some(), "清空暂存不影响读取基线");
}

#[tokio::test]
async fn stage_validation_and_limit_are_atomic() {
    let mut symbols = (0..256)
        .map(|index| (format!("s{index}"), vec![f64::from(index)]))
        .collect::<Vec<_>>();
    symbols.push(("tail".to_owned(), vec![999.0]));
    let state = State {
        responses: symbols
            .iter()
            .map(|(symbol, values)| (symbol.clone(), calibration(symbol, values.clone())))
            .collect(),
        ..Default::default()
    };
    let harness = start(state).await;
    let mut editor = acquired(&harness).await;
    let first = (0..256)
        .map(|index| format!("s{index}"))
        .collect::<Vec<_>>()
        .join(" ");
    call(&mut editor, Action::Read(first))
        .await
        .expect("整批读取");
    call(&mut editor, Action::Read("tail".to_owned()))
        .await
        .expect("跨批读取");

    let mut overflow = (0..256)
        .map(|index| format!("s{index} = {}", index + 1))
        .collect::<Vec<_>>();
    overflow.push("tail = 1000".to_owned());
    let overflow = overflow.join("\n");
    assert!(editor.stage(&overflow).is_err(), "暂存总量不得超过 256 项");
    assert_eq!(editor.staged_text(), "", "超限拒绝必须原子");

    let maximum = overflow.lines().take(256).collect::<Vec<_>>().join("\n");
    assert_eq!(editor.stage(&maximum).expect("256 项应允许"), 256);
    let before = editor.staged_text();
    assert!(
        editor.stage("s1 = 999\ntail = NaN").is_err(),
        "整批输入校验失败"
    );
    assert_eq!(editor.staged_text(), before, "非法输入不得改动已有暂存");
    assert_eq!(editor.stage("s1 = 77").expect("更新不计入新项"), 256);
    assert!(
        editor.stage("tail = 1000").is_err(),
        "既有 256 项时不得再新增"
    );
    assert_eq!(editor.staged_text().lines().count(), 256);
}

#[tokio::test]
async fn release_commit_and_unknown_result_clear_staged_changes() {
    let harness = start(state_with(&[("a", vec![1.0, 2.0])])).await;
    let mut editor = acquired(&harness).await;
    call(&mut editor, Action::Read("a".to_owned()))
        .await
        .expect("读取");
    editor.stage("a = 3 4").expect("暂存");
    call(&mut editor, Action::Release).await.expect("释放写权");
    assert_eq!(editor.staged_text(), "");
    assert!(editor.draft("a").is_none());

    call(&mut editor, Action::Acquire)
        .await
        .expect("重新申请写权");
    call(&mut editor, Action::Read("a".to_owned()))
        .await
        .expect("重新读取");
    editor.stage("a = 5 6").expect("重新暂存");
    let staged = editor.staged_text();
    call(&mut editor, Action::Commit(staged))
        .await
        .expect("提交应走既有预检与批次入口");
    assert_eq!(editor.staged_text(), "");
    assert_eq!(harness.mock.snapshot().batches.len(), 1);

    harness.mock.set_write_fail(true);
    call(&mut editor, Action::Read("a".to_owned()))
        .await
        .expect("未知结果前读取");
    editor.stage("a = 7 8").expect("未知结果前暂存");
    let staged = editor.staged_text();
    let error = call(&mut editor, Action::Commit(staged))
        .await
        .expect_err("写入应答丢失必须报错");
    assert!(error.contains("结果未知"), "{error}");
    assert_eq!(editor.staged_text(), "");
    assert_eq!(harness.mock.snapshot().batches.len(), 2);
}
