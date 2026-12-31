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
                let (target, data) = resolve_target(tree, &request.symbol, address, &request)?;
                if target.address() != address {
                    return Err(Status::invalid_argument(format!(
                        "符号 {} 在 {address} 上不存在：它记录的首地址是 {}",
                        target.symbol(),
                        target.address()
                    )));
                }

                let mut guard = link.exclusive().await?;
                let (_lease, actor) = self.authorize(token?).await?;
                crate::history::step("execute", format!("write lease bytes={}", data.len()));
                let written = guard
                    .write_one(&target, &data, &context.with_actor(actor))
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
        let mut guard = link.exclusive().await?;
        let (_lease, _actor) = self.authorize(token?).await?;
        if let Some(expected) = expected
            && guard.cal_page().await.map_err(to_status)? != expected
        {
            return Err(Status::aborted("标定页基线已变化，未切换"));
        }
        guard.set_cal_page(page).await.map_err(to_status)?;
        let actual = guard.cal_page().await.map_err(to_status)?;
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
        tokio::spawn(async move {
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
                let (_lease, _actor) = service.authorize(token?).await?;
                let original = guard.cal_page().await.map_err(to_status)?;
                // 直到第一次切页前，客户端消失都应撤销请求。下发后由获准的任务独立收尾。
                if sender.is_closed() {
                    return Err(Status::cancelled("页比较已取消"));
                }
                if let Some(permit) = &permit {
                    permit.begin_batch(&service.state.interaction, None)?;
                } else {
                    service.state.interaction.check()?;
                }
                let mut pending = PageRestoreGuard(Some(&service.state.interaction));
                let differences = guard.diff_pages(tree, reference, working, mode).await;
                let restored = guard.set_cal_page(original).await.is_ok()
                    && matches!(guard.cal_page().await, Ok(page) if page == original);
                if let Some(permit) = &permit {
                    permit.finish_batch(differences.is_ok() && restored, !restored);
                }
                if !restored {
                    return Err(Status::data_loss("原标定页恢复未确认，已隔离，请人工核查"));
                }
                pending.0 = None;
                drop(guard);
                let differences = differences.map_err(to_status)?;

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
        });
        receiver
            .await
            .map_err(|_| Status::unknown("页比较中断，须核对当前标定页"))?
    }

    async fn list_audit(
        &self,
        request: Request<proto::Empty>,
    ) -> Result<Response<proto::AuditList>, Status> {
        let filter = request.metadata().get(proto::TRANSACTION_HEADER).cloned();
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
        let (_lease, _actor) = self.authorize(token?).await?;
        guard.unlock().await.map_err(to_status)?;
        drop(guard);
        Ok(Response::new(proto::UnlockResponse {
            channel: link.channel().unwrap_or_default().to_owned(),
        }))
    }
}
