//! 只读投影。移动宿主已验证输出，采样路径不复制向量、不另取锁。
use super::*;
use openape_proto::workflow_request::{OUTPUT_SAMPLE, Sample, output_key};
use openape_script::abi::SignalOut;

#[derive(Default)]
pub(in crate::script) struct Latest {
    batch: u64,
    generation: u64,
    time_us: u64,
    at: Option<Instant>,
    signals: Vec<SignalOut>,
}
impl Inner {
    pub(in crate::script) fn workflow_commit(
        &mut self,
        time_us: u64,
        units: u64,
        signals: Vec<SignalOut>,
    ) {
        self.report.units_committed += units;
        self.workflow = Latest {
            batch: self.report.last_batch,
            generation: self.generation,
            time_us,
            at: Some(Instant::now()),
            signals,
        };
    }
}

pub(super) async fn inspect(
    state: &AppState,
    key: &str,
) -> Result<Response<p::ScriptVersion>, Status> {
    if !output_key(key) {
        return Err(Status::invalid_argument("脚本输出标识无效"));
    }
    let handle = runtime(state)?;
    let id = identity(handle).await?;
    let inner = handle.inner.lock().await;
    let last = &inner.workflow;
    if *handle.cancel.borrow()
        || inner.host.disabled().is_some()
        || inner.host.paused()
        || last
            .at
            .is_none_or(|at| at.elapsed() > Duration::from_millis(500))
        || last.batch != inner.report.last_batch
        || last.generation != id.script_generation
        || inner.generation != id.script_generation
        || inner.epoch != id.epoch
        || inner.config_generation != id.config_generation
    {
        return Err(Status::failed_precondition(
            "脚本已停用、已换版或暂无新鲜输出",
        ));
    }
    let mut values = last.signals.iter().filter(|s| s.key == key);
    let value = values
        .next()
        .ok_or_else(|| Status::not_found("该输出键未提交"))?;
    if values.next().is_some() || !value.physical.is_finite() {
        return Err(Status::data_loss("脚本输出不可用"));
    }
    let sample = Sample {
        batch: last.batch,
        time_us: last.time_us,
        bits: value.physical.to_bits(),
        gaps: inner.report.events_gap,
    };
    drop(inner);
    let mut reply = Response::new(version(state, &id));
    let bytes = serde_json::to_vec(&sample).map_err(|_| Status::internal("样本编码失败"))?;
    reply.metadata_mut().insert_bin(
        OUTPUT_SAMPLE,
        tonic::metadata::MetadataValue::from_bytes(&bytes),
    );
    Ok(reply)
}
