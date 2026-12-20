//! 导出 GUI 选型共用的演示输入。
use clap::Parser;
use openape_daemon::boot::{self, Args};
use openape_diag::Metrics;
use std::{sync::Arc, time::Duration};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    assert!(args.demo);
    let state = boot::build_state(&args, Arc::new(Metrics::new())).await?;
    let link = state.link().await;
    let mut reader = link.capture().ok_or("no capture")?.stream().subscribe();
    for _ in 0..1024 {
        let sample = tokio::time::timeout(Duration::from_secs(2), reader.recv())
            .await?
            .ok_or("closed")?;
        assert_eq!(sample.pid, 0);
        let flags = u16::from_le_bytes([sample.payload[0], sample.payload[1]]);
        println!("{}", (f32::from(flags) - 100.) / 900.);
    }
    Ok(())
}
