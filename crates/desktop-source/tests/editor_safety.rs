//! 标定编辑器安全边界：失败保留、输入校验、超长预览摘要、批量填充防绕过与未知写入结果。
#![allow(clippy::expect_used)]

use openape_desktop_source::editor::{Action, CalibrationMetadata, Editor};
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
use tonic::{Request, Response, Status, metadata::MetadataValue, transport::Server};

const TOKEN: &str = "editor-safety-token";

#[derive(Clone, Default)]
struct State {
    responses: HashMap<String, p::CalibrationValues>,
    metadata: HashMap<String, CalibrationMetadata>,
    read_fail_on: Option<String>,
    write_fail: bool,
    batch_rejected: bool,
    lease_expired: bool,
    calls: Vec<String>,
    prepares: Vec<String>,
    prepared: Vec<p::CalibrationValues>,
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

    fn set_read_fail_on(&self, symbol: Option<&str>) {
        self.state.lock().expect("模拟状态锁").read_fail_on = symbol.map(str::to_owned);
    }

    fn expire_lease(&self) {
        self.state.lock().expect("模拟状态锁").lease_expired = true;
    }
}

#[tonic::async_trait]
impl WriteLease for Mock {
    async fn acquire(
        &self,
        _: Request<p::ActorRequest>,
    ) -> Result<Response<p::LeaseGrant>, Status> {
        let mut state = self.state.lock().expect("模拟状态锁");
        state.lease_expired = false;
        state.calls.push("acquire".to_owned());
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
        self.state
            .lock()
            .expect("模拟状态锁")
            .calls
            .push("release".to_owned());
        Ok(Response::new(p::Empty {}))
    }

    async fn get_holder(&self, _: Request<p::Empty>) -> Result<Response<p::LeaseHolder>, Status> {
        Ok(Response::new(p::LeaseHolder::default()))
    }
}

#[tonic::async_trait]
impl Catalog for Mock {
    async fn list_measurements(
        &self,
        _: Request<p::Empty>,
    ) -> Result<Response<p::ProjectItems>, Status> {
        Ok(Response::new(p::ProjectItems::default()))
    }

    async fn list_characteristics(
        &self,
        _: Request<p::Empty>,
    ) -> Result<Response<p::ProjectItems>, Status> {
        Ok(Response::new(p::ProjectItems::default()))
    }
}

#[tonic::async_trait]
impl CalibrationView for Mock {
    async fn read_values(
        &self,
        request: Request<p::CalibrationSymbol>,
    ) -> Result<Response<p::CalibrationValues>, Status> {
        let symbol = request.into_inner().symbol;
        let mut state = self.state.lock().expect("模拟状态锁");
        state.calls.push(format!("read:{symbol}"));
        if state.lease_expired {
            return Err(lease_expired_status());
        }
        if state.read_fail_on.as_deref() == Some(symbol.as_str()) {
            return Err(Status::unavailable("injected read failure"));
        }
        let values = state
            .responses
            .get(&symbol)
            .cloned()
            .ok_or_else(|| Status::invalid_argument("unknown symbol"))?;
        let metadata = state.metadata.get(&symbol).cloned().unwrap_or_default();
        drop(state);
        Ok(calibration_response(values, &metadata))
    }

    async fn prepare(
        &self,
        request: Request<p::CalibrationValues>,
    ) -> Result<Response<p::WriteRequest>, Status> {
        let input = request.into_inner();
        let mut state = self.state.lock().expect("模拟状态锁");
        state.calls.push(format!("prepare:{}", input.symbol));
        if state.lease_expired {
            return Err(lease_expired_status());
        }
        state.prepares.push(input.symbol.clone());
        state.prepared.push(input.clone());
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
        let reference = request
            .metadata()
            .get(p::CORRELATION_HEADER)
            .expect("核查码")
            .to_str()
            .expect("文本")
            .to_owned();
        let batch = request.into_inner();
        let mut state = self.state.lock().expect("模拟状态锁");
        state.calls.push("write_batch".to_owned());
        if state.lease_expired {
            return Err(lease_expired_status());
        }
        state.batches.push(batch);
        if state.batch_rejected {
            return Err(preflight_rejected_status());
        }
        if state.write_fail {
            return Err(Status::unavailable(format!("response lost {reference}")));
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
    editor
}

fn values(symbol: &str, values: Vec<f64>) -> p::CalibrationValues {
    p::CalibrationValues {
        symbol: symbol.to_owned(),
        shape: vec![u32::try_from(values.len()).unwrap_or(u32::MAX)],
        values,
    }
}

fn calibration_response(
    values: p::CalibrationValues,
    metadata: &CalibrationMetadata,
) -> Response<p::CalibrationValues> {
    let mut response = Response::new(values);
    if metadata.ascii() {
        response
            .metadata_mut()
            .insert("x-openape-ascii", MetadataValue::from_static("1"));
    }
    let (min, max) = metadata.bounds();
    if let Some(min) = min {
        response.metadata_mut().insert(
            "x-openape-min",
            MetadataValue::try_from(min.to_string()).expect("最小量程元数据"),
        );
    }
    if let Some(max) = max {
        response.metadata_mut().insert(
            "x-openape-max",
            MetadataValue::try_from(max.to_string()).expect("最大量程元数据"),
        );
    }
    response
}

fn lease_expired_status() -> Status {
    let mut status = Status::permission_denied("写权已过期");
    status.metadata_mut().insert(
        "x-openape-reason",
        MetadataValue::from_static("lease_expired"),
    );
    status
}

fn preflight_rejected_status() -> Status {
    let diagnostic = openape_diag::Diagnostic::new(
        openape_diag::FaultCode::from_const(openape_diag::Domain::Session, 33),
        openape_diag::Severity::Error,
        "批次须包含 1 至 256 项",
    )
    .with_execution(openape_diag::ExecutionState::Rejected)
    .with_recovery(openape_diag::RecoveryState::NotRequired)
    .with_retry(openape_diag::RetryCondition::after_condition(
        "修正批次请求后重新提交",
    ));
    let mut status = Status::invalid_argument(diagnostic.message());
    let encoded = openape_diag::encode_diagnostic(&diagnostic);
    for (key, value) in encoded.headers() {
        status
            .metadata_mut()
            .insert(key, MetadataValue::try_from(value).expect("诊断摘要头"));
    }
    if let Some(payload) = encoded.payload() {
        status.metadata_mut().insert_bin(
            openape_diag::DIAGNOSTIC_PAYLOAD_HEADER,
            MetadataValue::from_bytes(payload),
        );
    }
    status
}

fn base_state() -> State {
    State {
        responses: HashMap::from([
            ("old".to_owned(), values("old", vec![1.0, 2.0])),
            ("second".to_owned(), values("second", vec![3.0, 4.0])),
        ]),
        ..Default::default()
    }
}

#[tokio::test]
async fn read_failure_preserves_existing_drafts_and_rejects_bad_responses() {
    let mut state = base_state();
    let harness = start(state.clone()).await;
    let mut editor = acquired(&harness).await;

    call(&mut editor, Action::Read("old".to_owned()))
        .await
        .expect("首次读取应成功");
    let (shape, original) = editor.draft("old").expect("原草稿");
    assert_eq!(shape, [2]);
    assert_eq!(original, [1.0, 2.0]);

    harness.mock.set_read_fail_on(Some("old"));
    assert!(
        call(&mut editor, Action::Read("second old".to_owned()))
            .await
            .is_err()
    );
    assert!(editor.draft("second").is_none(), "失败读取不得写入半批草稿");
    let (shape, original) = editor.draft("old").expect("中途失败不得丢失原草稿");
    assert_eq!(shape, [2]);
    assert_eq!(original, [1.0, 2.0]);

    harness.mock.set_read_fail_on(None);
    state
        .responses
        .insert("bad".to_owned(), values("bad", vec![1.0, f64::NAN]));
    let harness = start(state).await;
    let mut editor = acquired(&harness).await;
    call(&mut editor, Action::Read("old".to_owned()))
        .await
        .expect("读取原值应成功");
    assert!(
        call(&mut editor, Action::Read("bad".to_owned()))
            .await
            .is_err()
    );
    assert!(editor.draft("bad").is_none());
    assert!(editor.draft("old").is_some());

    assert!(
        call(&mut editor, Action::Read("old old".to_owned()))
            .await
            .is_err()
    );
    assert!(editor.draft("old").is_some());
}

#[tokio::test]
async fn commit_excludes_unchanged_and_rejects_duplicates_and_nonfinite() {
    let harness = start(base_state()).await;
    let mut editor = acquired(&harness).await;
    call(&mut editor, Action::Read("old second".to_owned()))
        .await
        .expect("读取应成功");

    assert_eq!(
        editor
            .preview("old = 1 2\nsecond = 3 5")
            .expect("仅展示变化项"),
        "second = 3 5"
    );
    assert!(editor.preview("old = 1 2").is_err());
    assert!(editor.preview("old = 1 2\nold = 1 2").is_err());
    for input in [
        "old = NaN 2",
        "old = inf 2",
        "old = -inf 2",
        "old = Infinity 2",
    ] {
        assert!(editor.preview(input).is_err(), "非有限值应拒绝: {input}");
        assert!(
            call(&mut editor, Action::Commit(input.to_owned()))
                .await
                .is_err()
        );
    }
    assert!(
        call(
            &mut editor,
            Action::Commit("old = 1 2\nold = 5 6".to_owned())
        )
        .await
        .is_err()
    );

    let observed = harness.mock.snapshot();
    assert!(observed.prepares.is_empty());
    assert!(observed.batches.is_empty());

    call(
        &mut editor,
        Action::Commit("old = 1 2\nsecond = 3 5".to_owned()),
    )
    .await
    .expect("有效变更应提交");
    let observed = harness.mock.snapshot();
    assert_eq!(observed.prepares, vec!["second".to_owned()]);
    assert_eq!(observed.batches.len(), 1);
    assert_eq!(observed.batches[0].writes.len(), 1);
}

#[tokio::test]
async fn oversized_map_uses_diff_summary_and_still_commits_full_draft() {
    let mut state = base_state();
    state.responses.insert(
        "map64".to_owned(),
        p::CalibrationValues {
            symbol: "map64".to_owned(),
            shape: vec![64, 64],
            values: vec![1.25; 4096],
        },
    );
    let harness = start(state).await;
    let mut editor = acquired(&harness).await;

    call(&mut editor, Action::Read("map64".to_owned()))
        .await
        .expect("读取应成功");
    let input = format!("map64 = {}", vec!["12.5"; 4096].join(" "));
    assert!(input.len() > 16 * 1024);
    let summary = editor.preview(&input).expect("超长 Map 应改用逐项差分摘要");
    assert!(summary.contains("逐项差分摘要"), "{summary}");
    assert!(summary.contains("map64：总数 4096，修改 4096"), "{summary}");
    assert!(summary.contains("首变 #1: 1.25 -> 12.5"), "{summary}");
    assert!(summary.contains("尾变 #4096: 1.25 -> 12.5"), "{summary}");
    assert!(summary.contains("省略 4094 个中间变化"), "{summary}");
    assert!(summary.len() < input.len());

    let (shape, original) = editor.draft("map64").expect("摘要不得改动完整草稿");
    assert_eq!(shape, [64, 64]);
    assert_eq!(original.len(), 4096);
    assert!(original.iter().all(|value| *value == 1.25));
    let observed = harness.mock.snapshot();
    assert!(observed.prepares.is_empty());
    assert!(observed.batches.is_empty());

    call(&mut editor, Action::Commit(input))
        .await
        .expect("完整 Map 草稿仍应提交");
    let observed = harness.mock.snapshot();
    assert_eq!(observed.prepares, vec!["map64".to_owned()]);
    assert_eq!(observed.prepared.len(), 1);
    assert_eq!(observed.prepared[0].shape.as_slice(), [64, 64]);
    assert_eq!(observed.prepared[0].values.len(), 4096);
    assert!(
        observed.prepared[0]
            .values
            .iter()
            .all(|value| *value == 12.5)
    );
    assert_eq!(observed.batches.len(), 1);
    assert_eq!(observed.batches[0].writes.len(), 1);
}

#[tokio::test]
async fn normal_confirmation_keeps_exact_preview_and_sends_full_draft() {
    let harness = start(base_state()).await;
    let mut editor = acquired(&harness).await;
    call(&mut editor, Action::Read("old".to_owned()))
        .await
        .expect("读取应成功");

    let input = "old = 5 6";
    assert_eq!(editor.preview(input).expect("普通预览"), input);
    let (_, original) = editor.draft("old").expect("确认前草稿仍为原值");
    assert_eq!(original, [1.0, 2.0]);
    assert!(harness.mock.snapshot().prepares.is_empty());

    call(&mut editor, Action::Commit(input.to_owned()))
        .await
        .expect("确认后应发送完整草稿");
    let observed = harness.mock.snapshot();
    assert_eq!(observed.prepares, vec!["old".to_owned()]);
    assert_eq!(observed.prepared.len(), 1);
    assert_eq!(observed.prepared[0].shape.as_slice(), [2]);
    assert_eq!(observed.prepared[0].values.as_slice(), [5.0, 6.0]);
    assert_eq!(observed.batches.len(), 1);
}

#[tokio::test]
async fn unknown_write_result_clears_drafts_and_prevents_direct_retry() {
    let mut state = base_state();
    state.write_fail = true;
    let harness = start(state).await;
    let mut editor = acquired(&harness).await;
    call(&mut editor, Action::Read("old".to_owned()))
        .await
        .expect("读取应成功");

    let error = call(&mut editor, Action::Commit("old = 5 6".to_owned()))
        .await
        .expect_err("应答丢失必须报错");
    assert!(error.contains("结果未知"), "{error}");
    let reference = error
        .split_once("核查码：")
        .expect("可按码核对")
        .1
        .split('。')
        .next()
        .expect("核查码");
    assert!(
        !reference.is_empty() && error.contains(&format!("response lost {reference}")),
        "{error}"
    );
    assert!(error.contains("禁止直接重试"), "{error}");
    assert!(editor.draft("old").is_none(), "未知结果不得复用旧草稿");

    let observed = harness.mock.snapshot();
    assert_eq!(observed.prepares, vec!["old".to_owned()]);
    assert_eq!(observed.batches.len(), 1);
    let calls = observed.calls.len();

    assert!(
        call(&mut editor, Action::Commit("old = 5 6".to_owned()))
            .await
            .is_err()
    );
    let observed = harness.mock.snapshot();
    assert_eq!(observed.calls.len(), calls);
    assert_eq!(observed.batches.len(), 1);
}

#[tokio::test]
async fn structured_preflight_rejection_preserves_drafts_without_unknown_result() {
    let mut state = base_state();
    state.batch_rejected = true;
    let harness = start(state).await;
    let mut editor = acquired(&harness).await;
    call(&mut editor, Action::Read("old".to_owned()))
        .await
        .expect("读取应成功");
    assert_eq!(editor.stage("old = 5 6").expect("暂存应成功"), 1);

    let error = call(&mut editor, Action::Commit("old = 5 6".to_owned()))
        .await
        .expect_err("写前拒绝应返回错误");
    assert!(error.contains("批量写入被拒绝"), "{error}");
    assert!(error.contains("本地草稿已保留"), "{error}");
    assert!(error.contains("[4033]"), "{error}");
    assert!(error.contains("批次须包含 1 至 256 项"), "{error}");
    assert!(!error.contains("结果未知"), "{error}");

    assert_eq!(editor.draft("old").expect("拒绝应保留基线").1, [1.0, 2.0]);
    assert_eq!(editor.staged_text(), "old = 5 6");
    assert_eq!(editor.staged_values("old"), Some(&[5.0, 6.0][..]));
    assert_eq!(harness.mock.snapshot().batches.len(), 1);
}

#[tokio::test]
async fn advanced_batch_fill_cannot_bypass_lease_range_or_exact_confirmation() {
    let mut state = base_state();
    state
        .responses
        .insert("gain".to_owned(), values("gain", vec![1.0, 2.0, 3.0]));
    state.metadata.insert(
        "gain".to_owned(),
        CalibrationMetadata::new(false, None, Some(-10.0), Some(10.0)),
    );
    state
        .responses
        .insert("label".to_owned(), values("label", vec![0.0; 4]));
    state.metadata.insert(
        "label".to_owned(),
        CalibrationMetadata::new(true, None, Some(0.0), Some(255.0)),
    );
    state.responses.insert(
        "untouched".to_owned(),
        values("untouched", vec![11.0, 12.0]),
    );
    let harness = start(state).await;

    // 高级批量填充最终展开为统一编辑文本：多符号、多格重复值，以及 ASCII 填充。
    let batch_fill = "old = 7 7\nsecond = 7 7\ngain = 9 9 9\nlabel = 79 80 69 78";
    let invalid_range = "old = 7 7\ngain = 9 11 9\nsecond = 7 7";
    let invalid_ascii = "old = 7 7\nlabel = 79 80 0 69";

    let mut unleased = Editor::new(harness.port);
    for action in [
        Action::Read("old second gain label".to_owned()),
        Action::Commit(batch_fill.to_owned()),
    ] {
        let error = call(&mut unleased, action)
            .await
            .expect_err("未持有写权不得读取或提交高级批量填充");
        assert!(error.contains("尚未持有写权"), "{error}");
    }
    let observed = harness.mock.snapshot();
    assert!(observed.calls.is_empty(), "未持有写权不得触发设备 RPC");
    assert!(observed.prepares.is_empty());
    assert!(observed.batches.is_empty());

    let mut editor = acquired(&harness).await;
    call(
        &mut editor,
        Action::Read("old second gain label untouched".to_owned()),
    )
    .await
    .expect("读取高级批量填充目标应成功");
    let calls_after_read = harness.mock.snapshot().calls.len();

    for (input, expected) in [(invalid_range, "超出量程"), (invalid_ascii, "尾零之后")] {
        let preview_error = editor.preview(input).expect_err("预览应拒绝非法填充");
        assert!(preview_error.contains(expected), "{preview_error}");
        let stage_error = editor.stage(input).expect_err("暂存应拒绝非法填充");
        assert!(stage_error.contains(expected), "{stage_error}");
        let commit_error = call(&mut editor, Action::Commit(input.to_owned()))
            .await
            .expect_err("提交应拒绝非法填充");
        assert!(commit_error.contains(expected), "{commit_error}");
        assert_eq!(editor.staged_text(), "", "非法填充不得部分暂存");
    }
    let observed = harness.mock.snapshot();
    assert_eq!(
        observed.calls.len(),
        calls_after_read,
        "本地量程或编码校验失败不得触发 RPC"
    );
    assert!(observed.prepares.is_empty());
    assert!(observed.batches.is_empty());

    assert_eq!(editor.stage(batch_fill).expect("合法高级批量填充应暂存"), 4);
    let staged = editor.staged_text();
    assert_eq!(staged, batch_fill, "暂存应保留完整批量填充内容");
    assert_eq!(editor.preview(&staged).expect("确认前预览"), staged);

    for tampered in [
        "old = 7 7\nsecond = 7 7\ngain = 9 9 9",
        "old = 7 7\nsecond = 7 8\ngain = 9 9 9\nlabel = 79 80 69 78",
        "second = 7 7\nold = 7 7\ngain = 9 9 9\nlabel = 79 80 69 78",
    ] {
        let error = call(&mut editor, Action::Commit(tampered.to_owned()))
            .await
            .expect_err("确认内容必须与完整暂存批次一致");
        assert!(error.contains("暂存批次不一致"), "{error}");
    }
    assert_eq!(editor.staged_text(), staged, "错误确认不得改动暂存批次");
    let observed = harness.mock.snapshot();
    assert_eq!(
        observed.calls.len(),
        calls_after_read,
        "未确认的篡改内容不得触发 RPC"
    );
    assert!(observed.prepares.is_empty());
    assert!(observed.batches.is_empty());

    harness.mock.expire_lease();
    let error = call(&mut editor, Action::Commit(staged.clone()))
        .await
        .expect_err("写权过期不得提交高级批量填充");
    assert!(error.contains("写权已过期"), "{error}");
    assert!(error.contains("本地草稿已保留"), "{error}");
    let observed = harness.mock.snapshot();
    assert!(observed.prepares.is_empty(), "过期批次不得进入预检");
    assert!(observed.batches.is_empty(), "过期批次不得下发写入");
    assert_eq!(editor.staged_text(), staged, "过期不得丢弃暂存批次");
    assert_eq!(
        editor.draft("untouched").expect("未选目标保持原草稿").1,
        [11.0, 12.0]
    );

    call(&mut editor, Action::Acquire)
        .await
        .expect("重新申请写权应成功");
    assert_eq!(editor.staged_text(), staged, "重新申请写权应保留批量填充");
    call(&mut editor, Action::Commit(staged))
        .await
        .expect("按完整暂存批次确认后应写入");
    let observed = harness.mock.snapshot();
    assert_eq!(
        observed.prepares,
        vec![
            "old".to_owned(),
            "second".to_owned(),
            "gain".to_owned(),
            "label".to_owned(),
        ],
        "只预检批量填充目标，未选中的 untouched 不得写入"
    );
    assert_eq!(observed.prepared.len(), 4);
    assert_eq!(observed.prepared[0].values.as_slice(), [7.0, 7.0]);
    assert_eq!(observed.prepared[1].values.as_slice(), [7.0, 7.0]);
    assert_eq!(observed.prepared[2].values.as_slice(), [9.0, 9.0, 9.0]);
    assert_eq!(
        observed.prepared[3].values.as_slice(),
        [79.0, 80.0, 69.0, 78.0]
    );
    assert_eq!(observed.batches.len(), 1);
    assert_eq!(observed.batches[0].writes.len(), 4);
    assert_eq!(
        observed.batches[0]
            .writes
            .iter()
            .map(|write| write.symbol.as_str())
            .collect::<Vec<_>>(),
        vec!["old", "second", "gain", "label"]
    );
    assert_eq!(
        observed
            .calls
            .iter()
            .filter(|call| call.as_str() == "write_batch")
            .count(),
        1,
        "确认后只应发一次批量写入"
    );
    assert_eq!(editor.staged_text(), "");
    assert!(
        editor.draft("untouched").is_none(),
        "提交完成应清理全部草稿"
    );
}
