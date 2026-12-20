//! 标定窗只传工程符号和物理值。准备阶段不写设备，提交仍由 WriteBatch 独占执行。
use crate::service::{OpenApeService, spaced_hex, to_status};
use openape_cal_core::{ElemType, Role, Symbol, Variable, value};
use openape_proto as p;
use tonic::{Request, Response, Status};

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
    if var.address() != entry.address()
        || var.elem() != entry.elem()
        || var.byte_order() != entry.byte_order()
        || var.byte_len().is_none()
        || var.byte_len() != entry.byte_len()
        || var.dims().len() > 2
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

fn prepare(var: &Variable, input: p::CalibrationValues) -> Result<p::WriteRequest, Status> {
    if input.shape != var.dims() || input.values.len() as u64 != var.elem_count() {
        return Err(Status::invalid_argument("形状或元素数量已改变，请重新读取"));
    }
    let mut data = Vec::new();
    for (index, x) in input.values.into_iter().enumerate() {
        let invalid = || {
            Status::invalid_argument(format!(
                "{} 第 {} 个值越界或无法表示",
                input.symbol,
                index + 1
            ))
        };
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
    Ok(p::WriteRequest {
        symbol: input.symbol,
        address: var.address().to_string(),
        len: data.len() as u32,
        data_hex: spaced_hex(&data),
        ..Default::default()
    })
}

#[tonic::async_trait]
impl p::calibration_view_server::CalibrationView for OpenApeService {
    async fn read_values(
        &self,
        request: Request<p::CalibrationSymbol>,
    ) -> Result<Response<p::CalibrationValues>, Status> {
        let token = crate::lease::token(&request)?;
        let symbol = request.into_inner().symbol;
        let link = self.state.link().await;
        let project = self.state.project.read().await;
        let var = target(project.as_ref(), &symbol)?;
        let len = var
            .byte_len()
            .ok_or_else(|| Status::invalid_argument("标定量过长"))?;
        let mut guard = link.exclusive().await?;
        let _lease = self.authorize(token).await?;
        let data = guard.read(var.address(), len).await.map_err(to_status)?;
        if data.len() != usize::from(len.get()) {
            return Err(Status::data_loss("标定量读回长度不符"));
        }
        let values = data
            .chunks_exact(usize::from(var.elem().width().get()))
            .map(|bytes| physical(&var, bytes))
            .collect::<Result<_, _>>()?;
        Ok(Response::new(p::CalibrationValues {
            symbol,
            shape: var.dims().to_vec(),
            values,
        }))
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
        for bad in [
            variable(ElemType::U64),
            variable(ElemType::I64),
            variable(ElemType::U8)
                .with_dims(vec![1, 1, 1])
                .expect("三维"),
            variable(ElemType::F32)
                .with_dims(vec![65536])
                .expect("长度超限"),
        ] {
            project.tree = tree(bad.clone());
            project.a2l_tree = tree(bad);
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
}
