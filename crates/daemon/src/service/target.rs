//! 在设备独占前完成目标解析，物理量必须经过目标的换算与编码。
use super::*;

pub(super) struct RawValue(Vec<u8>);

impl RawValue {
    pub(super) fn bytes(&self) -> &[u8] {
        &self.0
    }
    pub(super) fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}
struct PhysicalValue(f64);

impl PhysicalValue {
    fn encode(self, target: &Variable) -> Result<RawValue, Status> {
        let value = self.0;
        let semantics = target.semantics();
        if !value.is_finite() || semantics.is_ascii() || target.elem_count() != 1 {
            return Err(Status::invalid_argument("物理值必须是有限的数值标量"));
        }
        let raw = openape_cal_core::value::from_physical(
            value,
            target.elem(),
            target.byte_order(),
            semantics,
        )
        .ok_or_else(|| {
            Status::invalid_argument(format!(
                "{value} 编不成 {} 的字节：超出类型范围或换算不可逆",
                target.symbol()
            ))
        })?;
        let encoded = openape_cal_core::value::to_physical(
            &raw,
            target.elem(),
            target.byte_order(),
            semantics,
        )
        .filter(|value| value.is_finite())
        .ok_or_else(|| Status::invalid_argument("物理值换算结果无效"))?;
        // 编码后仍越界由会话层保留原有批次诊断。另拒绝取整后落回量程的非法输入。
        if semantics
            .range()
            .is_some_and(|range| !range.contains(value) && range.contains(encoded))
        {
            return Err(Status::invalid_argument("物理值超出目标量程"));
        }
        Ok(RawValue(raw))
    }
}

/// ELF 可缺单位。仅在两端都有声明时精确比较，不能折叠单位大小写。
pub(crate) fn compatible_target(primary: &Variable, semantic: &Variable) -> Result<(), Status> {
    if primary.address() != semantic.address()
        || primary.elem() != semantic.elem()
        || primary.byte_len() != semantic.byte_len()
        || primary.byte_order() != semantic.byte_order()
    {
        return Err(Status::failed_precondition("标定目标布局冲突"));
    }
    if let (Some(left), Some(right)) = (primary.semantics().unit(), semantic.semantics().unit())
        && left != right
    {
        return Err(Status::failed_precondition("标定目标单位冲突"));
    }
    Ok(())
}

pub(super) fn effective_target<'a>(
    primary: &'a Variable,
    semantic: Option<&'a VariableTree>,
) -> Result<&'a Variable, Status> {
    let Some(var) = semantic.and_then(|tree| tree.get(primary.symbol())) else {
        return Ok(primary);
    };
    compatible_target(primary, var)?;
    if primary.role() == Some(openape_cal_core::Role::Measurement) {
        return Err(Status::failed_precondition("主工程目标只读"));
    }
    Ok(var)
}

pub(super) fn resolve_target(
    tree: Option<&VariableTree>,
    semantic: Option<&VariableTree>,
    address: Address,
    request: &proto::WriteRequest,
) -> Result<(Variable, RawValue), Status> {
    let symbol = request.symbol.trim();
    let named = if symbol.is_empty() {
        None
    } else {
        let symbol = Symbol::new(symbol)
            .ok_or_else(|| Status::invalid_argument(format!("符号 {symbol:?} 不合法")))?;
        let primary = tree.and_then(|tree| tree.get(&symbol)).ok_or_else(|| {
            if semantic.and_then(|tree| tree.get(&symbol)).is_some() {
                Status::invalid_argument("主工程缺少目标")
            } else if tree.is_none() {
                Status::failed_precondition("按符号写需要变量清单：启动 daemon 时给 --elf 或 --a2l")
            } else {
                Status::invalid_argument(format!("变量清单里没有 {symbol}"))
            }
        })?;
        Some(effective_target(primary, semantic)?)
    };
    let raw = match request.value {
        Some(_) if !request.data_hex.trim().is_empty() => {
            return Err(Status::invalid_argument(
                "value 与 data_hex 只能给一个：给两个无法判断以哪个为准",
            ));
        }
        Some(value) => PhysicalValue(value).encode(named.ok_or_else(|| {
            Status::invalid_argument("给 value 需要 symbol：按地址猜元素类型等于猜")
        })?)?,
        None => RawValue(parse_hex_bytes(&request.data_hex)?),
    };
    let target = match named {
        Some(variable) => variable.clone(),
        None => raw_variable(address, raw.0.len())?,
    };
    Ok((target, raw))
}

fn raw_variable(address: Address, len: usize) -> Result<Variable, Status> {
    let len_u16 = u16::try_from(len)
        .ok()
        .and_then(ByteLen::new)
        .ok_or_else(|| Status::invalid_argument(format!("长度 {len} 不合法")))?;
    let symbol =
        Symbol::new("raw").ok_or_else(|| Status::invalid_argument("符号不合法".to_owned()))?;
    let dims = u32::from(len_u16.get());
    Variable::new(symbol, address, openape_cal_core::ElemType::U8)
        .with_dims(vec![dims])
        .ok_or_else(|| Status::invalid_argument("长度不合法"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use openape_cal_core::{ElemType, Range, Scale, Semantics, Unit};
    use openape_session::{Actor, ActorKind, WriteLeaseBook};
    use proto::{calibration_server::Calibration as _, write_server::Write as _};
    use std::time::{Duration, Instant};

    fn tree(unit: &str, factor: f64) -> VariableTree {
        let semantics = Semantics::none()
            .with_unit(Unit::new(unit).expect("单位"))
            .with_range(Range::new(0.0, 10.0).expect("范围"))
            .with_scale(Scale::Linear {
                factor,
                offset: 0.0,
            });
        let target = Variable::new(
            Symbol::new("kp").expect("符号"),
            Address::new(0x1000),
            ElemType::U8,
        )
        .with_semantics(semantics);
        VariableTree::new(vec![target]).expect("目标")
    }

    #[test]
    fn scalar_encoding_rejects_ascii_and_arrays_before_conversion() {
        let scalar = Variable::new(
            Symbol::new("kp").expect("符号"),
            Address::new(0x1000),
            ElemType::U8,
        );
        assert!(PhysicalValue(1.0).encode(&scalar).is_ok());
        for target in [
            scalar
                .clone()
                .with_semantics(Semantics::none().with_ascii()),
            scalar.with_dims(vec![2]).expect("数组"),
        ] {
            let error = PhysicalValue(1.0)
                .encode(&target)
                .err()
                .expect("拒绝非数值标量");
            assert_eq!(error.code(), tonic::Code::InvalidArgument);
            assert_eq!(error.message(), "物理值必须是有限的数值标量");
        }
    }

    #[test]
    fn matching_addresses_and_element_types_do_not_override_layout_conflicts() {
        use openape_cal_core::ByteOrder;
        let target = Variable::new(
            Symbol::new("kp").expect("符号"),
            Address::new(0x1000),
            ElemType::U16,
        )
        .with_byte_order(ByteOrder::Little);
        assert!(compatible_target(&target, &target).is_ok());
        for other in [
            target.clone().with_byte_order(ByteOrder::Big),
            target.clone().with_dims(vec![2]).expect("数组"),
        ] {
            let error = compatible_target(&target, &other).expect_err("布局冲突");
            assert_eq!(error.code(), tonic::Code::FailedPrecondition);
            assert_eq!(error.message(), "标定目标布局冲突");
        }
    }

    fn request(value: Option<f64>) -> proto::WriteRequest {
        proto::WriteRequest {
            symbol: "kp".into(),
            address: "0x1000".into(),
            len: 1,
            value,
            actor: "untrusted".into(),
            ..Default::default()
        }
    }

    #[test]
    fn raw_bytes_are_not_scaled_a_second_time() {
        let primary = tree("V", 1.0);
        let semantic = tree("V", 2.0);
        let resolve =
            |req| resolve_target(Some(&primary), Some(&semantic), Address::new(0x1000), &req);
        assert_eq!(resolve(request(Some(8.0))).expect("换算").1.bytes(), [4]);
        let mut raw = request(None);
        raw.data_hex = "08".into();
        assert_eq!(resolve(raw.clone()).expect("原始值").1.bytes(), [8]);
        raw.value = Some(8.0);
        assert!(resolve(raw).is_err());
    }

    fn signed<T>(body: T, token: &openape_session::LeaseToken) -> Request<T> {
        let mut req = Request::new(body);
        req.metadata_mut()
            .insert("x-openape-lease", token.to_wire().parse().expect("令牌"));
        req
    }

    #[tokio::test]
    async fn invalid_physical_inputs_and_expired_leases_send_no_udp_commands() {
        let socket = Arc::new(
            tokio::net::UdpSocket::bind("127.0.0.1:0")
                .await
                .expect("绑定"),
        );
        let address = socket.local_addr().expect("地址").to_string();
        let metrics = Arc::new(Metrics::new());
        let task = tokio::spawn(openape_sim_ecu::serve_udp(
            openape_sim_ecu::SimEcu::new(openape_sim_ecu::SimEcuConfig::default_ids()),
            socket,
            metrics.clone(),
            openape_xcp::eth::HeaderMode::Headerless,
        ));
        let dir = std::env::temp_dir().join(format!(
            "openape-typed-{}-{}",
            std::process::id(),
            address.rsplit(':').next().expect("端口")
        ));
        let args = crate::boot::Args::parse_from([
            "openaped",
            "--xcp-udp",
            &address,
            "--state-dir",
            dir.to_str().expect("目录"),
            "--elf",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/elf/test.elf"),
        ]);
        let state = crate::boot::build_state(&args, Arc::new(Metrics::new()))
            .await
            .expect("启动");
        let service = OpenApeService::new(state.clone());
        let baseline = metrics.snapshot().latency_samples;
        let actor = Actor::new(ActorKind::Human, "bench").expect("主体");
        let lease = state
            .leases
            .lock()
            .await
            .acquire(actor.clone(), Instant::now())
            .expect("授权");
        for (unit, factor, value) in [
            ("v", 1., 2.),
            ("V", 0., 2.),
            ("V", 1., 10.1),
            ("V", 1., f64::NAN),
            ("V", 1., f64::INFINITY),
        ] {
            {
                let mut active = state.project.write().await;
                let project = active.as_mut().expect("工程");
                project.tree = Some(tree("V", 1.));
                project.a2l_tree = Some(tree(unit, factor));
            }
            if unit == "v" {
                let intent = openape_script::TxIntent {
                    id: 1,
                    address: 0x1000,
                    data: vec![2],
                };
                let outcome = crate::script::execute_intent(
                    &state,
                    Some(lease.token()),
                    crate::script::generation_of(&state).await,
                    &intent,
                )
                .await;
                assert!(matches!(
                    outcome,
                    crate::script::IntentOutcome::Rejected {
                        code: "address_out_of_range",
                        ..
                    }
                ));
            }
            let req = request(Some(value));
            let status = service
                .write_memory(signed(req.clone(), lease.token()))
                .await
                .expect_err("单写拒绝");
            assert!(matches!(
                status.code(),
                tonic::Code::InvalidArgument | tonic::Code::FailedPrecondition
            ));
            let batch = proto::BatchWriteRequest { writes: vec![req] };
            let status = service
                .write_batch(signed(batch, lease.token()))
                .await
                .expect_err("批写拒绝");
            assert!(matches!(
                status.code(),
                tonic::Code::InvalidArgument | tonic::Code::FailedPrecondition
            ));
        }
        let expired = {
            let mut book = state.leases.lock().await;
            *book = WriteLeaseBook::new(Duration::from_secs(1)).expect("短租约");
            book.acquire(actor, Instant::now() - Duration::from_secs(2))
                .expect("旧令牌")
        };
        let valid = request(Some(2.));
        let expired_status = service
            .write_memory(signed(valid.clone(), expired.token()))
            .await
            .expect_err("已过期");
        assert_eq!(expired_status.code(), tonic::Code::PermissionDenied);
        let batch = proto::BatchWriteRequest {
            writes: vec![valid.clone()],
        };
        let status = service
            .write_batch(signed(batch, expired.token()))
            .await
            .expect_err("过期批次");
        assert_eq!(status.code(), tonic::Code::PermissionDenied);
        assert_eq!(metrics.snapshot().latency_samples, baseline);
        let fresh = state
            .leases
            .lock()
            .await
            .acquire(
                Actor::new(ActorKind::Human, "owner").expect("主体"),
                Instant::now(),
            )
            .expect("新令牌");
        let response = service
            .write_memory(signed(valid, fresh.token()))
            .await
            .expect("同一设备合法写入")
            .into_inner();
        assert_eq!(response.after_hex, "02");
        assert!(metrics.snapshot().latency_samples > baseline);
        let audit = state.audit_entries(None).expect("审计");
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].actor, fresh.view().audit_label());
        // 设备回读成功后的审计故障不能用下一次写入覆盖。只更改本例的私有目录。
        let path = dir.join("write-audit.jsonl");
        std::fs::rename(&path, dir.join("saved-audit.jsonl")).expect("保留第一笔审计");
        std::fs::create_dir(&path).expect("注入追加失败");
        let before = metrics.snapshot().latency_samples;
        service
            .write_memory(signed(request(Some(3.)), fresh.token()))
            .await
            .expect_err("审计未确认");
        let after = metrics.snapshot().latency_samples;
        assert!(after > before);
        assert!(
            state.interaction.check_write().is_err(),
            "审计未落盘必须隔离后续写操作"
        );
        assert!(
            dir.join("takeover.pending").is_file(),
            "重启不得清除未核对状态"
        );
        service
            .write_memory(signed(request(Some(4.)), fresh.token()))
            .await
            .expect_err("旧写权不再可用");
        assert_eq!(metrics.snapshot().latency_samples, after);
        drop(service);
        drop(state);
        task.abort();
        let _ = task.await;
        std::fs::remove_dir_all(dir).expect("清理");
    }
}
