//! 事件目录属于一次连接。只有列表和连接仍匹配时才允许切换。
use crate::service::{AppState, Link, OpenApeService, to_status};
use openape_proto as p;
use openape_session::Session;
use sha2::{Digest, Sha256};
use tonic::{Request, Response, Status};

fn token(state: &AppState, link: &Link, session: &Session) -> Vec<u8> {
    let epoch = link.events().metadata().epoch().get();
    // 不透明的乐观并发标记，仅在同一进程内比较。
    Sha256::digest(format!(
        "{:?}:{epoch}:{:?}",
        state.instance(),
        session.active_lists()
    ))
    .to_vec()
}

#[tonic::async_trait]
impl p::daq_events_server::DaqEvents for OpenApeService {
    async fn query(&self, _: Request<p::Empty>) -> Result<Response<p::EventDirectory>, Status> {
        let link = self.state.link().await;
        let mut gate = link.exclusive().await?;
        self.state.interaction.check()?;
        let events = gate
            .daq_events()
            .await
            .map_err(to_status)?
            .into_iter()
            .map(|event| p::EventOption {
                index: event.index.into(),
                name: event.name,
                properties: event.properties.into(),
                max_lists: event.max_daq_lists.into(),
            })
            .collect();
        let list_events = gate
            .active_lists()
            .unwrap_or_default()
            .iter()
            .map(|list| u32::from(list.event))
            .collect();
        Ok(Response::new(p::EventDirectory {
            events,
            list_events,
            layout_token: token(&self.state, &link, &gate),
        }))
    }

    async fn switch(
        &self,
        request: Request<p::EventSwitch>,
    ) -> Result<Response<p::SessionReport>, Status> {
        self.state
            .interaction
            .once("switch_event", request, |request| async move {
                let req = request.into_inner();
                let index = u16::try_from(req.list_index)
                    .map_err(|_| Status::invalid_argument("DAQ 列表号越界"))?;
                let target =
                    u16::try_from(req.event).map_err(|_| Status::invalid_argument("事件号越界"))?;
                let link = self.state.link().await;
                let mut gate = link.exclusive().await?;
                self.state.interaction.check()?;
                if req.layout_token != token(&self.state, &link, &gate) {
                    return Err(Status::failed_precondition(
                        "连接或列表已改变，请重新查询事件",
                    ));
                }
                let previous = gate
                    .active_lists()
                    .and_then(|lists| lists.get(usize::from(index)))
                    .ok_or_else(|| Status::invalid_argument("DAQ 列表不存在"))?
                    .event;
                gate.switch_event(index, previous, target, &req.name)
                    .await
                    .map_err(to_status)?;
                Ok(Response::new(link.report()))
            })
            .await
    }
}
