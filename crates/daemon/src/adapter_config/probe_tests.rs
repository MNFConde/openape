use super::{AppState, OpenApeService, probe_with};
use openape_assembly::DeviceLock;
use openape_diag::Metrics;
use std::{sync::Arc, time::Duration};

#[tokio::test(start_paused = true)]
async fn slow_open_times_out_without_releasing_the_slot_or_blocking_runtime()
-> Result<(), Box<dyn std::error::Error>> {
    let service = OpenApeService::new(Arc::new(AppState::idle(Arc::new(Metrics::new()))));
    let text = "schema_version = 2\nchannel = \"probe0\"\n[adapter]\ntimeout_ms = 30000\n";
    let channel = format!("probe-timeout-{}", std::process::id());
    let name = channel.clone();
    let (finish, wait) = std::sync::mpsc::channel::<()>();
    let (started, ready) = tokio::sync::oneshot::channel();
    let slow = probe_with(&service, text, move |_| {
        let _held = DeviceLock::acquire("test", &name).map_err(|e| e.to_string())?;
        let _ = started.send(());
        wait.recv_timeout(Duration::from_secs(4))
            .map_err(|e| e.to_string())?;
        Ok("late".into())
    });
    tokio::pin!(slow);
    // 只推进到驱动任务提交，等它确实持锁后再触发超时。避免两个
    // 通知同时就绪时 select 随机选中超时分支，误判驱动未启动。
    std::future::poll_fn(|cx| {
        assert!(slow.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    ready.await?;
    tokio::time::advance(Duration::from_secs(30)).await;
    let result = slow.await;
    tokio::time::resume();
    assert!(
        !result.ok && result.message.contains("30000 ms"),
        "{}",
        result.message
    );
    assert_eq!(result.device_lock, "busy");
    assert!(DeviceLock::acquire("test", &channel).is_err());
    let duplicate = probe_with(&service, text, |_| panic!("重复打开设备")).await;
    assert!(!duplicate.ok && duplicate.message.contains("已有探测"));
    finish.send(())?;
    let slot =
        tokio::time::timeout(Duration::from_secs(2), service.state.probe_slot.acquire()).await??;
    let _held = DeviceLock::acquire("test", &channel).map_err(|e| e.to_string())?;
    drop(slot);
    Ok(())
}
