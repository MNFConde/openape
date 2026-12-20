//! 只监护自己启动的进程。复用外部 daemon 时不获得其生命周期控制权。
use openape_desktop_shell::{
    launch::{DaemonLauncher, DaemonSpec},
    paths::find_daemon,
    supervisor::{Beat, Policy, Supervisor, free_port, wait_healthy},
};
use std::{
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::watch;

type Guard = Arc<Mutex<Supervisor<DaemonLauncher>>>;

#[derive(Clone)]
pub(crate) struct Host {
    pub port: u16,
    pub restart: watch::Receiver<()>,
    guard: Option<Guard>,
}

impl Host {
    pub fn start(preferred: u16) -> io::Result<Self> {
        if preferred == 0 {
            return Err(io::Error::other("端口不能为零"));
        }
        let args: Vec<_> = std::env::args().skip(1).collect();
        let (ready, restart) = watch::channel(());
        if args.is_empty()
            && wait_healthy(
                &format!("127.0.0.1:{preferred}"),
                Duration::ZERO,
                Duration::ZERO,
            )
            .is_ok()
        {
            return Ok(Self {
                port: preferred,
                restart,
                guard: None,
            });
        }
        let exe = std::env::current_exe()?;
        let dir = exe
            .parent()
            .ok_or_else(|| io::Error::other("无法定位程序目录"))?;
        let program = std::env::var_os("OPENAPE_DAEMON")
            .map(PathBuf::from)
            .or_else(|| find_daemon(dir))
            .ok_or_else(|| io::Error::other("找不到 openaped.exe，请检查安装目录"))?;
        let port = match free_port(preferred, 8) {
            Some(port) => port,
            None => std::net::TcpListener::bind(("127.0.0.1", 0))?
                .local_addr()?
                .port(),
        };
        let address = format!("127.0.0.1:{port}");
        let log = std::env::temp_dir()
            .join("openape")
            .join(format!("daemon-{port}.log"));
        let spec = DaemonSpec {
            program,
            address: address.clone(),
            ui_dir: None,
            passthrough: args,
            log,
        };
        let mut supervisor = Supervisor::new(DaemonLauncher { spec }, Policy::default());
        supervisor.start()?;
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if wait_healthy(&address, Duration::ZERO, Duration::ZERO).is_ok() {
                break;
            } else if supervisor.tick(Instant::now()) == Beat::GaveUp || Instant::now() >= deadline
            {
                supervisor.stop();
                return Err(io::Error::other(format!(
                    "daemon 启动失败，请查看 %TEMP%\\openape\\daemon-{port}.log"
                )));
            } else {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        let guard = Arc::new(Mutex::new(supervisor));
        let worker = guard.clone();
        std::thread::spawn(move || {
            let mut probing = false;
            loop {
                std::thread::sleep(Duration::from_millis(250));
                let beat = worker
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .tick(Instant::now());
                match beat {
                    Beat::Stopped | Beat::GaveUp => break,
                    Beat::Restarted => probing = true,
                    Beat::Waiting => continue,
                    Beat::Healthy => {}
                }
                if probing && wait_healthy(&address, Duration::ZERO, Duration::ZERO).is_ok() {
                    ready.send_replace(());
                    probing = false;
                }
            }
        });
        Ok(Self {
            port,
            restart,
            guard: Some(guard),
        })
    }

    pub fn stop(&self) {
        if let Some(guard) = &self.guard {
            guard.lock().unwrap_or_else(|e| e.into_inner()).stop();
        }
    }
}
