//! 面板操作只在显式请求时发送一次，任何写操作超时都不重试。
use openape_proto::{
    self as p, catalog_client::CatalogClient, configuration_client::ConfigurationClient,
    control_client::ControlClient, project_loader_client::ProjectLoaderClient,
};
use std::{collections::HashMap, time::Duration};
use tonic::transport::Endpoint;

/// 桌面操作，不暴露协议类型。
#[derive(Clone)]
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
    /// 按信号 ID 索引。
    pub signals: HashMap<String, Details>,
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
            format!(
                "{} {} {} · 默认事件 {} · 地址扩展 {}",
                c.backend, c.channel, c.xcp_udp, c.daq_event, c.address_extension
            )
        }
        Err(e) => format!("无法读取配置：{}", e.message()),
    };
    let project = match CatalogClient::new(channel).list_measurements(empty).await {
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
