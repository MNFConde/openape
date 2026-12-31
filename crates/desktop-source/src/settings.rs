//! 面板操作只在显式请求时发送一次，任何写操作超时都不重试。
use openape_proto::{
    self as p, catalog_client::CatalogClient, configuration_client::ConfigurationClient,
    control_client::ControlClient, project_loader_client::ProjectLoaderClient,
};
use std::{collections::HashMap, time::Duration};
use tonic::transport::Endpoint;

/// 仅由审批界面绑定本机资源的控制请求。
#[derive(Clone, PartialEq, Eq)]
pub enum ControlRequest {
    /// 直接操作。
    Action(Action),
    /// 复用本机草稿，协议不接收文档。
    ApplyDraft,
    /// 仅允许切换人工事先查询过的事件目录。
    Switch {
        /// 列表序号。
        list: usize,
        /// 原事件。
        expected: u32,
        /// 新事件。
        event: u32,
    },
}

/// 桌面操作，不暴露协议类型。
#[derive(Clone, PartialEq, Eq)]
pub enum Action {
    /// 只读刷新。
    Inspect,
    /// 重载启动参数指定的工程。
    Load,
    /// 按当前配置连接。
    Connect,
    /// 断开当前会话。
    Disconnect,
    /// 整体替换配置文档。
    Configure(String),
    /// 按指定事件替换采集列表。
    Capture {
        /// XCP 事件号。
        event: u16,
        /// 事件预分频。
        divider: u8,
        /// 全量替换的观测量。
        ids: Vec<String>,
    },
}

/// 只保留界面需要的工程信息。
#[derive(Default)]
pub struct Details {
    /// 显示别名。
    pub alias: String,
    /// 物理单位。
    pub unit: String,
    /// 工程说明。
    pub meaning: String,
    /// 工程声明周期，零表示未知。
    pub period_us: u32,
    /// 原始整数的枚举文本。
    pub labels: HashMap<i64, String>,
}

/// 操作后的工程与连接配置。
#[derive(Default)]
pub struct Snapshot {
    /// 操作回执及当前配置。
    pub summary: String,
    /// 按观测量 ID 索引。
    pub signals: HashMap<String, Details>,
    /// 按标定量 ID 索引，用于导入后的本地绑定与展示。
    pub characteristics: HashMap<String, Details>,
    /// 当前配置默认 DAQ 事件；越界或读取失败时为空。
    pub event: Option<u16>,
}

/// 读取失败独立呈现，避免让用户误以为前面的控制请求需要重发。
pub async fn execute(port: u16, action: Action) -> Result<Snapshot, String> {
    run(port, action).await.map_err(|e| e.to_string())
}

async fn run(
    port: u16,
    action: Action,
) -> Result<Snapshot, Box<dyn std::error::Error + Send + Sync>> {
    let channel = Endpoint::from_shared(format!("http://127.0.0.1:{port}"))?
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(10))
        .connect()
        .await
        .map_err(|e| format!("无法连接本机服务 127.0.0.1:{port}：{e}"))?;
    let mut config = ConfigurationClient::new(channel.clone());
    let mut control = ControlClient::new(channel.clone());
    let empty = p::Empty {};
    let result = match action {
        Action::Inspect => "",
        Action::Load => {
            ProjectLoaderClient::new(channel.clone())
                .load_project(empty)
                .await?;
            "工程已装载"
        }
        Action::Connect => {
            control.connect_ecu(empty).await?;
            "已连接"
        }
        Action::Disconnect => {
            control.disconnect(empty).await?;
            "已断开"
        }
        Action::Configure(toml) => {
            if toml.trim().is_empty() {
                return Err("配置内容为空".into());
            }
            config.set_config(p::ConfigDocument { toml }).await?;
            "配置已替换"
        }
        Action::Capture {
            event,
            divider,
            ids,
        } => {
            if divider == 0 || ids.is_empty() {
                return Err("请选量并指定非零预分频".into());
            }
            control
                .set_capture(p::CaptureRequest {
                    lists: vec![p::CaptureList {
                        event: event.into(),
                        prescaler: divider.into(),
                        measurement_ids: ids,
                    }],
                })
                .await?;
            "采集列表已替换"
        }
    };
    let mut snapshot = Snapshot::default();
    let connection = match config.get_config(empty).await {
        Ok(response) => {
            let c = response.into_inner();
            snapshot.event = u16::try_from(c.daq_event).ok();
            format!(
                "{} {} {} · 默认事件 {} · 地址扩展 {}",
                c.backend, c.channel, c.xcp_udp, c.daq_event, c.address_extension
            )
        }
        Err(e) => format!("无法读取配置：{}", e.message()),
    };
    let project = match CatalogClient::new(channel.clone())
        .list_measurements(empty)
        .await
    {
        Ok(response) => {
            for v in response.into_inner().items {
                snapshot.signals.insert(
                    v.id,
                    Details {
                        alias: v.alias,
                        unit: v.unit,
                        meaning: v.meaning,
                        period_us: v.default_period_us,
                        labels: v.values.into_iter().map(|l| (l.raw, l.label)).collect(),
                    },
                );
            }
            format!("工程观测量 {}", snapshot.signals.len())
        }
        Err(e) => format!("无法读取工程：{}", e.message()),
    };
    if let Ok(response) = CatalogClient::new(channel)
        .list_characteristics(p::Empty {})
        .await
    {
        for v in response.into_inner().items {
            snapshot.characteristics.insert(
                v.id,
                Details {
                    alias: v.alias,
                    unit: v.unit,
                    meaning: v.meaning,
                    period_us: v.default_period_us,
                    labels: v.values.into_iter().map(|l| (l.raw, l.label)).collect(),
                },
            );
        }
    }
    snapshot.summary = format!("{result}  {connection}  ·  {project}");
    Ok(snapshot)
}

impl Details {
    /// 枚举只精确匹配整数，分数值不截断。
    pub fn description(&self, raw: openape_workbench::Raw) -> &str {
        use openape_workbench::Raw;
        let key = match raw {
            Raw::Can(n) => n,
            Raw::Daq(x)
                if x.fract() == 0.0
                    && (-9223372036854775808.0..9223372036854775808.0).contains(&x) =>
            {
                x as i64
            }
            Raw::Daq(_) => return &self.meaning,
        };
        self.labels.get(&key).unwrap_or(&self.meaning)
    }
}

#[test]
fn description_matches_only_exact_values() {
    use openape_workbench::Raw;
    let details = Details {
        meaning: "状态".into(),
        labels: [(1, "开".into()), (i64::MAX, "上限".into())].into(),
        ..Default::default()
    };
    assert_eq!(details.description(Raw::Can(i64::MAX)), "上限");
    assert_eq!(details.description(Raw::Daq(1.)), "开");
    for x in [1.5, 2., f64::NAN, 9223372036854775808.0] {
        assert_eq!(details.description(Raw::Daq(x)), "状态");
    }
}

/// 只连接本机 sidecar。更新交互状态前必须同时获得最新连接报告。
pub async fn access(port: u16) -> openape_workbench::Access {
    use openape_workbench::Access;
    let Ok(mut client) = interaction(port).await else {
        return Access::Unknown;
    };
    let Ok(reply) = client.get_holder(p::Empty {}).await else {
        return Access::Unknown;
    };
    let info = reply.into_inner();
    if info.actor.is_empty() {
        Access::Free
    } else {
        Access::Held(info.actor, info.remaining_ms.div_ceil(1000))
    }
}

async fn interaction(
    port: u16,
) -> Result<p::interaction_client::InteractionClient<tonic::transport::Channel>, String> {
    let channel = Endpoint::from_shared(format!("http://127.0.0.1:{port}"))
        .map_err(|e| e.to_string())?
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(3))
        .connect()
        .await
        .map_err(|e| e.to_string())?;
    p::session_client::SessionClient::new(channel.clone())
        .get_session(p::Empty {})
        .await
        .map_err(|e| e.to_string())?;
    Ok(p::interaction_client::InteractionClient::new(channel))
}

/// 人工确认后终止独占会话并归还交互权。操作员随后仍须独立申请写权。
pub async fn return_to_manual(port: u16, owner: String) -> Result<(), String> {
    let mut client = interaction(port).await?;
    let (_, session) = owner.rsplit_once('@').ok_or("缺少接管会话标识")?;
    let mut request = tonic::Request::new(p::ActorRequest {
        kind: "human".into(),
        name: "desktop".into(),
    });
    request.metadata_mut().insert(
        "x-openape-expected-session",
        session.parse().map_err(|_| "接管会话标识无效")?,
    );
    let grant = client
        .take_over(request)
        .await
        .map_err(|e| e.message().to_owned())?
        .into_inner();
    let mut req = tonic::Request::new(p::Empty {});
    let mut token = tonic::metadata::MetadataValue::try_from(grant.token.as_str())
        .map_err(|_| "无效交互凭据")?;
    token.set_sensitive(true);
    req.metadata_mut().insert("x-openape-interaction", token);
    client
        .release(req)
        .await
        .map_err(|e| e.message().to_owned())?;
    Ok(())
}

/// 事件切换只使用查询得到的同代列表和名称。
#[derive(Clone, Default, PartialEq, Eq)]
pub struct EventDirectory {
    /// 当前列表绑定的事件号。
    pub lists: Vec<u32>,
    /// 可用于 DAQ 的事件号、名称和列表上限。
    pub options: Vec<(u32, String, u32)>,
    token: Vec<u8>,
}

impl EventDirectory {
    /// 显式查询或切换后刷新，绝不自动重发切换请求。
    pub async fn fetch(port: u16, change: Option<(Self, usize, u32)>) -> Result<Self, String> {
        let endpoint =
            Endpoint::from_shared(format!("http://127.0.0.1:{port}")).map_err(|e| e.to_string())?;
        let channel = endpoint
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .connect()
            .await
            .map_err(|e| e.to_string())?;
        let mut client = p::daq_events_client::DaqEventsClient::new(channel);
        let switched = change.is_some();
        if let Some((directory, list, event)) = change {
            let (_, name, limit) = directory
                .options
                .iter()
                .find(|(id, _, _)| *id == event)
                .ok_or("事件不可用")?;
            let current = directory.lists.get(list).ok_or("列表不存在")?;
            if *current == event {
                return Ok(directory);
            }
            if directory.lists.iter().filter(|&&id| id == event).count() >= *limit as usize {
                return Err("目标事件列表已满".into());
            }
            client
                .switch(p::EventSwitch {
                    list_index: list as u32,
                    event,
                    name: name.clone(),
                    layout_token: directory.token,
                })
                .await
                .map_err(|e| format!("请查询后核对事件。{}", e.message()))?;
        }
        let reply = client
            .query(p::Empty {})
            .await
            .map_err(|e| {
                if switched {
                    format!("已切换，目录刷新失败。{}", e.message())
                } else {
                    e.message().to_owned()
                }
            })?
            .into_inner();
        Ok(Self {
            lists: reply.list_events,
            token: reply.layout_token,
            options: reply
                .events
                .into_iter()
                .filter(|e| e.properties & 4 != 0 && !e.name.is_empty() && e.max_lists > 0)
                .map(|e| (e.index, e.name, e.max_lists))
                .collect(),
        })
    }
}
