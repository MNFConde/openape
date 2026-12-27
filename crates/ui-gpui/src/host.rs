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
    pub project: Option<openape_desktop_source::project::Project>,
    pub restart: watch::Receiver<()>,
    guard: Option<Guard>,
}

impl Host {
    pub fn start(preferred: u16) -> io::Result<Self> {
        if preferred == 0 {
            return Err(io::Error::other("端口不能为零"));
        }
        let args: Vec<_> = std::env::args().skip(1).collect();
        let project = match args.as_slice() {
            [key, path] if key == "--workbench-project" => Some(
                openape_desktop_source::project::Project::open(std::path::Path::new(path))
                    .map_err(io::Error::other)?,
            ),
            _ => None,
        };
        let args = project.as_ref().map(|p| p.args.clone()).unwrap_or(args);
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
                project,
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
        let mut attempted = Vec::new();
        let mut next_port = || -> io::Result<u16> {
            for port in (preferred..=u16::MAX).take(8) {
                if !attempted.contains(&port) && free_port(port, 1).is_some() {
                    attempted.push(port);
                    return Ok(port);
                }
            }
            // 持有重复分配的临时端口直到选出一个新端口，避免又回到失败地址。
            let mut held = Vec::new();
            loop {
                let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
                let port = listener.local_addr()?.port();
                if !attempted.contains(&port) {
                    attempted.push(port);
                    return Ok(port);
                }
                held.push(listener);
            }
        };
        let log_path = |port| {
            std::env::temp_dir()
                .join("openape")
                .join(format!("daemon-{port}.log"))
        };
        let mut port = next_port()?;
        let mut address = format!("127.0.0.1:{port}");
        let spec = DaemonSpec {
            program,
            address: address.clone(),
            ui_dir: None,
            passthrough: args,
            log: log_path(port),
        };
        let mut supervisor = Supervisor::new(DaemonLauncher { spec }, Policy::default());
        supervisor.start()?;
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut prepared = 0;
        loop {
            let beat = supervisor.tick(Instant::now());
            if beat == Beat::GaveUp || Instant::now() >= deadline {
                supervisor.stop();
                return Err(io::Error::other(format!(
                    "daemon 启动失败，请查看 %TEMP%\\openape\\daemon-{port}.log"
                )));
            }
            // 首次就绪前端口还没有交给工作台。探测与实际绑定之间可能发生抢占，
            // 每次退避只换一次地址，沿用原重启预算。就绪后的重启保持原端口。
            if beat == Beat::Waiting && supervisor.restarts() != prepared {
                prepared = supervisor.restarts();
                if let Some(launcher) = supervisor.pending_launcher() {
                    port = next_port()?;
                    address = format!("127.0.0.1:{port}");
                    launcher.spec.address.clone_from(&address);
                    launcher.spec.log = log_path(port);
                }
            } else if beat == Beat::Healthy
                && wait_healthy(&address, Duration::ZERO, Duration::ZERO).is_ok()
                && supervisor.tick(Instant::now()) == Beat::Healthy
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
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
            project,
        })
    }

    pub fn stop(&self) {
        if let Some(guard) = &self.guard {
            guard.lock().unwrap_or_else(|e| e.into_inner()).stop();
        }
    }
}
