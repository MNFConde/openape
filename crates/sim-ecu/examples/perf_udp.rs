//! M5-19 UDP 端到端基线用的 sim-ecu 进程入口。

use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use openape_diag::Metrics;
use openape_sim_ecu::{SimEcu, SimEcuConfig, serve_udp};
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
    serve_udp(
        ecu,
        socket,
        Arc::new(Metrics::new()),
        HeaderMode::Headerless,
    )
    .await?;
    Ok(())
}
