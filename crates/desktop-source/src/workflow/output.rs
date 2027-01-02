//! 从已运行且未授写权的宿主取已提交逻辑值。成功检查版本不代表人工已批准。
use super::*;
use openape_proto::{
    script_runtime_client::ScriptRuntimeClient,
    workflow_request::{OUTPUT_KEY, OUTPUT_SAMPLE, Sample, output_key},
};

/// 人工复核的版本和逻辑输出。原始实例标识仅留在内存。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptPin {
    /// 本机运行实例摘要。
    pub instance: String,
    /// 源码摘要。
    pub source: String,
    /// 制品摘要。
    pub artifact: String,
    /// 变量映射摘要。
    pub mapping: String,
    /// 脚本代次。
    pub generation: u64,
    /// 配置代次。
    pub revision: u64,
    /// 连接代次。
    pub epoch: u64,
    /// 人工选定的逻辑输出。
    pub key: String,
    /// 冻结时宿主累计丢失计数。
    pub gaps: u64,
}

impl ScriptPin {
    pub(super) fn from_version(v: &ScriptVersion, key: &str, gaps: u64) -> Result<Self, Error> {
        let pin = Self {
            instance: digest(&v.instance),
            source: v.source_digest.clone(),
            artifact: v.artifact_digest.clone(),
            mapping: v.mapping_digest.clone(),
            generation: v.generation,
            revision: v.revision,
            epoch: v.epoch.ok_or(Error::Template)?,
            key: key.into(),
            gaps,
        };
        if v.instance.is_empty() || !pin.valid(key) {
            return Err(Error::Template);
        }
        Ok(pin)
    }
    pub(super) fn valid(&self, key: &str) -> bool {
        self.key == key
            && output_key(key)
            && [&self.instance, &self.source, &self.artifact, &self.mapping]
                .into_iter()
                .all(|s| super::template::valid_digest(s))
    }
    /// 仅供本地展示、人工核对。没有新鲜同名输出时不能选择。
    pub async fn inspect(port: u16, key: &str) -> Result<Self, Error> {
        let (v, s) = read(port, key)
            .await
            .ok_or(Error::Stopped(Stop::Disconnected))?;
        Self::from_version(&v, key, s.gaps)
    }
    pub(super) async fn checked(&self, port: u16) -> Option<(ScriptVersion, Sample)> {
        let (v, s) = read(port, &self.key).await?;
        (Self::from_version(&v, &self.key, s.gaps).ok()?.eq(self)).then_some((v, s))
    }
}

async fn read(port: u16, key: &str) -> Option<(ScriptVersion, Sample)> {
    if !output_key(key) {
        return None;
    }
    let endpoint = crate::history::endpoint(format!("http://127.0.0.1:{port}"))
        .ok()?
        .connect_timeout(Duration::from_millis(500))
        .timeout(Duration::from_millis(500));
    let mut client = ScriptRuntimeClient::new(endpoint.connect().await.ok()?);
    let mut request = tonic::Request::new(openape_proto::Empty {});
    request.metadata_mut().insert(OUTPUT_KEY, key.parse().ok()?);
    let reply = client.inspect(request).await.ok()?;
    let bytes = reply.metadata().get_bin(OUTPUT_SAMPLE)?.to_bytes().ok()?;
    if bytes.len() > 256 {
        return None;
    }
    let sample: Sample = serde_json::from_slice(&bytes).ok()?;
    f64::from_bits(sample.bits)
        .is_finite()
        .then_some((reply.into_inner(), sample))
}

#[derive(Default)]
pub(super) struct Cursor(Option<u64>);
impl Cursor {
    // 每个新窗口先记下最新批号，旧缓存不能充当测量。
    pub(super) async fn poll(&mut self, port: u16, run: &mut Run<'_>) -> Result<(), Error> {
        let Some(pin) = run.template.script.as_ref() else {
            return Ok(());
        };
        let Some((version, sample)) = pin.checked(port).await else {
            return Err(run.halt(Stop::InvalidInput));
        };
        let Some(previous) = self.0.replace(sample.batch) else {
            return Ok(());
        };
        if sample.batch < previous {
            return Err(run.halt(Stop::InvalidInput));
        }
        if sample.batch != previous {
            let key = pin.key.clone();
            run.observe_script(&version, &key, sample.time_us, f64::from_bits(sample.bits))?;
        }
        Ok(())
    }
}
