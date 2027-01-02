//! 标定窗只传工程符号和物理值。准备阶段不写设备，提交仍由 WriteBatch 独占执行。
use crate::service::{OpenApeService, spaced_hex, to_status};
use openape_cal_core::{ElemType, Role, Symbol, Variable, value};
use openape_proto as p;
use tonic::{Request, Response, Status, metadata::MetadataValue};

const MAX_DIMS: usize = 5;
const RAW_HEX_LIMIT: usize = 128;

fn target(
    project: Option<&openape_assembly::LoadedVariables>,
    name: &str,
) -> Result<Variable, Status> {
    let symbol = Symbol::new(name).ok_or_else(|| Status::invalid_argument("无效符号"))?;
    let project = project
        .filter(|p| p.valid)
        .ok_or_else(|| Status::failed_precondition("请先装载有效工程"))?;
    let var = project
        .a2l_tree
        .as_ref()
        .and_then(|t| t.get(&symbol))
        .filter(|v| v.role() == Some(Role::Characteristic))
        .ok_or_else(|| Status::invalid_argument(format!("{name} 不是 A2L 标定量")))?;
    let entry = project
        .tree
        .as_ref()
        .and_then(|t| t.get(&symbol))
        .ok_or_else(|| Status::invalid_argument("主工程缺少标定量"))?;
    crate::service::compatible_target(entry, var)?;
    if var.byte_len().is_none()
        || var.dims().len() > MAX_DIMS
        || matches!(var.elem(), ElemType::U64 | ElemType::I64)
    {
        return Err(Status::failed_precondition(format!(
            "{name} 布局不一致或无法无损编辑"
        )));
    }
    Ok(var.clone())
}

fn physical(var: &Variable, bytes: &[u8]) -> Result<f64, Status> {
    value::to_physical(bytes, var.elem(), var.byte_order(), var.semantics())
        .filter(|x| x.is_finite())
        .ok_or_else(|| Status::invalid_argument("物理值无效"))
}

fn validate_ascii_bytes(bytes: &[u8]) -> Result<(), String> {
    let mut zero_at = None;
    for (index, &byte) in bytes.iter().enumerate() {
        let position = index + 1;
        if byte == 0 {
            zero_at.get_or_insert(position);
            continue;
        }
        if let Some(zero) = zero_at {
            return Err(format!(
                "ASCII 第 {zero} 字节为空字节，但第 {position} 字节仍为 0x{byte:02x}（只允许尾部零填充）"
            ));
        }
        if !(0x20..=0x7e).contains(&byte) {
            return Err(format!(
                "ASCII 第 {position} 字节 0x{byte:02x} 不是可打印 ASCII 字节"
            ));
        }
    }
    Ok(())
}

fn prepare(var: &Variable, input: p::CalibrationValues) -> Result<p::WriteRequest, Status> {
    if input.shape != var.dims() || input.values.len() as u64 != var.elem_count() {
        return Err(Status::invalid_argument("形状或元素数量已改变，请重新读取"));
    }
    let symbol = input.symbol;
    let mut data = Vec::new();
    for (index, x) in input.values.into_iter().enumerate() {
        let invalid =
            || Status::invalid_argument(format!("{} 第 {} 个值越界或无法表示", symbol, index + 1));
        if !x.is_finite() || var.semantics().range().is_some_and(|r| !r.contains(x)) {
            return Err(invalid());
        }
        let bytes = value::from_physical(x, var.elem(), var.byte_order(), var.semantics())
            .ok_or_else(invalid)?;
        let decoded = physical(var, &bytes)?;
        if var
            .semantics()
            .range()
            .is_some_and(|r| !r.contains(decoded))
            || (!matches!(var.elem(), ElemType::F32 | ElemType::F64)
                && (decoded - x).abs() > 4.0 * f64::EPSILON * x.abs().max(1.0))
        {
            return Err(invalid());
        }
        data.extend(bytes);
    }
    if var.semantics().is_ascii()
        && let Err(reason) = validate_ascii_bytes(&data)
    {
        return Err(Status::invalid_argument(format!("{symbol} {reason}")));
    }
    Ok(p::WriteRequest {
        symbol,
        address: var.address().to_string(),
        len: data.len() as u32,
        data_hex: spaced_hex(&data),
        ..Default::default()
    })
}

fn insert_metadata(
    response: &mut Response<p::CalibrationValues>,
    key: &'static str,
    value: String,
) -> Result<(), Status> {
    let value = MetadataValue::try_from(value)
        .map_err(|_| Status::internal(format!("元数据 {key} 不是合法 ASCII")))?;
    response.metadata_mut().insert(key, value);
    Ok(())
}

fn attach_read_metadata(
    response: &mut Response<p::CalibrationValues>,
    var: &Variable,
    data: &[u8],
) -> Result<(), Status> {
    if var.semantics().is_ascii() {
        response
            .metadata_mut()
            .insert("x-openape-ascii", MetadataValue::from_static("1"));
    }
    if let Some(unit) = var.semantics().unit() {
        let unit = unit.as_str();
        if unit.len() > 256 || unit.chars().any(char::is_control) {
            return Err(Status::invalid_argument("标定单位过长或含控制字符"));
        }
        response.metadata_mut().insert_bin(
            "x-openape-unit-bin",
            MetadataValue::from_bytes(unit.as_bytes()),
        );
    }
    if data.len() <= RAW_HEX_LIMIT {
        insert_metadata(response, "x-openape-raw-hex", spaced_hex(data))?;
    }
    if let Some(range) = var.semantics().range() {
        insert_metadata(response, "x-openape-min", range.min().to_string())?;
        insert_metadata(response, "x-openape-max", range.max().to_string())?;
    }
    Ok(())
}

fn read_response(
    var: &Variable,
    symbol: String,
    data: &[u8],
) -> Result<Response<p::CalibrationValues>, Status> {
    let expected = var
        .byte_len()
        .ok_or_else(|| Status::invalid_argument("标定量过长"))?;
    if data.len() != usize::from(expected.get()) {
        return Err(Status::data_loss("标定量读回长度不符"));
    }
    if var.semantics().is_ascii()
        && let Err(reason) = validate_ascii_bytes(data)
    {
        return Err(Status::invalid_argument(format!("{symbol} {reason}")));
    }
    let values = data
        .chunks_exact(usize::from(var.elem().width().get()))
        .map(|bytes| physical(var, bytes))
        .collect::<Result<_, _>>()?;
    let mut response = Response::new(p::CalibrationValues {
        symbol,
        shape: var.dims().to_vec(),
        values,
    });
    attach_read_metadata(&mut response, var, data)?;
    Ok(response)
}

fn requests_binding(headers: &tonic::metadata::MetadataMap) -> Result<bool, Status> {
    let all = headers.get_all("x-openape-original-v1");
    let mut values = all.iter();
    match values.next() {
        None => Ok(false),
        Some(value) if value.as_bytes() == b"1" && values.next().is_none() => Ok(true),
        Some(_) => Err(Status::invalid_argument("原值绑定请求头无效或重复")),
    }
}

#[tonic::async_trait]
impl p::calibration_view_server::CalibrationView for OpenApeService {
    async fn read_values(
        &self,
        request: Request<p::CalibrationSymbol>,
    ) -> Result<Response<p::CalibrationValues>, Status> {
        let token = crate::lease::token(&request)?;
        let bound = requests_binding(request.metadata())?;
        let symbol = request.into_inner().symbol;
        // 与核对式批写保持相同锁序，避免把新代次配给旧读回。
        let binding = if bound {
            let config = self.state.config.read().await;
            let revision = self.state.config_tx.lock().await.gate.revision().get();
            Some((config, revision))
        } else {
            None
        };
        let link = self.state.link().await;
        let project = self.state.project.read().await;
        let var = target(project.as_ref(), &symbol)?;
        let len = var
            .byte_len()
            .ok_or_else(|| Status::invalid_argument("标定量过长"))?;
        let mut guard = link.exclusive().await?;
        self.state.interaction.check()?;
        let _lease = self.authorize(token).await?;
        let data = guard.read(var.address(), len).await.map_err(to_status)?;
        let mut reply = read_response(&var, symbol, &data)?;
        if let Some((_, revision)) = &binding
            && data.len() <= 32
            && let Some(context) = self.state.write_context()
        {
            let stamp = serde_json::to_string(&(
                self.state.instance().to_string(),
                revision,
                link.events().metadata().epoch().get(),
                crate::service::mode_label(context.mode()),
            ))
            .map_err(|_| Status::internal("无法生成原值绑定"))?;
            insert_metadata(&mut reply, "x-openape-original-v1", stamp)?;
        }
        Ok(reply)
    }

    async fn prepare(
        &self,
        request: Request<p::CalibrationValues>,
    ) -> Result<Response<p::WriteRequest>, Status> {
        let token = crate::lease::token(&request)?;
        let input = request.into_inner();
        let project = self.state.project.read().await;
        let _lease = self.authorize(token).await?;
        let var = target(project.as_ref(), &input.symbol)?;
        prepare(&var, input).map(Response::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openape_cal_core::{Address, Range, Scale, Semantics, VariableTree};
    use openape_proto::calibration_view_server::CalibrationView as _;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    struct CountedBus {
        sent: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl openape_bus::Bus for CountedBus {
        fn backend(&self) -> &'static str {
            "test"
        }

        fn channel(&self) -> &str {
            "test0"
        }

        fn capabilities(&self) -> openape_bus::BusCapabilities {
            openape_bus::BusCapabilities::CLASSIC_SOFT_TIMESTAMP
        }

        async fn send(&self, _frame: openape_bus::CanFrame) -> Result<(), openape_bus::BusError> {
            self.sent.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        async fn recv(
            &self,
            timeout: std::time::Duration,
        ) -> Result<openape_bus::CanFrame, openape_bus::BusError> {
            tokio::time::sleep(timeout).await;
            Err(openape_bus::BusError::Timeout {
                waited_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
            })
        }
    }

    fn metadata<'a>(response: &'a Response<p::CalibrationValues>, key: &str) -> Option<&'a str> {
        response
            .metadata()
            .get(key)
            .and_then(|value| value.to_str().ok())
    }

    #[test]
    fn editor_requires_consistent_project_entries_and_safe_shapes() {
        assert!(target(None, "").is_err());
        assert!(target(None, "kp").is_err());
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/a2l/elf-export-golden.a2l");
        let mut project = openape_assembly::load_variables(None, Some(&path)).expect("工程");
        assert!(project.valid);
        project.tree = None;
        assert!(target(Some(&project), "cal_kp").is_err());
        let variable = |elem| {
            Variable::new(Symbol::new("kp").expect("符号"), Address::new(4), elem)
                .with_role(Role::Characteristic)
        };
        let tree = |v| Some(VariableTree::new(vec![v]).expect("变量"));
        let install = |project: &mut openape_assembly::LoadedVariables, v: Variable| {
            project.tree = tree(v.clone());
            project.a2l_tree = tree(v);
        };
        install(&mut project, variable(ElemType::U8));
        assert!(target(Some(&project), "kp").is_ok());
        for dims in [vec![1, 1, 1], vec![2, 2, 2, 2, 2]] {
            install(
                &mut project,
                variable(ElemType::U8).with_dims(dims).expect("一至五维"),
            );
            assert!(
                target(Some(&project), "kp").is_ok(),
                "最多五维都应可无损编辑"
            );
        }
        for bad in [
            variable(ElemType::U64),
            variable(ElemType::I64),
            variable(ElemType::U8)
                .with_dims(vec![2, 2, 2, 2, 2, 2])
                .expect("六维"),
            variable(ElemType::F32)
                .with_dims(vec![65536])
                .expect("长度超限"),
        ] {
            install(&mut project, bad);
            assert!(target(Some(&project), "kp").is_err());
        }
        project.tree = tree(variable(ElemType::U8));
        project.a2l_tree = tree(variable(ElemType::I8));
        assert!(target(Some(&project), "kp").is_err());
    }

    #[test]
    fn check_both_requested_and_encoded_values() {
        let input = |x| p::CalibrationValues {
            symbol: "gain".into(),
            shape: vec![],
            values: vec![x],
        };
        let base = Variable::new(
            Symbol::new("gain").expect("符号"),
            Address::new(4),
            ElemType::U8,
        );
        assert!(prepare(&base, input(256.)).is_err());
        let scaled = base.with_semantics(
            Semantics::none()
                .with_scale(Scale::Linear {
                    factor: 0.5,
                    offset: -1.0,
                })
                .with_range(Range::new(0., 10.).expect("范围")),
        );
        assert_eq!(prepare(&scaled, input(10.)).expect("端点").data_hex, "16");
        assert!(prepare(&scaled, input(10.01)).is_err());
        assert!(prepare(&scaled, input(2.25)).is_err());
        let float = Variable::new(
            Symbol::new("gain").expect("符号"),
            Address::new(4),
            ElemType::F32,
        );
        assert!(physical(&float, &f32::NAN.to_be_bytes()).is_err());
        assert!(physical(&float, &f32::INFINITY.to_be_bytes()).is_err());
        assert!(prepare(&float, input(f64::MAX)).is_err());
    }

    #[test]
    fn ascii_bytes_allow_printable_text_and_only_trailing_padding() {
        for valid in [
            &b"OPENAPE-CAL-001\0"[..],
            &b"ABC"[..],
            &b" ~"[..],
            &[0u8; 4][..],
        ] {
            assert!(
                validate_ascii_bytes(valid).is_ok(),
                "应接受合法 ASCII：{valid:02x?}"
            );
        }
        for invalid in [
            &b"AB\0C"[..],
            &[0u8, b'A'][..],
            &[0x1fu8][..],
            &[0x7fu8][..],
            &[0x80u8][..],
        ] {
            let reason = validate_ascii_bytes(invalid).expect_err("应拒绝非法 ASCII");
            assert!(reason.contains("ASCII"), "{reason}");
        }
    }

    #[test]
    fn ascii_read_and_prepare_validate_and_expose_metadata() {
        let range = Range::new(0., 255.).expect("范围");
        let raw = b"OPENAPE-CAL-001\0";
        let ascii = Variable::new(
            Symbol::new("label").expect("符号"),
            Address::new(4),
            ElemType::U8,
        )
        .with_dims(vec![raw.len() as u32])
        .expect("一维")
        .with_role(Role::Characteristic)
        .with_semantics(Semantics::none().with_ascii().with_range(range));

        let response = read_response(&ascii, "label".into(), raw).expect("ASCII 可读");
        assert_eq!(response.get_ref().shape, vec![16]);
        assert_eq!(
            response.get_ref().values,
            raw.iter().copied().map(f64::from).collect::<Vec<_>>()
        );
        assert_eq!(metadata(&response, "x-openape-ascii"), Some("1"));
        let expected_hex = spaced_hex(raw);
        assert_eq!(
            metadata(&response, "x-openape-raw-hex"),
            Some(expected_hex.as_str())
        );
        assert_eq!(metadata(&response, "x-openape-min"), Some("0"));
        assert_eq!(metadata(&response, "x-openape-max"), Some("255"));

        let mut valid = raw.iter().copied().map(f64::from).collect::<Vec<_>>();
        valid[1] = f64::from(b'X');
        valid[2..].fill(0.0);
        let write = prepare(
            &ascii,
            p::CalibrationValues {
                symbol: "label".into(),
                shape: vec![16],
                values: valid,
            },
        )
        .expect("尾部零填充可写");
        let mut expected_written = *raw;
        expected_written[1] = b'X';
        expected_written[2..].fill(0);
        assert_eq!(write.len, 16);
        assert_eq!(write.data_hex, spaced_hex(&expected_written));

        let short = Variable::new(
            Symbol::new("label").expect("符号"),
            Address::new(4),
            ElemType::U8,
        )
        .with_dims(vec![3])
        .expect("一维")
        .with_role(Role::Characteristic)
        .with_semantics(Semantics::none().with_ascii());
        let input = |values: Vec<f64>| p::CalibrationValues {
            symbol: "label".into(),
            shape: vec![short.dims()[0]],
            values,
        };

        for valid in [&b"AB\0"[..], &[0u8; 3][..], &b" ~\0"[..]] {
            assert!(read_response(&short, "label".into(), valid).is_ok());
        }
        for invalid in [
            &[b'A', 0u8, b'B'][..],
            &[0u8, b'A', 0][..],
            &[0x1fu8, 0, 0][..],
            &[0x7fu8, 0, 0][..],
            &[0x80u8, 0, 0][..],
        ] {
            let err = read_response(&short, "label".into(), invalid).expect_err("非法 ASCII");
            assert_eq!(err.code(), tonic::Code::InvalidArgument);
            assert!(err.message().contains("ASCII"), "{}", err.message());
        }

        let write = prepare(&short, input(vec![f64::from(b'A'), f64::from(b'B'), 0.]))
            .expect("可打印字节加零填充可写");
        assert_eq!(write.data_hex, "41 42 00");
        let write = prepare(&short, input(vec![0., 0., 0.])).expect("全零填充可写");
        assert_eq!(write.data_hex, "00 00 00");
        for invalid in [
            vec![f64::from(b'A'), 0., f64::from(b'B')],
            vec![0., f64::from(b'A'), 0.],
            vec![31., 0., 0.],
            vec![127., 0., 0.],
            vec![128., 0., 0.],
            vec![256., 0., 0.],
            vec![-1., 0., 0.],
            vec![f64::from(b'A') + 0.5, 0., 0.],
        ] {
            let err = prepare(&short, input(invalid)).expect_err("非法 ASCII 应拒绝");
            assert_eq!(err.code(), tonic::Code::InvalidArgument);
        }
        let mut wrong_shape = input(vec![65.; 3]);
        wrong_shape.shape = vec![1, 3];
        assert!(prepare(&short, wrong_shape).is_err());
    }

    #[test]
    fn read_metadata_limits_raw_hex_and_only_emits_existing_range() {
        let variable = |dims: Vec<u32>, semantics: Semantics| {
            Variable::new(
                Symbol::new("value").expect("符号"),
                Address::new(4),
                ElemType::U8,
            )
            .with_dims(dims)
            .expect("维度")
            .with_role(Role::Characteristic)
            .with_semantics(semantics)
        };
        let plain = variable(vec![4], Semantics::none());
        let response = read_response(&plain, "plain".into(), &[1u8, 2, 3, 4]).expect("读取");
        assert!(response.metadata().get("x-openape-ascii").is_none());
        assert_eq!(
            metadata(&response, "x-openape-raw-hex"),
            Some("01 02 03 04")
        );
        assert!(response.metadata().get("x-openape-min").is_none());
        assert!(response.metadata().get("x-openape-max").is_none());

        assert!(response.metadata().get_bin("x-openape-unit-bin").is_none());
        let unit = openape_cal_core::Unit::new("°C").expect("单位");
        let boundary = variable(vec![128], Semantics::none().with_unit(unit));
        let bytes: Vec<u8> = vec![0x5a; 128];
        let response = read_response(&boundary, "boundary".into(), &bytes).expect("128 字节可读");
        assert_eq!(
            response
                .metadata()
                .get_bin("x-openape-unit-bin")
                .expect("单位")
                .to_bytes()
                .expect("字节")
                .as_ref(),
            "°C".as_bytes()
        );
        let expected = spaced_hex(&bytes);
        assert_eq!(
            metadata(&response, "x-openape-raw-hex"),
            Some(expected.as_str())
        );

        let large = variable(
            vec![129],
            Semantics::none().with_range(Range::new(-2.5, 10.).expect("范围")),
        );
        let data = vec![7u8; 129];
        let response = read_response(&large, "large".into(), &data).expect("129 字节可读");
        assert!(response.metadata().get("x-openape-raw-hex").is_none());
        assert_eq!(metadata(&response, "x-openape-min"), Some("-2.5"));
        assert_eq!(metadata(&response, "x-openape-max"), Some("10"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn read_values_rechecks_interaction_before_device_access() {
        let dir = std::env::temp_dir().join(format!(
            "openape-editor-blocked-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        std::fs::write(dir.join("takeover.pending"), b"{}").expect("登记待核查接管");

        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/a2l/elf-export-golden.a2l");
        let mut project = openape_assembly::load_variables(None, Some(&path)).expect("工程");
        let variable = Variable::new(
            Symbol::new("kp").expect("符号"),
            Address::new(4),
            ElemType::U8,
        )
        .with_role(Role::Characteristic);
        project.tree = Some(VariableTree::new(vec![variable.clone()]).expect("变量"));
        project.a2l_tree = Some(VariableTree::new(vec![variable]).expect("变量"));

        let sent = Arc::new(AtomicUsize::new(0));
        let session = openape_session::Session::open_with_bus(
            openape_session::SessionConfig::new("test0"),
            Arc::new(CountedBus { sent: sent.clone() }),
        )
        .expect("打开会话");
        let capture = session
            .start_capture(openape_xcp::DaqLayout::default())
            .expect("启动采集泵");
        let mut state = crate::service::AppState::with_capture(
            Arc::new(openape_diag::Metrics::new()),
            "test0".into(),
            session,
            capture,
            None,
        );
        state.interaction.bind(&dir);
        *state.project.get_mut() = Some(project);

        let token = {
            let mut book = state.leases.lock().await;
            book.acquire(
                openape_session::Actor::cli("editor-blocked").expect("署名"),
                std::time::Instant::now(),
            )
            .expect("写权租约")
            .token()
            .to_wire()
        };
        let state = Arc::new(state);
        let service = OpenApeService::new(state.clone());

        // 持有写权表，证明排队后的交互复核发生在授权与设备读取之前。
        let held_leases = state.leases.lock().await;
        let mut request = Request::new(p::CalibrationSymbol {
            symbol: "kp".into(),
        });
        request
            .metadata_mut()
            .insert("x-openape-lease", token.parse().expect("租约头"));
        for flags in [&["0"][..], &["1", "1"], &["1", "0"]] {
            let mut invalid = Request::new(request.get_ref().clone());
            *invalid.metadata_mut() = request.metadata().clone();
            for flag in flags {
                invalid
                    .metadata_mut()
                    .append("x-openape-original-v1", flag.parse().unwrap());
            }
            assert_eq!(
                service.read_values(invalid).await.unwrap_err().code(),
                tonic::Code::InvalidArgument
            );
        }
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            service.read_values(request),
        )
        .await
        .expect("接管待核查时不得卡在授权或设备操作");
        let status = match outcome {
            Ok(_) => panic!("接管待核查时不得读取设备"),
            Err(status) => status,
        };
        assert_eq!(status.code(), tonic::Code::FailedPrecondition);
        assert!(
            status.message().contains("人工接管待核查"),
            "{}",
            status.message()
        );
        assert_eq!(sent.load(Ordering::Relaxed), 0, "不得下发设备命令");

        drop(held_leases);
        drop(service);
        drop(state);
        std::fs::remove_dir_all(dir).expect("清理临时目录");
    }
}
