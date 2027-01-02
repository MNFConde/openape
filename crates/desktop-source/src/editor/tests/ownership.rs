//! 只响应页比较与归还，任何意外的主动操作都让测试失败。
use super::*;
use p::{write_lease_server::WriteLeaseServer, write_server::WriteServer};
use tokio::sync::mpsc;
use tonic::{Response, Status};

#[derive(Clone)]
struct Peer(mpsc::UnboundedSender<String>);

#[tonic::async_trait]
impl p::write_lease_server::WriteLease for Peer {
    async fn release(&self, request: Request<p::Empty>) -> Result<Response<p::Empty>, Status> {
        let token = request
            .metadata()
            .get(LEASE_HEADER)
            .unwrap()
            .to_str()
            .unwrap();
        self.0.send(token.to_owned()).unwrap();
        Ok(Response::new(p::Empty {}))
    }

    async fn get_holder(&self, _: Request<p::Empty>) -> Result<Response<p::LeaseHolder>, Status> {
        unreachable!()
    }

    async fn acquire(
        &self,
        _: Request<p::ActorRequest>,
    ) -> Result<Response<p::LeaseGrant>, Status> {
        unreachable!()
    }

    async fn take_over(
        &self,
        _: Request<p::ActorRequest>,
    ) -> Result<Response<p::LeaseGrant>, Status> {
        unreachable!()
    }
}

#[tonic::async_trait]
impl p::write_server::Write for Peer {
    async fn get_cal_page(
        &self,
        _: Request<p::Empty>,
    ) -> Result<Response<p::CalPageResponse>, Status> {
        let mut reply = Response::new(p::CalPageResponse::default());
        reply.metadata_mut().insert(
            "x-openape-page-restore",
            MetadataValue::from_static("verified-v1"),
        );
        Ok(reply)
    }

    async fn diff_pages(
        &self,
        request: Request<p::PageDiffRequest>,
    ) -> Result<Response<p::PageDiffResponse>, Status> {
        assert_eq!(request.metadata().get(LEASE_HEADER).unwrap(), "test-lease");
        Ok(Response::new(p::PageDiffResponse {
            reference_page: 0,
            working_page: 1,
            differences: vec![],
        }))
    }

    async fn write_memory(
        &self,
        _: Request<p::WriteRequest>,
    ) -> Result<Response<p::WriteResponse>, Status> {
        unreachable!()
    }

    async fn set_cal_page(
        &self,
        _: Request<p::SetCalPageRequest>,
    ) -> Result<Response<p::CalPageResponse>, Status> {
        unreachable!()
    }

    async fn list_audit(&self, _: Request<p::Empty>) -> Result<Response<p::AuditList>, Status> {
        unreachable!()
    }

    async fn unlock(&self, _: Request<p::Empty>) -> Result<Response<p::UnlockResponse>, Status> {
        unreachable!()
    }
}

#[tokio::test]
async fn mismatched_page_receipts_are_unknown_and_abandoned_editor_releases_its_lease() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut editor = staged_editor();
    editor.port = listener.local_addr().unwrap().port();
    let (tx, mut released) = mpsc::unbounded_channel();
    let peer = Peer(tx);
    let task = tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(WriteServer::new(peer.clone()))
            .add_service(WriteLeaseServer::new(peer))
            .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener)),
    );
    assert!(editor.diff_pages_detailed(0, 1).await.is_ok());
    for (reference, working) in [(0, 2), (2, 1)] {
        assert!(matches!(
            editor.diff_pages_detailed(reference, working).await,
            Err(PageDiffFailure::RestoreUnknown)
        ));
    }
    assert!(released.try_recv().is_err());
    drop(EditorLease::new(editor));
    let token = tokio::time::timeout(std::time::Duration::from_secs(5), released.recv())
        .await
        .unwrap();
    assert_eq!(token.as_deref(), Some("test-lease"));
    task.abort();
    let _ = task.await;
}
