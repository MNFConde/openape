//! 原始字节来自已批准的读回，最终复核只能否决，不能刷新原值。
use super::*;

pub(super) fn single<'a>(
    metadata: &'a tonic::metadata::MetadataMap,
    key: &'static str,
) -> Option<&'a str> {
    let all = metadata.get_all(key);
    let mut entries = all.iter();
    let value = entries.next()?.to_str().ok()?;
    entries.next().is_none().then_some(value)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ReadBinding(String, u64, u64, String);

impl ReadBinding {
    pub(super) fn decode(metadata: &tonic::metadata::MetadataMap) -> Option<Self> {
        let value = single(metadata, "x-openape-original-v1")?;
        let (instance, revision, epoch, mode): (String, u64, u64, String) =
            serde_json::from_str(value).ok()?;
        (!instance.is_empty() && matches!(mode.as_str(), "elf_only" | "with_a2l"))
            .then_some(Self(instance, revision, epoch, mode))
    }
}

pub(super) enum Submission {
    Legacy(Request<p::BatchWriteRequest>),
    Bound(Box<Request<p::CheckedBatch>>),
}
impl Submission {
    pub(super) async fn send(
        self,
        channel: Channel,
        reference: &str,
        workflow: bool,
    ) -> Result<tonic::Response<p::BatchWriteResult>, tonic::Status> {
        match self {
            Self::Legacy(input) => {
                let count = input.get_ref().writes.len();
                let reply = CalibrationClient::new(channel).write_batch(input).await?;
                let result = reply.get_ref();
                // 旧服务可只返回提交标记。若提供明细，不得与整批提交矛盾。
                if result.committed
                    && (conflicting_outcome(&reply)
                        || (!result.written.is_empty() && result.written.len() != count))
                {
                    return Err(tonic::Status::data_loss("批写回执与提交结果矛盾"));
                }
                Ok(reply)
            }
            Self::Bound(input) => {
                let expected = input.get_ref().clone();
                let reply = p::checked_calibration_client::CheckedCalibrationClient::new(channel)
                    .write_batch(*input)
                    .await
                    .map_err(|status| {
                        if conflicting_rejection(status.metadata(), false) {
                            tonic::Status::data_loss("核对式批写错误与诊断矛盾")
                        } else {
                            status
                        }
                    })?;
                verify_receipt(&expected, &reply, reference, workflow)?;
                Ok(reply)
            }
        }
    }
}

// 展示层允许退回摘要，但不能据此把矛盾的完整诊断认作未写入。
fn conflicting_rejection(headers: &tonic::metadata::MetadataMap, written: bool) -> bool {
    let Some(summary) = failure::decode_metadata_diagnostic(headers, "") else {
        return false;
    };
    if summary.execution() != ExecutionState::Rejected {
        return false;
    }
    if written
        || headers.contains_key(p::READBACK_US_HEADER)
        || headers.get_bin(p::RECOVERY_HEADER).is_some()
    {
        return true;
    }
    let Some(payload) = headers.get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER) else {
        return false;
    };
    payload
        .to_bytes()
        .ok()
        .and_then(|bytes| openape_diag::decode_diagnostic("", Some(&bytes), |_| None))
        .is_none_or(|d| {
            d.code() != summary.code()
                || d.execution() != summary.execution()
                || d.recovery() != summary.recovery()
        })
}

// 已出现写入、恢复或回读证据时，不能凭另一处“拒绝”标签清除在途标记。
fn conflicting_outcome(reply: &tonic::Response<p::BatchWriteResult>) -> bool {
    let result = reply.get_ref();
    let headers = reply.metadata();
    let recovery = headers.get_bin(p::RECOVERY_HEADER).is_some();
    if result.committed {
        return !result.failure.is_empty()
            || !result.unrestored.is_empty()
            || recovery
            || headers.contains_key(openape_diag::DIAGNOSTIC_EXECUTION_HEADER)
            || headers
                .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
                .is_some();
    }
    conflicting_rejection(
        headers,
        !result.unrestored.is_empty() || !result.written.is_empty(),
    )
}

/// 人工编辑器和协作原始批写都须逐项核对已提交的回执。
pub(crate) fn confirmed_batch(
    writes: &[p::WriteRequest],
    originals: &[Vec<u8>],
    reply: &tonic::Response<p::BatchWriteResult>,
) -> bool {
    let result = reply.get_ref();
    result.committed
        && !conflicting_outcome(reply)
        && !writes.is_empty()
        && result.written.len() == writes.len()
        && originals.len() == writes.len()
        && result
            .written
            .iter()
            .zip(writes)
            .zip(originals)
            .all(|((out, write), old)| {
                out.symbol == write.symbol
                    && out.address == write.address
                    && out.len == write.len
                    && parse_hex_bytes(&out.before_hex).as_ref() == Some(old)
                    && parse_hex_bytes(&write.data_hex)
                        .is_some_and(|new| parse_hex_bytes(&out.after_hex).as_ref() == Some(&new))
            })
}

// 已发送后的矛盾回执只能按未知隔离，不能还原成提交前拒绝。
fn verify_receipt(
    expected: &p::CheckedBatch,
    reply: &tonic::Response<p::BatchWriteResult>,
    reference: &str,
    workflow: bool,
) -> Result<(), tonic::Status> {
    let headers = reply.metadata();
    let result = reply.get_ref();
    if !result.committed && conflicting_outcome(reply) {
        return Err(tonic::Status::data_loss("核对式批写执行与恢复证据矛盾"));
    }
    if (headers.contains_key(p::TRANSACTION_HEADER) || (workflow && result.committed))
        && !single(headers, p::TRANSACTION_HEADER).is_some_and(|tx| {
            tx.starts_with("write-") && tx.len() <= 96 && tx.ends_with(&format!("-ref-{reference}"))
        })
    {
        return Err(tonic::Status::data_loss("批次事务编号与核查码不符"));
    }
    if result.committed && !confirmed_batch(&expected.writes, &expected.originals, reply) {
        return Err(tonic::Status::data_loss("核对式批写回执与审批不符"));
    }
    Ok(())
}

impl Editor {
    // 握手可能耗尽任一租约。此处仅可否决，服务端仍独立鉴权。
    pub(super) fn check_dispatch_window(&self) -> Result<(), EditorError> {
        if (self.workflow.is_some() && self.workflow_observation().is_none())
            || (self.require_originals && matches!(self.lease_observation(), Some((_, 0))))
        {
            return Err(failure::authorization_elapsed());
        }
        Ok(())
    }

    /// 显式要求普通批写逐项核对原始字节。最多 64 项，每项 1～32 字节。
    /// 缺失、过期或服务端不支持时禁止降级。流程始终启用，无须设置。
    #[must_use]
    pub fn with_required_originals(mut self) -> Self {
        self.require_originals = true;
        self
    }

    fn binds_originals(&self) -> bool {
        self.workflow.is_some() || self.require_originals
    }

    pub(super) fn signed_read(
        &self,
        symbol: String,
        token: &str,
    ) -> Result<Request<p::CalibrationSymbol>, EditorError> {
        let mut request = self.sign_calibration(p::CalibrationSymbol { symbol }, token)?;
        if self.binds_originals() {
            request
                .metadata_mut()
                .insert("x-openape-original-v1", MetadataValue::from_static("1"));
        }
        Ok(request)
    }

    pub(crate) fn has_original(&self, symbol: &str) -> bool {
        self.metadata(symbol).is_some_and(|m| {
            m.binding.is_some() && m.raw().is_some_and(|v| (1..=32).contains(&v.len()))
        })
    }

    pub(crate) fn review_original(
        &self,
        symbol: &str,
        expected: &crate::assist_transaction::ConfigTransactionBinding,
    ) -> Option<&[u8]> {
        let meta = self.metadata(symbol)?;
        let ReadBinding(instance, revision, epoch, _) = meta.binding.as_ref()?;
        let raw = meta.raw()?;
        (instance == &expected.instance_id
            && *revision == expected.expected_revision
            && Some(*epoch) == expected.expected_epoch
            && (1..=32).contains(&raw.len()))
        .then_some(raw)
    }

    fn checked_input(&self, writes: Vec<p::WriteRequest>) -> Result<p::CheckedBatch, EditorError> {
        let invalid =
            || EditorError::plain("无法绑定审批原值，请用支持核对式批写的服务重新读取并确认");
        let first = writes.first().ok_or_else(invalid)?;
        if writes.len() > 64 {
            return Err("核对式批写最多 64 项，禁止拆批".into());
        }
        let binding = self
            .metadata(&first.symbol)
            .and_then(|m| m.binding.as_ref())
            .ok_or_else(invalid)?;
        let mut originals = Vec::with_capacity(writes.len());
        let mut symbols = HashSet::new();
        for write in &writes {
            let meta = self.metadata(&write.symbol).ok_or_else(invalid)?;
            let original = meta.raw().ok_or_else(invalid)?;
            if write.symbol.trim().is_empty()
                || !symbols.insert(write.symbol.as_str())
                || meta.binding.as_ref() != Some(binding)
                || !(1..=32).contains(&original.len())
                || original.len() != write.len as usize
                || write.value.is_some()
            {
                return Err(invalid());
            }
            let target = parse_hex_bytes(&write.data_hex).ok_or_else(invalid)?;
            if target.len() != original.len() || target == original {
                return Err("目标编码长度不匹配或与原值相同，未下发".into());
            }
            originals.push(original.to_vec());
        }
        Ok(p::CheckedBatch {
            instance: binding.0.clone(),
            revision: binding.1,
            epoch: binding.2,
            mode: binding.3.clone(),
            originals,
            writes,
            trial: None,
        })
    }

    pub(super) fn prepare_submission(
        &self,
        writes: Vec<p::WriteRequest>,
        token: &str,
        reference: &str,
    ) -> Result<Submission, EditorError> {
        if reference.is_empty()
            || reference.len() > 48
            || !reference
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b'-')
        {
            return Err("批次核查码无效".into());
        }
        let mut batch = if self.binds_originals() {
            Submission::Bound(Box::new(
                self.sign_calibration(self.checked_input(writes)?, token)?,
            ))
        } else {
            Submission::Legacy(self.sign_calibration(p::BatchWriteRequest { writes }, token)?)
        };
        let headers = match &mut batch {
            Submission::Legacy(request) => request.metadata_mut(),
            Submission::Bound(request) => request.metadata_mut(),
        };
        headers.insert(
            p::CORRELATION_HEADER,
            reference.parse().map_err(|_| "批次核查码无效")?,
        );
        Ok(batch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item() -> p::WriteRequest {
        p::WriteRequest {
            symbol: "gain".into(),
            address: "0x1000".into(),
            len: 2,
            data_hex: "02 00".into(),
            ..Default::default()
        }
    }

    #[test]
    fn negotiated_originals_never_fall_back_or_reencode_physical_values() {
        let mut editor = Editor::new(1);
        assert!(
            !editor
                .signed_read("gain".into(), "t")
                .unwrap()
                .metadata()
                .contains_key("x-openape-original-v1")
        );
        assert!(matches!(
            editor.prepare_submission(vec![item()], "t", "aBcD-01"),
            Ok(Submission::Legacy(_))
        ));
        editor = editor.with_required_originals();
        assert!(
            editor
                .signed_read("gain".into(), "t")
                .unwrap()
                .metadata()
                .contains_key("x-openape-original-v1")
        );
        let mut meta = CalibrationMetadata::new(false, Some(vec![0x81, 0]), None, None);
        editor.metadata.insert("gain".into(), meta.clone());
        assert!(
            editor
                .prepare_submission(vec![item()], "t", "aBcD-01")
                .is_err()
        );
        meta.binding = Some(ReadBinding("daemon".into(), 1, 2, "elf_only".into()));
        editor.metadata.insert("gain".into(), meta.clone());
        let Submission::Bound(req) = editor
            .prepare_submission(vec![item()], "t", "aBcD-01")
            .unwrap()
        else {
            panic!("不得降级")
        };
        assert_eq!(req.get_ref().originals, vec![vec![0x81u8, 0]]);
        assert!(req.metadata().contains_key(p::CORRELATION_HEADER));
        assert!(req.metadata().contains_key(LEASE_HEADER));
        assert!(editor.checked_input(vec![item(); 65]).is_err());
        let mut other = item();
        other.symbol = "other".into();
        meta.binding.as_mut().unwrap().2 += 1;
        editor.metadata.insert(other.symbol.clone(), meta.clone());
        assert!(editor.checked_input(vec![item(), other]).is_err());
        for raw in [
            None,
            Some(vec![]),
            Some(vec![1]),
            Some(vec![2, 0]),
            Some(vec![1; 33]),
        ] {
            meta.raw = raw;
            editor.metadata.insert("gain".into(), meta.clone());
            assert!(
                editor
                    .prepare_submission(vec![item()], "t", "aBcD-01")
                    .is_err()
            );
        }
    }

    #[test]
    fn both_submissions_keep_exact_reference_and_only_bound_requires_bytes() {
        let mut editor = Editor::new(1);
        let code = "00112233445566778899aAbBcCdDeEfF";
        let mut response = tonic::Response::new(());
        response.metadata_mut().insert(
            "x-openape-original-v1",
            MetadataValue::from_static(r#"["daemon",1,2,"elf_only"]"#),
        );
        for bound in [false, true] {
            if bound {
                editor = editor.with_required_originals();
                editor
                    .metadata
                    .insert("gain".into(), response_metadata(&response));
                assert!(editor.prepare_submission(vec![item()], "t", code).is_err());
                response
                    .metadata_mut()
                    .insert(RAW_HEX_HEADER, MetadataValue::from_static("81 00"));
                editor
                    .metadata
                    .insert("gain".into(), response_metadata(&response));
            }
            for invalid in ["", "badhex", &"a".repeat(49)] {
                assert!(
                    editor
                        .prepare_submission(vec![item()], "t", invalid)
                        .is_err()
                );
            }
            let tx = editor.prepare_submission(vec![item()], "t", code).unwrap();
            let headers = match &tx {
                Submission::Legacy(req) if !bound => req.metadata(),
                Submission::Bound(req) if bound => req.metadata(),
                _ => panic!("提交路径改变"),
            };
            assert_eq!(single(headers, p::CORRELATION_HEADER), Some(code));
        }
        assert!(editor.checked_input(vec![item(), item()]).is_err());
        response
            .metadata_mut()
            .append(RAW_HEX_HEADER, MetadataValue::from_static("ff 00"));
        editor
            .metadata
            .insert("gain".into(), response_metadata(&response));
        assert!(!editor.has_original("gain"));
        assert!(editor.prepare_submission(vec![item()], "t", code).is_err());
    }

    #[test]
    fn handshake_consuming_observed_lease_denies_before_marking_pending() {
        let mut editor = Editor::new(1).with_required_originals();
        let grant = p::LeaseHolder {
            actor: "human:desktop".into(),
            remaining_ms: 1000,
        };
        let now = std::time::Instant::now();
        editor.observe_holder(Some(&grant), now);
        editor.check_dispatch_window().unwrap();
        editor.observe_holder(Some(&grant), now - Duration::from_secs(2));
        let error = editor.check_dispatch_window().unwrap_err();
        assert_eq!(
            error.diagnostic().unwrap().execution(),
            ExecutionState::Rejected
        );
        assert!(editor.pending_correlation.is_none());
    }

    #[test]
    fn committed_workflow_requires_one_matching_transaction_and_verified_values() {
        let expected = p::CheckedBatch {
            writes: vec![item()],
            originals: vec![vec![129, 0]],
            ..Default::default()
        };
        let mut reply = tonic::Response::new(p::BatchWriteResult {
            committed: true,
            written: vec![p::WriteResponse {
                symbol: "gain".into(),
                address: "0x1000".into(),
                len: 2,
                before_hex: "81 00".into(),
                after_hex: "02 00".into(),
                ..Default::default()
            }],
            ..Default::default()
        });
        let check = |reply: &tonic::Response<p::BatchWriteResult>| {
            verify_receipt(&expected, reply, "aB-01", true)
        };
        assert!(check(&reply).is_err());
        let key = p::TRANSACTION_HEADER;
        reply
            .metadata_mut()
            .insert(key, MetadataValue::from_static("write-1-2-3-ref-ab-01"));
        assert!(check(&reply).is_err());
        let id = MetadataValue::from_static("write-1-2-3-ref-aB-01");
        reply.metadata_mut().insert(key, id.clone());
        check(&reply).unwrap();
        let valid = reply.get_ref().clone();
        type Alter = fn(&mut p::BatchWriteResult);
        let cases: [Alter; 8] = [
            |r| r.committed = false,
            |r| r.failure = "failed".into(),
            |r| r.unrestored.push("gain".into()),
            |r| r.written.clear(),
            |r| r.written[0].address = "0x1001".into(),
            |r| r.written[0].len = 1,
            |r| r.written[0].symbol = "other".into(),
            |r| r.written[0].after_hex = "03 00".into(),
        ];
        for alter in cases {
            let mut changed = tonic::Response::new(valid.clone());
            alter(changed.get_mut());
            assert!(!confirmed_batch(
                &expected.writes,
                &expected.originals,
                &changed
            ));
        }
        assert!(!confirmed_batch(&expected.writes, &[], &reply));
        reply.get_mut().written[0].before_hex = "80 00".into();
        assert_eq!(check(&reply).unwrap_err().code(), tonic::Code::DataLoss);
        reply.get_mut().written[0].before_hex = "81 00".into();
        reply.metadata_mut().append(key, id);
        assert!(check(&reply).is_err());
    }

    #[test]
    fn rejection_cannot_hide_written_items_recovery_or_unrestored_items() {
        use openape_diag::{Diagnostic, Domain, FaultCode, RecoveryState, Severity};
        let rejection = Diagnostic::new(
            FaultCode::from_const(Domain::Session, 33),
            Severity::Error,
            "未下发",
        )
        .with_execution(ExecutionState::Rejected)
        .with_recovery(RecoveryState::NotRequired);
        let mut response = tonic::Response::new(p::BatchWriteResult::default());
        for (key, value) in openape_diag::encode_diagnostic(&rejection).headers() {
            response
                .metadata_mut()
                .insert(key, MetadataValue::try_from(value).unwrap());
        }
        let input = p::CheckedBatch {
            writes: vec![item()],
            originals: vec![vec![129, 0]],
            ..Default::default()
        };
        let check =
            |r: &tonic::Response<p::BatchWriteResult>| verify_receipt(&input, r, "ab", true);
        check(&response).unwrap();
        for (execution, conflict) in [
            (ExecutionState::Rejected, false),
            (ExecutionState::Unknown, true),
        ] {
            let diagnostic =
                openape_diag::encode_diagnostic(&rejection.clone().with_execution(execution));
            response.metadata_mut().insert_bin(
                openape_diag::DIAGNOSTIC_PAYLOAD_HEADER,
                MetadataValue::from_bytes(diagnostic.payload().unwrap()),
            );
            assert_eq!(check(&response).is_err(), conflict);
        }
        response
            .metadata_mut()
            .remove_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER);
        response.get_mut().unrestored.push("gain".to_owned());
        assert_eq!(check(&response).unwrap_err().code(), tonic::Code::DataLoss);
        response.get_mut().unrestored.clear();
        response.get_mut().written.push(p::WriteResponse::default());
        assert!(check(&response).is_err());
        response.get_mut().written.clear();
        response
            .metadata_mut()
            .insert_bin(p::RECOVERY_HEADER, MetadataValue::from_bytes(&[0, 1]));
        assert!(check(&response).is_err());
        response.metadata_mut().remove_bin(p::RECOVERY_HEADER);
        response
            .metadata_mut()
            .insert(p::READBACK_US_HEADER, 42u64.into());
        assert!(check(&response).is_err());
    }

    #[test]
    fn independent_review_requires_current_instance_revision_and_epoch() {
        let expected = crate::assist_transaction::ConfigTransactionBinding {
            instance_id: "daemon".into(),
            expected_revision: 1,
            expected_epoch: Some(2),
        };
        let mut editor = Editor::new(1);
        let mut meta = CalibrationMetadata::new(false, Some(vec![129, 0]), None, None);
        editor.metadata.insert("gain".into(), meta.clone());
        assert!(editor.review_original("gain", &expected).is_none());
        for (instance, revision, epoch, valid) in [
            ("old", 1, 2, false),
            ("daemon", 0, 2, false),
            ("daemon", 1, 3, false),
            ("daemon", 1, 2, true),
        ] {
            meta.binding = Some(ReadBinding(
                instance.into(),
                revision,
                epoch,
                "elf_only".into(),
            ));
            editor.metadata.insert("gain".into(), meta.clone());
            assert_eq!(
                editor.review_original("gain", &expected),
                valid.then_some(&[129u8, 0][..])
            );
        }
    }

    #[test]
    fn ambiguous_read_binding_is_not_accepted() {
        let mut metadata = tonic::metadata::MetadataMap::new();
        let key = "x-openape-original-v1";
        metadata.insert(key, MetadataValue::from_static("invalid"));
        assert!(ReadBinding::decode(&metadata).is_none());
        let valid = MetadataValue::from_static(r#"["daemon",1,2,"elf_only"]"#);
        metadata.insert(key, valid.clone());
        assert!(ReadBinding::decode(&metadata).is_some());
        metadata.append(key, valid);
        assert!(ReadBinding::decode(&metadata).is_none());
    }
}
