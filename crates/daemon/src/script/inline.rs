//! RPC-facing checked operations for bounded inline Lua candidates.

use super::*;

/// Approval-time identity for a script version.
///
/// Callers should retain this value when requesting approval, then pass it back to
/// `swap_inline_checked` or `rollback_checked`. The monotonic script generation
/// prevents ABA even when the source and mapping later return to earlier values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineScriptIdentity {
    /// Monotonic generation of the active script runtime.
    pub script_generation: u64,
    /// Generation of the effective daemon configuration.
    pub config_generation: u64,
    /// Digest of the currently active script source.
    pub source_digest: String,
    /// Digest of the active artifact.
    pub artifact_digest: String,
    /// Digest of current config and variable mapping.
    pub mapping_digest: String,
    /// Connection epoch associated with this script session, if connected.
    pub epoch: Option<u64>,
}

impl ScriptHandle {
    /// Read the identity that an approval must bind to.
    pub async fn inline_identity(&self) -> Result<InlineScriptIdentity, ScriptError> {
        let _change = self.version_change.lock().await;
        let Some(application) = self.state.upgrade() else {
            return Err(busy("脚本所属 daemon 状态已释放"));
        };
        let inner = self.inner.lock().await;
        ensure_no_write_lease(&inner)?;
        identity_of(&inner, &application)
    }

    /// Compile and activate bounded inline Lua after checking the approved identity.
    ///
    /// The source is never interpreted as a path. The normal config, interaction,
    /// unconfirmed-intent, state compatibility, warmup, and rollback guards apply.
    /// The host always runs its two deployment samples. `warmup` may only add
    /// samples or tighten the per-step budget frozen at attach time. Outside
    /// demo mode, set `--state-dir` and place a positive integer (microseconds)
    /// in `script-deploy-max-step-us` there before attaching the script.
    pub async fn swap_inline_checked(
        &self,
        expected: &InlineScriptIdentity,
        source: &str,
        warmup: &WarmupPlan,
    ) -> SwapOutcome {
        if let Err(error) = validate_inline_source(source) {
            return rejected(error);
        }
        self.swap_candidate(Candidate::Inline(source, expected), warmup)
            .await
    }

    /// 回退只允许在人工审批时的原脚本和映射仍有效时执行。
    pub async fn rollback_checked(&self, expected: &InlineScriptIdentity) -> SwapOutcome {
        self.rollback_expected(Some(expected)).await
    }
}

pub(super) enum Candidate<'a> {
    Path(&'a Path),
    Inline(&'a str, &'a InlineScriptIdentity),
}

pub(super) fn check(
    inner: &Inner,
    application: &AppState,
    expected: &InlineScriptIdentity,
) -> Result<(), ScriptError> {
    ensure_no_write_lease(inner)?;
    if &identity_of(inner, application)? != expected {
        return Err(stale_identity());
    }
    Ok(())
}

fn identity_of(inner: &Inner, application: &AppState) -> Result<InlineScriptIdentity, ScriptError> {
    let artifact = inner.host.artifact().ok_or_else(|| {
        ScriptError::new(Phase::Host, Code::NotCompiled, "当前脚本没有已编译制品")
    })?;
    let mapping_digest = mapping_digest(application)
        .map_err(|message| ScriptError::new(Phase::Host, Code::Busy, message))?;
    Ok(InlineScriptIdentity {
        script_generation: inner.generation,
        config_generation: inner.config_generation,
        source_digest: artifact.source_digest.clone(),
        artifact_digest: artifact.artifact_digest.clone(),
        mapping_digest,
        epoch: inner.epoch,
    })
}

fn ensure_no_write_lease(inner: &Inner) -> Result<(), ScriptError> {
    if inner.options.lease.is_some() {
        return Err(ScriptError::new(
            Phase::Host,
            Code::Busy,
            "协作内联换版仅允许无写权脚本运行态",
        ));
    }
    Ok(())
}

fn validate_inline_source(source: &str) -> Result<(), ScriptError> {
    if source.trim().is_empty() || source.contains('\0') || source.len() > limits::SOURCE_BYTES {
        return Err(ScriptError::new(
            Phase::Load,
            Code::LimitsExceeded,
            format!(
                "内联候选源码为空、含零字节或超限（{} 字节，上限 {}）",
                source.len(),
                limits::SOURCE_BYTES
            ),
        ));
    }
    Ok(())
}

fn busy(message: impl Into<String>) -> ScriptError {
    ScriptError::new(Phase::Host, Code::Busy, message)
}

fn stale_identity() -> ScriptError {
    ScriptError::new(
        Phase::Host,
        Code::StaleGeneration,
        "审批时的脚本身份、配置代次或映射已变化，请重新读取身份并审批",
    )
}

fn rejected(error: ScriptError) -> SwapOutcome {
    SwapOutcome::Rejected { error }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_candidate_rejects_source_over_limit() {
        let source = "x".repeat(limits::SOURCE_BYTES + 1);
        let error = validate_inline_source(&source).expect_err("超限源码应拒收");
        assert_eq!(error.code(), Code::LimitsExceeded);
    }

    #[test]
    fn inline_candidate_accepts_source_at_limit() {
        let source = "x".repeat(limits::SOURCE_BYTES);
        assert!(validate_inline_source(&source).is_ok());
    }

    #[test]
    fn approval_identity_binds_generation_script_and_mapping() {
        let baseline = InlineScriptIdentity {
            script_generation: 4,
            config_generation: 12,
            source_digest: "source-a".to_owned(),
            artifact_digest: "artifact-a".to_owned(),
            mapping_digest: "mapping-a".to_owned(),
            epoch: Some(2),
        };
        let mut changed = baseline.clone();
        changed.script_generation += 1;
        assert_ne!(baseline, changed);
        changed = baseline.clone();
        changed.source_digest = "source-b".to_owned();
        assert_ne!(baseline, changed);
        changed = baseline.clone();
        changed.mapping_digest = "mapping-b".to_owned();
        assert_ne!(baseline, changed);
    }
}
