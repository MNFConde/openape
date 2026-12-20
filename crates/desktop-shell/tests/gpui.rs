//! GPUI 外壳的无窗口集成用例。
//!
//! 这些用例不引用 GPUI 类型，只按 GPUI 外壳的实际调用方式验证公开接口：
//! UI 线程负责生命周期控制，独立工作线程负责轮询和健康探测。

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use openape_desktop_shell::launch::{DaemonLauncher, DaemonSpec};
use openape_desktop_shell::supervisor::{
    Beat, Exit, Launcher, Policy, Sidecar, Supervisor, wait_healthy,
};

struct FakeChild {
    exit: Option<Exit>,
    kills: Arc<AtomicUsize>,
}

impl Sidecar for FakeChild {
    fn try_wait(&mut self) -> io::Result<Option<Exit>> {
        Ok(self.exit.take())
    }

    fn kill(&mut self) -> io::Result<()> {
        self.kills.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct FakeLauncher {
    script: VecDeque<Option<i32>>,
    kills: Arc<AtomicUsize>,
}

impl FakeLauncher {
    fn new(script: impl IntoIterator<Item = Option<i32>>, kills: Arc<AtomicUsize>) -> Self {
        Self {
            script: script.into_iter().collect(),
            kills,
        }
    }
}

impl Launcher for FakeLauncher {
    fn spawn(&mut self) -> io::Result<Box<dyn Sidecar>> {
        let exit = self
            .script
            .pop_front()
            .flatten()
            .map(|code| Exit { code: Some(code) });
        Ok(Box::new(FakeChild {
            exit,
            kills: Arc::clone(&self.kills),
        }))
    }
}

fn policy() -> Policy {
    Policy {
        max_restarts: 2,
        backoff: Duration::from_millis(100),
    }
}

struct HealthStub {
    address: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl HealthStub {
    fn start() -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let address = listener.local_addr()?.to_string();
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !worker_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut request = [0u8; 512];
                        let _ = stream.read(&mut request);
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                    Err(_) => thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        Ok(Self {
            address,
            stop,
            handle: Some(handle),
        })
    }
}

impl Drop for HealthStub {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[test]
fn gpui_host_can_build_launch_arguments_without_tauri_types() {
    let spec = DaemonSpec {
        program: PathBuf::from("app/openaped.exe"),
        address: "127.0.0.1:47711".into(),
        ui_dir: Some(PathBuf::from("app/ui")),
        passthrough: vec!["--channel".into(), "can0".into()],
        log: PathBuf::from("logs/daemon.log"),
    };
    let launcher = DaemonLauncher { spec };

    assert_eq!(
        launcher.spec.args(),
        [
            "--listen",
            "127.0.0.1:47711",
            "--static-dir",
            "app/ui",
            "--channel",
            "can0"
        ]
    );
}

#[test]
fn gpui_background_worker_reprobes_health_after_a_restart() {
    let health = HealthStub::start().expect("回环服务");
    let kills = Arc::new(AtomicUsize::new(0));
    let launcher = FakeLauncher::new([Some(1), None], Arc::clone(&kills));
    let supervisor = Arc::new(Mutex::new(Supervisor::new(launcher, policy())));
    let worker_supervisor = Arc::clone(&supervisor);
    let address = health.address.clone();
    let started = Instant::now();

    let worker = thread::spawn(move || {
        let mut sup = worker_supervisor.lock().expect("看护器锁未中毒");
        sup.start().expect("首次能起");
        let crash = sup.tick(started);
        let restart = sup.tick(started + Duration::from_millis(150));
        drop(sup);

        wait_healthy(&address, Duration::from_secs(2), Duration::from_millis(10))
            .expect("重起后应恢复健康");

        let mut sup = worker_supervisor.lock().expect("看护器锁未中毒");
        (
            crash,
            restart,
            sup.tick(started + Duration::from_millis(150)),
        )
    });

    let (crash, restart, healthy) = worker.join().expect("GPUI 工作线程正常结束");
    assert_eq!(crash, Beat::Waiting);
    assert_eq!(restart, Beat::Restarted);
    assert_eq!(healthy, Beat::Healthy);
    assert_eq!(kills.load(Ordering::SeqCst), 0);
}

#[test]
fn gpui_quit_stops_a_shared_sidecar_without_waiting_for_a_tick() {
    let kills = Arc::new(AtomicUsize::new(0));
    let launcher = FakeLauncher::new([None], Arc::clone(&kills));
    let supervisor = Arc::new(Mutex::new(Supervisor::new(launcher, policy())));
    let worker_supervisor = Arc::clone(&supervisor);
    let (first_tick_tx, first_tick_rx) = mpsc::channel();

    let worker = thread::spawn(move || {
        let first = {
            let mut sup = worker_supervisor.lock().expect("看护器锁未中毒");
            sup.start().expect("首次能起");
            sup.tick(Instant::now())
        };
        first_tick_tx.send(first).expect("主线程在等首跳");

        for _ in 0..500 {
            thread::sleep(Duration::from_millis(1));
            let beat = worker_supervisor
                .lock()
                .expect("看护器锁未中毒")
                .tick(Instant::now());
            if beat == Beat::Stopped {
                return true;
            }
        }
        false
    });

    assert_eq!(
        first_tick_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("工作线程已启动"),
        Beat::Healthy
    );

    supervisor.lock().expect("看护器锁未中毒").stop();

    assert!(
        worker.join().expect("GPUI 工作线程正常结束"),
        "退出请求必须让下一跳观察到 Stopped"
    );
    assert_eq!(kills.load(Ordering::SeqCst), 1);
    assert_eq!(
        supervisor
            .lock()
            .expect("看护器锁未中毒")
            .tick(Instant::now()),
        Beat::Stopped
    );
}
