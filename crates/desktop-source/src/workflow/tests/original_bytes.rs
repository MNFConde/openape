//! 真实回环 daemon + UDP SimEcu。自主变值直接发生在从站内存，不借用第二份写权。
use super::*;
use openape_sim_ecu::{SimEcu, SimEcuConfig};
use openape_xcp::eth::HeaderMode;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::net::UdpSocket;

const KP: u32 = 0x2090;
const MODE: u32 = 0x2024;

struct Device {
    ecu: Arc<Mutex<SimEcu>>,
    downloads: Arc<AtomicUsize>,
    change_after_read: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Device {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Device {
    async fn start() -> (Self, Demo) {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let endpoint = socket.local_addr().unwrap().to_string();
        let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
        ecu.poke(KP, &1.5_f32.to_le_bytes());
        ecu.poke(MODE, &1_u32.to_le_bytes());
        let ecu = Arc::new(Mutex::new(ecu));
        let downloads = Arc::new(AtomicUsize::new(0));
        let change_after_read = Arc::new(AtomicBool::new(false));
        let armed = change_after_read.clone();
        let device = ecu.clone();
        let count = downloads.clone();
        let task = tokio::spawn(async move {
            let mut buffer = [0; 2048];
            loop {
                let (len, peer) = socket.recv_from(&mut buffer).await.unwrap();
                let message = HeaderMode::Headerless.unwrap(&buffer[..len]).unwrap();
                if matches!(message.first(), Some(0xf0 | 0xed)) {
                    count.fetch_add(1, Ordering::SeqCst);
                }
                let reply = {
                    let mut ecu = device.lock().unwrap();
                    let reply = ecu.handle(message).encode();
                    // 先冻结旧值应答，再改从站内存，下一次逐项重读必须看到变化。
                    if matches!(message.first(), Some(0xf4 | 0xf5))
                        && armed.swap(false, Ordering::SeqCst)
                    {
                        ecu.poke(KP, &1.75_f32.to_le_bytes());
                    }
                    reply
                };
                socket
                    .send_to(&HeaderMode::Headerless.wrap(&reply, 0), peer)
                    .await
                    .unwrap();
            }
        });
        let fixture = Self {
            ecu,
            downloads,
            change_after_read,
            task,
        };
        let demo = Demo::with_device(None, Some(endpoint)).await;
        (fixture, demo)
    }

    fn change(&self) {
        self.ecu.lock().unwrap().poke(KP, &1.75_f32.to_le_bytes());
    }
    fn assert_untouched(&self) {
        assert_eq!(self.downloads.load(Ordering::SeqCst), 0);
        let ecu = self.ecu.lock().unwrap();
        assert_eq!(ecu.peek(KP, 4), 1.75_f32.to_le_bytes());
        assert_eq!(ecu.peek(MODE, 4), 1_u32.to_le_bytes());
    }
}

#[tokio::test]
async fn ecu_drift_before_and_after_final_approval_never_downloads() {
    for early in [true, false] {
        let (device, demo) = Device::start().await;
        let mut editor = demo.editor().await;
        let store = Store::open(&demo.dir).unwrap();
        let gate = safety();
        let current = inputs_for(&editor);
        let mut trial = run(&mut editor, &store, &gate);
        measured(&mut trial);
        if early {
            device.change();
        }
        confirm(&mut trial);
        let result = trial
            .execute(async {
                // 已完成客户端重读和 Prepare，模拟第二次握手期间自主变值。
                assert!(!early, "客户端原值复查应先行拒绝");
                device.change();
                Some(current)
            })
            .await;
        assert!(matches!(result, Err(Error::Editor(_))));
        assert_eq!(
            trial.write_state(),
            if early {
                WriteState::NotSent
            } else {
                WriteState::Rejected
            }
        );
        drop(trial);
        store.ensure_clear().unwrap();
        device.assert_untouched();
        assert_eq!(demo.audits().await, 0);
        editor.release_workflow().await.unwrap();
        drop(store);
        demo.stop().await;
    }
}

#[tokio::test]
async fn bound_batch_checks_every_original_before_first_download_and_keeps_legacy_rpc() {
    let (device, demo) = Device::start().await;
    let mut editor = Editor::new(demo.port).with_required_originals();
    editor.run(Action::Acquire).await.unwrap();
    editor
        .run(Action::Read("cal_mode cal_kp".into()))
        .await
        .unwrap();
    let error = editor
        .commit_checked_detailed("cal_mode = 2\ncal_kp = 2.5".into(), async {
            device.change();
            Ok(())
        })
        .await
        .unwrap_err();
    assert_eq!(
        error.diagnostic().unwrap().execution(),
        openape_diag::ExecutionState::Rejected
    );
    device.assert_untouched();
    assert_eq!(demo.audits().await, 0);
    editor
        .run(Action::Read("cal_mode cal_kp".into()))
        .await
        .unwrap();
    editor
        .run(Action::Commit("cal_mode = 2\ncal_kp = 2.5".into()))
        .await
        .unwrap();
    assert_eq!(demo.audits().await, 2);
    editor.run(Action::Release).await.unwrap();
    let mut legacy = Editor::new(demo.port);
    legacy.run(Action::Acquire).await.unwrap();
    legacy.run(Action::Read("cal_kp".into())).await.unwrap();
    legacy
        .run(Action::Commit("cal_kp = 1.5".into()))
        .await
        .unwrap();
    assert_eq!(demo.audits().await, 3);
    assert_eq!(
        device.ecu.lock().unwrap().peek(KP, 4),
        1.5_f32.to_le_bytes()
    );
    legacy.run(Action::Release).await.unwrap();
    demo.stop().await;
}

#[tokio::test]
async fn drift_after_daemon_snapshot_is_rejected_by_per_item_read() {
    let (device, demo) = Device::start().await;
    let mut editor = demo.editor().await;
    let store = Store::open(&demo.dir).unwrap();
    let gate = safety();
    let current = inputs_for(&editor);
    let mut trial = run(&mut editor, &store, &gate);
    measured(&mut trial);
    confirm(&mut trial);
    let result = trial
        .execute(async {
            device.change_after_read.store(true, Ordering::SeqCst);
            Some(current)
        })
        .await;
    assert!(matches!(result, Err(Error::Editor(_))));
    assert_eq!(trial.write_state(), WriteState::Rejected);
    assert!(!device.change_after_read.load(Ordering::SeqCst));
    let report = trial.report().unwrap();
    let refusal = &report["rejection"];
    assert_eq!(refusal["reference"], trial.task());
    assert_eq!(refusal["recovery"], "not_required");
    assert!(
        refusal["batch"]["id"]
            .as_str()
            .unwrap()
            .ends_with(&format!("-ref-{}", trial.task()))
    );
    assert_eq!(refusal["batch"]["sha256"].as_str().unwrap().len(), 64);
    drop(trial);
    store.ensure_clear().unwrap();
    device.assert_untouched();
    assert_eq!(demo.audits().await, 0);
    editor.release_workflow().await.unwrap();
    drop(store);
    demo.stop().await;
}
