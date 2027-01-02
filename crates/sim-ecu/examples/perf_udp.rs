//! M5-19 UDP 端到端基线用的 sim-ecu 进程入口。
//!
//! M9-03.12 起还多做一件事：每 200 ms 往标准输出打一行 `STATS sent=<帧> dropped=<帧>`。
//! 固定节拍另附同进程单调时钟读数，避免用外部采样时长推算两条 STATS 的间隔。
//! 真实链路对账要区分"上游没发齐"与"内核丢了/脚本丢了"，没有上游自己的计数就
//! 只能把两者混成一个数。

use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use openape_diag::Metrics;
use openape_sim_ecu::{SimEcu, SimEcuConfig, serve_udp_scheduled};
use openape_xcp_proto::HeaderMode;

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bind = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:0".to_owned());
    let socket = Arc::new(tokio::net::UdpSocket::bind(&bind).await?);
    let address = socket.local_addr()?;
    println!("READY {address}");
    std::io::stdout().flush()?;

    let mut config = SimEcuConfig::default_ids();
    config.event_period = Duration::from_millis(1);
    let ecu = SimEcu::new(config);
    let metrics = Arc::new(Metrics::new());
    let reporter = Arc::clone(&metrics);
    let fixed_rate = std::env::args().nth(2).as_deref() == Some("--fixed-rate");
    tokio::spawn(async move {
        let origin = std::time::Instant::now();
        let mut ticker = tokio::time::interval(Duration::from_millis(200));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            let snapshot = reporter.snapshot();
            let timestamp = if fixed_rate {
                format!(" at_us={}", origin.elapsed().as_micros())
            } else {
                String::new()
            };
            // 一次 write 出一整行：管道读者不会被中间截断。
            let _ = writeln!(
                std::io::stdout(),
                "STATS sent={} dropped={}{timestamp}",
                snapshot.daq_frames_total,
                snapshot.dropped_frames_total
            );
            let _ = std::io::stdout().flush();
        }
    });
    serve_udp_scheduled(ecu, socket, metrics, HeaderMode::Headerless, fixed_rate).await?;
    Ok(())
}
