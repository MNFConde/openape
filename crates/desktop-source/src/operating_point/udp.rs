//! 真实回环 UDP 从站到工作台和 MF4。沿用 udp_pause 的 ELF/A2L 信号与回环服务。
use super::*;
use crate::test_server;
use crate::{
    recording::{live::Recorder, open_playback},
    subscribe_segmented,
};
use openape_daemon::boot::{self, Args, SampleSpec};
use openape_diag::Metrics;
use openape_sim_ecu::{SimEcu, SimEcuConfig, calibration, serve_udp};
use openape_workbench::{Event, Workbench};
use openape_xcp::eth::HeaderMode;
use std::{path::Path, sync::Arc, time::Duration};
use tokio::{net::UdpSocket, sync::mpsc::Receiver};

const RPM: &str = "xcp:obs_rpm";
const FLAGS: &str = "xcp:obs_flags";

fn config(root: &Path, endpoint: String) -> Args {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    Args {
        listen: "127.0.0.1:0".into(),
        xcp_udp: Some(endpoint),
        xcp_udp_headered: false,
        samples: vec![
            SampleSpec {
                address: 0x403c,
                len: 2,
            },
            SampleSpec {
                address: 0x4040,
                len: 4,
            },
        ],
        state_dir: Some(root.join("state")),
        static_dir: root.join("static"),
        elf: Some(fixtures.join("elf/test.elf")),
        a2l: Some(fixtures.join("a2l/elf-export-golden.a2l")),
        backend: None,
        config: None,
        demo: false,
        dbc: None,
        channel: None,
        replay: None,
        dto_header: None,
        socketcand: None,
        socketcand_channel: None,
        tx_id: None,
        rx_id: None,
        daq_event: None,
        address_extension: None,
        daq_timestamp: false,
        script: None,
        script_report: None,
        script_worker: None,
        script_tick_us: 5000,
        script_stateful: false,
        script_lease: None,
        script_actor: "script:point-test".into(),
        quirk_file: None,
        print_config: false,
    }
}

async fn batch(
    rx: &mut Receiver<Option<Event>>,
    data: &mut Workbench,
    mut capture: Option<(&mut Stream, &mut Recorder)>,
) -> u64 {
    let mut times = [None; 2];
    loop {
        let Some(event) = rx.recv().await.unwrap() else {
            if let Some((stream, _)) = &mut capture {
                stream.gap()
            }
            continue;
        };
        if let Event::Value(id, p) = &event {
            let i = match id.as_str() {
                RPM => 0,
                FLAGS => 1,
                _ => panic!("unexpected DAQ signal"),
            };
            assert_eq!(p.value, [2500., 25.][i]);
            times[i] = Some(p.time_us);
            if let Some((stream, rec)) = &mut capture {
                rec.observe(&event);
                if !rec.paused() {
                    stream.observe(id, *p);
                }
            }
        }
        let done = matches!(event, Event::DaqReceived);
        assert!(!matches!(event, Event::End | Event::Failed(_)));
        data.apply(event);
        if done {
            assert_eq!(times[0], times[1]);
            return times[0].unwrap();
        }
    }
}

async fn reconcile(port: u16, root: &Path) {
    let mut data = Workbench::new(64.try_into().unwrap());
    let mut rx = subscribe_segmented(port, vec![]);
    batch(&mut rx, &mut data, None).await;
    let bind = Request::Bind {
        sheet: 0,
        x: 0,
        y: Some(1),
        x_axis: 1,
        y_axis: Some(2),
    };
    assert_eq!(bound_axes(&bind, &data), Err(Rejection::Binding));
    assert!(data.toggle(RPM) && data.toggle(FLAGS));
    let axes = bound_axes(&bind, &data).unwrap();
    assert_eq!(axes, [(RPM.to_owned(), 1), (FLAGS.to_owned(), 2)]);
    let map = calibration::fixture("cal_map_f32").unwrap();
    let axis = |i: usize| {
        calibration::fixture(map.axes[i])
            .unwrap()
            .initial_physical_values()
            .unwrap()
    };
    let grid = Grid::new(map.dims, &axis(1), Some(&axis(0))).unwrap();
    let create = || Stream::new(grid.clone(), &axes[0].0, Some(&axes[1].0)).unwrap();
    let mut live = create();
    let mut rec = Recorder::start(root.join("capture"), data.selected()).unwrap();
    let mut times = [0; 8];
    for (i, t) in times.iter_mut().enumerate() {
        if matches!(i, 3 | 5) {
            rec.toggle_pause();
            live.gap();
        }
        *t = batch(&mut rx, &mut data, Some((&mut live, &mut rec))).await;
        if rec.paused() {
            assert_eq!(live.position(), None)
        } else {
            assert_eq!(live.position().unwrap().cell, Cell::new(1, 2))
        }
    }
    drop(rx);
    let done = rec.finish().unwrap();
    assert_eq!(done.counts.paused, 4);
    assert_eq!(done.counts.written, 12);
    let tracks = open_playback(&done.dir).unwrap();
    let paths = tracks.iter().map(|t| t.path.clone()).collect::<Vec<_>>();
    let breaks = replay_breaks(&paths).unwrap();
    assert_eq!(breaks, [times[3], times[5]]);
    let mut replay = create();
    replay.replay(&tracks, &breaks).unwrap();
    let expected = times[2] - times[0] + (times[7] - times[5]);
    assert!(expected > 0);
    assert_eq!(live.dwell_us()[6], expected);
    assert_eq!(live.dwell_us().iter().sum::<u64>(), expected);
    assert_eq!(live.position(), replay.position());
    assert_eq!(live.heatmap(), replay.heatmap());
    let result: serde_json::Value =
        serde_json::from_str(&replay.query(&bind, true, false)).unwrap();
    assert_eq!(result["position"]["cell"], json!([1, 2]));
    assert_eq!(result["peak_us"][6], expected);
    println!(
        "UDP batches=8 recorded=12 paused=4 cell=[1,2] live_us={expected} replay_us={}",
        replay.dwell_us()[6]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn udp_to_selected_axes_and_reopened_mf4_preserves_grid_dwell() {
    let root = std::env::temp_dir().join(format!("openape-point-udp-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let args = config(&root, socket.local_addr().unwrap().to_string());
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    ecu.poke(0x403c, &25_u16.to_le_bytes());
    ecu.poke(0x4040, &2500_f32.to_le_bytes());
    let metrics = || Arc::new(Metrics::new());
    let sim = tokio::spawn(serve_udp(ecu, socket, metrics(), HeaderMode::Headerless));
    let prepared = boot::prepare(&args, metrics()).await.unwrap();
    let port = prepared.address.port();
    let server = test_server::TestServer::start(prepared.listener, prepared.app);
    tokio::time::timeout(Duration::from_secs(10), reconcile(port, &root))
        .await
        .unwrap();
    server.stop().await;
    sim.abort();
    let _ = sim.await;
    std::fs::remove_dir_all(root).unwrap();
}
