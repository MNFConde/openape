//! 周期采集与标定突发共享同一 UDP 从站和 daemon。
#![allow(clippy::expect_used)]

#[path = "support/test_server.rs"]
mod test_server;
use test_server::TestServer;

#[path = "workload/can.rs"]
mod can;
#[path = "workload/record.rs"]
mod record;
#[path = "workload/report.rs"]
mod report;
#[path = "workload/schedule.rs"]
mod schedule;
#[path = "workload/script.rs"]
mod script;
use clap::Parser;
use openape_daemon::{boot, server};
use openape_diag::Metrics;
use openape_proto::{
    self as p, calibration_client::CalibrationClient, recording_client::RecordingClient,
    session_client::SessionClient, write_lease_client::WriteLeaseClient,
};
use openape_sim_ecu::{SimEcu, SimEcuConfig, calibration};
use std::{fmt::Write as _, sync::Arc, time::Duration};
use tokio::{
    net::{TcpListener, UdpSocket},
    time::{Instant, sleep_until, timeout},
};
use tonic::{Request, transport::Channel};

const BASE: u32 = 0x2000;
const SIGNALS: usize = 600;

async fn slave(
    split: bool,
    socket: UdpSocket,
    mut start: tokio::sync::watch::Receiver<Option<Instant>>,
) {
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    calibration::install(&mut ecu);
    let mut buf = [0; 2048];
    let mut target = None;
    let mut next = Instant::now();
    let mut epoch = None;
    let mode = openape_xcp::eth::HeaderMode::Headered;
    let mut ctr = 0u16;
    let mut seq = 0u64;
    loop {
        tokio::select! {
            changed=start.changed()=> {
                if changed.is_err(){return;}
                epoch = *start.borrow_and_update();
                next=epoch.expect("采集起点");
            }
            received=socket.recv_from(&mut buf)=>{
                let (len,addr)=received.expect("接收命令");
                target=Some(addr);
                ctr=ctr.wrapping_add(1);
                let reply=mode.wrap(&ecu.handle(mode.unwrap(&buf[..len]).expect("CTO")).encode(),ctr);
                socket.send_to(&reply,addr).await.expect("回复命令");
            }
            _=sleep_until(next), if epoch.is_some()=>{
                let origin=epoch.expect("起点");
                let elapsed=next.duration_since(origin);
                let mut data=std::array::from_fn::<_,SIGNALS,_>(|i|(i as u8).wrapping_add(seq as u8));
                data[..8].copy_from_slice(&seq.to_le_bytes());
                data[8..16].copy_from_slice(&(elapsed.as_micros() as u64).to_le_bytes());
                ecu.poke(BASE,&data);
                let output=ecu.on_tick();
                assert_eq!(output.dropped,0);
                let mut packet=Vec::with_capacity(1200);
                for frame in output.frames {
                    ctr=ctr.wrapping_add(1);
                    packet.extend(mode.wrap(&frame.data,ctr));
                    if split {
                        socket.send_to(&packet,target.expect("已建链")).await.expect("单包 DTO");
                        packet.clear();
                    }
                }
                if !split {
                    socket.send_to(&packet,target.expect("已建链")).await.expect("发送 DTO");
                }
                seq+=1;
                next+=Duration::from_secs(1)/schedule::hz(elapsed.as_secs());
            }
        }
    }
}

fn signed<T>(message: T, token: &str) -> Request<T> {
    let mut req = Request::new(message);
    req.metadata_mut()
        .insert("x-openape-lease", token.parse().expect("令牌"));
    req
}

fn write(address: u32, bytes: &[u8]) -> p::WriteRequest {
    let mut hex = String::new();
    for b in bytes {
        write!(hex, "{b:02x}").expect("编码");
    }
    p::WriteRequest {
        address: format!("{address:#010x}"),
        data_hex: hex,
        len: bytes.len() as u32,
        ..Default::default()
    }
}

async fn burst(ch: Channel, round: u64) {
    let mut lease = WriteLeaseClient::new(ch.clone());
    let token = lease
        .acquire(p::ActorRequest {
            kind: "human".into(),
            name: "workload".into(),
        })
        .await
        .expect("申请写权")
        .into_inner()
        .token;
    let mut writer = CalibrationClient::new(ch.clone());
    let mut reader = SessionClient::new(ch);
    let map = calibration::big_map();
    let mut table = map.initial_raw.to_vec();
    if round.is_multiple_of(2) {
        table.reverse();
    }
    let mut mixed = Vec::new();
    for item in calibration::fixtures() {
        let mut data = item.initial_raw.to_vec();
        if round.is_multiple_of(2) {
            data.fill(0);
        }
        mixed.push(write(item.address, &data));
    }
    assert_eq!(mixed.len(), 24);
    for writes in [
        vec![write(map.address, &table)],
        vec![write(map.address + 126, &[1, 2, 3, 4])],
        mixed,
    ] {
        let response = writer
            .write_batch(signed(
                p::BatchWriteRequest {
                    writes: writes.clone(),
                },
                &token,
            ))
            .await
            .expect("批写")
            .into_inner();
        assert!(response.committed, "{}", response.failure);
        assert_eq!(response.written.len(), writes.len());
        for item in writes {
            let read = reader
                .read_memory(p::ReadRequest {
                    address: item.address,
                    len: item.len,
                })
                .await
                .expect("独立读回")
                .into_inner();
            assert_eq!(
                read.data_hex
                    .split_whitespace()
                    .collect::<String>()
                    .to_ascii_lowercase(),
                item.data_hex
            );
        }
    }
    // 第二项超出模拟 ECU 的地址空间，必须回滚已执行的第一项。
    let response = writer
        .write_batch(signed(
            p::BatchWriteRequest {
                writes: vec![write(0x7000, &[1, 2]), write(0x10000, &[3, 4])],
            },
            &token,
        ))
        .await
        .expect("注入失败")
        .into_inner();
    assert!(!response.committed && response.unrestored.is_empty());
    let restored = reader
        .read_memory(p::ReadRequest {
            address: "0x7000".into(),
            len: 2,
        })
        .await
        .expect("恢复读回")
        .into_inner();
    assert_eq!(restored.data_hex.replace(' ', ""), "0000");
    lease
        .release(signed(p::Empty {}, &token))
        .await
        .expect("释放");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_workload() {
    let seconds = std::env::var("OPENAPE_STRESS_SECONDS")
        .ok()
        .map(|v| v.parse::<u64>().expect("时长"))
        .unwrap_or(1);
    assert!((1..=14400).contains(&seconds));
    let split = std::env::var_os("OPENAPE_STRESS_SINGLE_DTO").is_some();
    let mut report = report::Report::new(seconds, split);
    let dir = std::env::temp_dir().join(format!(
        "openape-workload-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("时钟")
            .as_nanos()
    ));
    std::fs::create_dir(&dir).expect("临时目录");
    let socket = UdpSocket::bind("127.0.0.1:0").await.expect("模拟 ECU");
    let endpoint = socket.local_addr().expect("地址").to_string();
    let (begin, rx) = tokio::sync::watch::channel(None);
    let ecu = tokio::spawn(slave(split, socket, rx));
    let mut args = boot::Args::parse_from([
        "openaped",
        "--xcp-udp",
        &endpoint,
        "--xcp-udp-headered",
        "--state-dir",
        dir.to_str().expect("目录"),
    ]);
    if split && std::env::var_os("OPENAPE_STRESS_GLOBAL_CTR").is_some() {
        let path = dir.join("global-ctr.toml");
        std::fs::write(&path,format!("schema_version=1\nxcp_udp='{endpoint}'\nxcp_udp_headered=true\nxcp_udp_global_ctr=true\n")).expect("全局计数配置");
        args.config = Some(path);
    }
    args.samples = (0..SIGNALS as u32)
        .map(|i| boot::SampleSpec {
            address: BASE + i,
            len: 1,
        })
        .collect();
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("启动");
    let app = server::build_router(state.clone(), &dir.join("empty"));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("监听");
    let url = format!("http://{}", listener.local_addr().expect("地址"));
    let daemon = TestServer::start(listener, app);
    let mut client = RecordingClient::connect(url.clone()).await.expect("连接");
    let mut samples = client
        .stream_samples(p::StreamRequest {})
        .await
        .expect("订阅")
        .into_inner();
    let ch = Channel::from_shared(url)
        .expect("地址")
        .connect()
        .await
        .expect("写入通道");
    let mut can = can::CanLoad::new();
    let mut lua = script::ScriptLoad::new();
    let mut segment = 0;
    let mut recording = record::Recording::new(&dir.join("0.mf4"));
    let mut verify: Option<tokio::task::JoinHandle<()>> = None;
    let link = state.link().await;
    let capture = link.capture().expect("采集泵");
    let mut values = [0.; 700];
    let start = Instant::now();
    begin.send(Some(start)).expect("开始");
    let end = start + Duration::from_secs(seconds);
    let writes = tokio::spawn(async move {
        let mut count = 0;
        sleep_until(start + Duration::from_millis(100)).await;
        loop {
            burst(ch.clone(), count).await;
            count += 1;
            let next = start + Duration::from_secs(count * 60);
            if next >= end {
                break;
            }
            sleep_until(next).await;
        }
        count
    });
    let mut rows = 0u64;
    let mut data = Vec::with_capacity(SIGNALS);
    let mut pid = 0;
    loop {
        let sample = timeout(Duration::from_secs(5), samples.message())
            .await
            .expect("采集超时")
            .expect("样本")
            .expect("流结束");
        assert_eq!(sample.pid, pid, "行 {rows}");
        pid += 1;
        data.extend_from_slice(&sample.payload);
        if data.len() < SIGNALS {
            continue;
        }
        assert_eq!(data.len(), SIGNALS);
        assert_eq!(&data[..8], &rows.to_le_bytes());
        assert!(
            data.iter()
                .enumerate()
                .skip(16)
                .all(|(i, &b)| b == (i as u8).wrapping_add(rows as u8))
        );
        let us = u64::from_le_bytes(data[8..16].try_into().expect("采样时刻"));
        for (dst, &v) in values.iter_mut().zip(&data) {
            *dst = f64::from(v);
        }
        assert_eq!(can.tick(rows), 100);
        values[600..].copy_from_slice(&can.values);
        assert_eq!(lua.tick(us, &values), 700);
        if us / 60_000_000 > segment {
            report.flush(rows, us);
            if let Some(task) = verify.take() {
                task.await.expect("重开上一段");
            }
            let old = dir.join(format!("{segment}.mf4"));
            segment += 1;
            let prev = std::mem::replace(
                &mut recording,
                record::Recording::new(&dir.join(format!("{segment}.mf4"))),
            );
            let check = prev.seal();
            verify = Some(tokio::task::spawn_blocking(move || {
                check();
                std::fs::remove_file(old).expect("回收已核对的录制");
            }));
        }
        recording.push(us, &values);
        report.sample(
            (start.elapsed().as_micros() as u64).saturating_sub(us),
            capture.stats(),
        );
        rows += 1;
        data.clear();
        pid = 0;
        if us >= seconds * 1_000_000 && writes.is_finished() {
            report.flush(rows, us);
            break;
        }
    }
    drop(link);
    ecu.abort();
    if let Some(task) = verify {
        task.await.expect("最后一次后台重开");
    }
    recording.finish();
    let bursts = writes.await.expect("标定任务");
    assert!(rows >= seconds * 100);
    let audit = state
        .write_context()
        .expect("写入上下文")
        .audit()
        .records()
        .expect("审计");
    assert_eq!(audit.len() as u64, bursts * 28);
    assert_eq!(
        audit
            .iter()
            .filter(|row| row.actor.ends_with("(回滚)"))
            .count() as u64,
        bursts
    );
    report.emit(serde_json::json!({"verified":true,"rows":rows,"bursts":bursts,"recoveries":bursts,"audit":audit.len(),"mf4_segments":segment+1}));
    drop((samples, client));
    daemon.stop().await;
    drop(state);
    let _ = ecu.await;
    std::fs::remove_dir_all(dir).expect("清理");
}
