//! 写入与标定页 RPC。
use super::*;
#[tonic::async_trait]
impl proto::write_server::Write for OpenApeService {
    async fn write_memory(
        &self,
        request: Request<proto::WriteRequest>,
    ) -> Result<Response<proto::WriteResponse>, Status> {
        self.state
            .interaction
            .once("write_memory", request, |request| async move {
                let token = crate::lease::token(&request);
                let link = self.state.link().await;
                let request = request.into_inner();
                let context = self.state.write_context().cloned().ok_or_else(|| {
                    Status::failed_precondition(
                        "daemon 没有写入上下文（未加载描述文件也没给 --state-dir），无法记录快照与审计",
                    )
                })?;
                let address = parse_address(&request.address)?;
                let active = self.state.project.read().await;
                if active.as_ref().is_some_and(|p| !p.valid) {
                    return Err(Status::failed_precondition(
                        "工程校验失败，请先修正描述文件",
                    ));
                }
                let tree = active
                    .as_ref()
                    .and_then(|p| p.tree.as_ref())
                    .or_else(|| self.state.tree().map(Arc::as_ref));
                let (target, data) = resolve_target(
                    tree,
                    active.as_ref().and_then(|p| p.a2l_tree.as_ref()),
                    address,
                    &request,
                )?;
                if target.address() != address {
                    return Err(Status::invalid_argument(format!(
                        "符号 {} 在 {address} 上不存在：它记录的首地址是 {}",
                        target.symbol(),
                        target.address()
                    )));
                }

                if request.len != 0 && request.len as usize != data.bytes().len() {
                    return Err(Status::invalid_argument("地址或长度与目标不一致"));
                }
                crate::history::step("parsed", format!("bytes={}", data.bytes().len()));
                let mut guard = link.exclusive().await?;
                let lease = self.authorize(token?).await?;
                crate::history::step("lease", "write");
                crate::history::step("execute", "write_one");
                let written = lease
                    .write_one(&self.state.interaction,&mut guard,&target,data.bytes(),&context,"write_memory")
                    .await
                    .map_err(to_status)?;
                drop(guard);

                crate::history::step(
                    "readback",
                    format!(
                        "bytes={} changed={} audited",
                        written.after.len(),
                        written.before != written.after
                    ),
                );
                Ok(Response::new(write_response(&link, written)))
            })
            .await
    }

    async fn get_cal_page(
        &self,
        _request: Request<proto::Empty>,
    ) -> Result<Response<proto::CalPageResponse>, Status> {
        let link = self.state.link().await;
        let mut guard = link.exclusive().await?;
        self.state.interaction.check()?;
        let page = guard.cal_page().await.map_err(to_status)?;
        drop(guard);
        let mut response = Response::new(proto::CalPageResponse {
            channel: link.channel().unwrap_or_default().to_owned(),
            page: u32::from(page),
        });
        response.metadata_mut().insert(
            "x-openape-page-guard",
            tonic::metadata::MetadataValue::from_static("expected-v1"),
        );
        response.metadata_mut().insert(
            "x-openape-page-restore",
            tonic::metadata::MetadataValue::from_static("verified-v1"),
        );
        Ok(response)
    }

    async fn set_cal_page(
        &self,
        request: Request<proto::SetCalPageRequest>,
    ) -> Result<Response<proto::CalPageResponse>, Status> {
        let token = crate::lease::token(&request);
        let link = self.state.link().await;
        let expected = request
            .metadata()
            .get("x-openape-expected-page")
            .map(|value| {
                value
                    .to_str()
                    .ok()
                    .and_then(|s| s.parse::<u8>().ok())
                    .ok_or_else(|| Status::invalid_argument("原页无效"))
            })
            .transpose()?;
        let page = u8::try_from(request.into_inner().page)
            .map_err(|_| Status::invalid_argument("页号超出 0..=255"))?;
        crate::history::step(
            "parsed",
            if expected.is_some() {
                "guarded"
            } else {
                "unconditional"
            },
        );
        let mut guard = link.exclusive().await?;
        let mut lease = self.authorize(token?).await?;
        crate::history::step("lease", "write");
        if let Some(expected) = expected {
            let matched = guard.cal_page().await.map_err(to_status)? == expected;
            crate::history::step("baseline", if matched { "matched" } else { "conflict" });
            if !matched {
                return Err(Status::aborted("标定页基线已变化，未切换"));
            }
        }
        crate::history::step("execute", "set_cal_page");
        lease.recheck()?;
        let pending = crate::lease::PendingWrite::page(&self.state.interaction);
        if let Err(fault) = guard.set_cal_page(page).await {
            // 从站明确拒绝 SET 时未执行。GET 拒绝不能反推此前 SET 未执行。
            const SLAVE_REJECTED: FaultCode =
                FaultCode::from_const(Domain::Xcp, openape_xcp::connection::seq::SLAVE_ERROR);
            if fault.code() == SLAVE_REJECTED && fault.context("page_applied").is_none() {
                pending.verified();
            }
            return Err(to_status(fault));
        }
        crate::history::step("applied", "set_cal_page returned");
        let actual = guard.cal_page().await.map_err(to_status)?;
        let matched = actual == page;
        crate::history::step("readback", if matched { "matched" } else { "mismatch" });
        if matched {
            pending.verified();
        } else {
            crate::history::outcome(false, "page mismatch".into(), None);
        }
        drop(guard);
        Ok(Response::new(proto::CalPageResponse {
            channel: link.channel().unwrap_or_default().to_owned(),
            page: u32::from(actual),
        }))
    }

    async fn diff_pages(
        &self,
        request: Request<proto::PageDiffRequest>,
    ) -> Result<Response<proto::PageDiffResponse>, Status> {
        let service = self.clone();
        let permit = request
            .extensions()
            .get::<Arc<crate::interaction::Permit>>()
            .cloned();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        tokio::spawn(crate::history::inherit(async move {
            let result = async {
                let token = crate::lease::token(&request);
                let link = service.state.link().await;
                let request = request.into_inner();
                let active = service.state.project.read().await;
                if active.as_ref().is_some_and(|p| !p.valid) {
                    return Err(Status::failed_precondition(
                        "工程校验失败，请先修正描述文件",
                    ));
                }
                let tree = active
                    .as_ref()
                    .and_then(|p| p.tree.as_ref())
                    .or_else(|| service.state.tree().map(Arc::as_ref))
                    .ok_or_else(|| {
                        Status::failed_precondition(
                            "没有变量清单，页对比无从取样：启动 daemon 时给 --elf 或 --a2l",
                        )
                    })?;
                let reference = u8::try_from(request.reference_page)
                    .map_err(|_| Status::invalid_argument("参考页号超出 0..=255"))?;
                let working = u8::try_from(request.working_page)
                    .map_err(|_| Status::invalid_argument("工作页号超出 0..=255"))?;
                let mode = active.as_ref().map_or(service.state.mode, |p| p.mode);

                let mut guard = link.exclusive().await?;
                let mut lease = service.authorize(token?).await?;
                crate::history::step("lease", "write");
                let original = guard.cal_page().await.map_err(to_status)?;
                let mut pending = begin_comparison(
                    &service.state.interaction,
                    permit.as_deref(),
                    &mut lease,
                    sender.is_closed(),
                )?;
                crate::history::step("execute", "diff_pages");
                let differences = guard.diff_pages(tree, reference, working, mode).await;
                let restored = guard.set_cal_page(original).await.is_ok()
                    && matches!(guard.cal_page().await, Ok(page) if page == original);
                if let Some(permit) = &permit {
                    permit.finish_batch(differences.is_ok() && restored, !restored);
                }
                crate::history::step("restore", format!("verified={restored}"));
                if !restored {
                    return Err(Status::data_loss("原标定页恢复未确认，已隔离，请人工核查"));
                }
                pending.0 = None;
                drop(guard);
                let differences = differences.map_err(to_status)?;
                crate::history::step("output", format!("differences={}", differences.len()));

                Ok(Response::new(proto::PageDiffResponse {
                    reference_page: u32::from(reference),
                    working_page: u32::from(working),
                    differences: differences
                        .into_iter()
                        .map(|difference| proto::Difference {
                            symbol: difference.symbol().to_string(),
                            address: difference.address().to_string(),
                            reference_hex: difference.left().map_or_else(String::new, spaced_hex),
                            working_hex: difference.right().map_or_else(String::new, spaced_hex),
                            in_reference: difference.left().is_some(),
                            in_working: difference.right().is_some(),
                        })
                        .collect(),
                }))
            }
            .await;
            let _ = sender.send(result);
        }));
        receiver
            .await
            .map_err(|_| Status::unknown("页比较中断，须核对当前标定页"))?
    }

    async fn list_audit(
        &self,
        request: Request<proto::Empty>,
    ) -> Result<Response<proto::AuditList>, Status> {
        let headers = request.metadata().get_all(proto::TRANSACTION_HEADER);
        let mut selectors = headers.iter();
        let filter = selectors.next().cloned();
        if selectors.next().is_some() {
            return Err(Status::invalid_argument("核查只能指定一个批次编号"));
        }
        let id = filter
            .as_ref()
            .map(|v| {
                v.to_str()
                    .ok()
                    .filter(|s| !s.is_empty() && s.len() <= 128)
                    .ok_or_else(|| Status::invalid_argument("批次编号无效"))
            })
            .transpose()?;
        let mut response = Response::new(proto::AuditList {
            entries: self.state.audit_entries(id).map_err(to_status)?,
        });
        if let Some(value) = filter {
            response
                .metadata_mut()
                .insert(proto::TRANSACTION_HEADER, value);
        }
        Ok(response)
    }

    async fn unlock(
        &self,
        request: Request<proto::Empty>,
    ) -> Result<Response<proto::UnlockResponse>, Status> {
        let token = crate::lease::token(&request);
        let link = self.state.link().await;
        let mut guard = link.exclusive().await?;
        let mut lease = self.authorize(token?).await?;
        crate::history::step("lease", "write");
        crate::history::step("execute", "unlock");
        lease.recheck()?;
        guard.unlock().await.map_err(to_status)?;
        crate::history::step("output", "unlocked");
        drop(guard);
        Ok(Response::new(proto::UnlockResponse {
            channel: link.channel().unwrap_or_default().to_owned(),
        }))
    }
}

// 直到第一次切页前，客户端消失都应撤销请求。下发后由获准的任务独立收尾。
fn begin_comparison<'a>(
    gate: &'a crate::interaction::InteractionState,
    permit: Option<&crate::interaction::Permit>,
    lease: &mut crate::lease::AuthorizedWrite<'_>,
    cancelled: bool,
) -> Result<PageRestoreGuard<'a>, Status> {
    if cancelled {
        return Err(Status::cancelled("页比较已取消"));
    }
    lease.recheck()?;
    if let Some(permit) = permit {
        permit.begin_batch(gate, None)?;
    } else {
        gate.check()?;
    }
    Ok(PageRestoreGuard(Some(gate)))
}

#[tokio::test]
async fn audit_filter_never_selects_first_of_multiple_transaction_ids() {
    use proto::write_server::Write as _;
    let service = OpenApeService::new(Arc::new(AppState::idle(Arc::new(Metrics::new()))));
    for other in ["write-a", "write-b"] {
        let mut request = Request::new(proto::Empty {});
        for id in ["write-a", other] {
            request
                .metadata_mut()
                .append(proto::TRANSACTION_HEADER, id.parse().unwrap());
        }
        assert_eq!(
            service.list_audit(request).await.unwrap_err().code(),
            tonic::Code::InvalidArgument
        );
    }
}

#[cfg(test)]
mod audit_boundaries {
    use super::*;
    #[tokio::test]
    async fn audit_filter_accepts_exactly_the_maximum_transaction_length() {
        use proto::write_server::Write as _;
        let service = OpenApeService::new(Arc::new(AppState::idle(Arc::new(Metrics::new()))));
        for size in [0, 128, 129] {
            let id = "t".repeat(size);
            let mut request = Request::new(proto::Empty {});
            request
                .metadata_mut()
                .insert(proto::TRANSACTION_HEADER, id.parse().unwrap());
            let result = service.list_audit(request).await;
            if size == 128 {
                let response = result.expect("最长批次编号");
                assert_eq!(
                    response.metadata().get(proto::TRANSACTION_HEADER).unwrap(),
                    id.as_str()
                );
                assert!(response.get_ref().entries.is_empty());
            } else {
                assert_eq!(result.unwrap_err().code(), tonic::Code::InvalidArgument);
            }
        }
    }
}
