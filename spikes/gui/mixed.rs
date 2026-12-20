//! 进程内经典 CAN / XCP 压测。采集线程独立计时，UI 每帧消费全部待处理样本。
use openape_cal_core::ByteLen;
use openape_format_dbc::{Database, load_str};
use openape_sim_ecu::{SimEcu, SimEcuConfig};
use openape_xcp::DaqLayout;
use openape_xcp_proto::{Command, Response};
use std::{
    fmt::Write,
    path::PathBuf,
    sync::mpsc::{Receiver, sync_channel},
    thread,
    time::{Duration, Instant},
};

const WARM: usize = 200;
const TICKS: usize = 800;
const PERIOD: Duration = Duration::from_millis(10);
const BURST: usize = 16;
const WIDTH: usize = 1024;

#[derive(Clone, Copy)]
struct Plan {
    n: usize,
    can: usize,
    daq: usize,
}
impl Plan {
    fn new(n: usize, mode: &str) -> Self {
        assert!(matches!(n, 500 | 1000 | 2000));
        let can = n * 6 / 10;
        let daq = match mode {
            "mixed" => n * 3 / 10,
            "daq" if n == 1000 => n - can,
            "poll" if n == 1000 => 0,
            _ => panic!("invalid workload"),
        };
        Self { n, can, daq }
    }
    fn poll(self) -> usize {
        self.n - self.can - self.daq
    }
}

fn transact(ecu: &mut SimEcu, cmd: Command) -> Vec<u8> {
    let req = cmd.encode().expect("XCP request");
    assert!(req.len() <= 8);
    let reply = ecu.handle(&req).encode();
    assert!(reply.len() <= 8);
    match Response::decode(&reply).expect("XCP response") {
        Response::Ok { payload } => payload,
        Response::Err { code } => panic!("XCP {cmd:?} failed {code}"),
    }
}

fn read(ecu: &mut SimEcu, address: u32) -> u16 {
    let data = transact(
        ecu,
        Command::ShortUpload {
            len: 2,
            address_extension: 0,
            address,
        },
    );
    u16::from_le_bytes(data.try_into().expect("u16"))
}

fn setup(count: usize) -> (SimEcu, DaqLayout) {
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    let mut layout = DaqLayout::default();
    let mut send = |cmd| transact(&mut ecu, cmd);
    send(Command::Connect { mode: 0 });
    if count != 0 {
        let odts = u8::try_from(count.div_ceil(3)).expect("ODT count");
        send(Command::FreeDaq);
        send(Command::AllocDaq { count: 1 });
        send(Command::AllocOdt {
            daq_list: 0,
            odt_count: odts,
        });
        for odt in 0..odts {
            let entries = (count - usize::from(odt) * 3).min(3);
            send(Command::AllocOdtEntry {
                daq_list: 0,
                odt,
                entries: entries as u8,
            });
            layout.insert_odt(odt, &vec![ByteLen::new(2).expect("u16"); entries]);
        }
        for i in 0..count {
            if i % 3 == 0 {
                send(Command::SetDaqPtr {
                    daq_list: 0,
                    odt: (i / 3) as u8,
                    entry: 0,
                });
            }
            send(Command::WriteDaq {
                bit_offset: 0,
                size: 2,
                address_extension: 0,
                address: 0x1000 + 2 * i as u32,
            });
        }
        send(Command::SetDaqListMode {
            mode: 0,
            daq_list: 0,
            event: 0,
            prescaler: 1,
            priority: 0,
        });
        send(Command::StartStopDaqList {
            mode: 1,
            daq_list: 0,
        });
    }
    (ecu, layout)
}

struct Source {
    plan: Plan,
    db: Database,
    ecu: SimEcu,
    layout: DaqLayout,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Counts {
    can_rx: usize,
    can_hit: usize,
    dto: usize,
    poll_pairs: usize,
    verified: usize,
}

struct Batch {
    tick: usize,
    due: Instant,
    ready: Instant,
    values: Vec<u16>,
    changes: Vec<(usize, u16)>,
    counts: Counts,
}

impl Source {
    fn new(plan: Plan) -> Self {
        let mut dbc = String::new();
        // 每四条全量报文仅一条在订阅清单内，四个 u16 槽均选中。
        for id in (0..plan.can).step_by(4) {
            writeln!(dbc, "BO_ {id} M{id}: 8 ECU").unwrap();
            for i in 0..4 {
                writeln!(
                    dbc,
                    " SG_ S{i} : {}|16@1+ (1,0) [0|65535] \"\" TESTER",
                    16 * i
                )
                .unwrap();
            }
        }
        let (ecu, layout) = setup(plan.daq);
        Self {
            plan,
            db: load_str(&dbc).expect("DBC"),
            ecu,
            layout,
        }
    }

    fn tick(&mut self, tick: usize, due: Instant) -> Batch {
        let mut counts = Counts::default();
        let mut values = Vec::with_capacity(self.plan.n);
        let value = |i: usize| (tick * 137 + i * 997) as u16;
        for id in 0..self.plan.can {
            let mut data = [0; 8];
            for (i, bytes) in data.chunks_exact_mut(2).enumerate() {
                bytes.copy_from_slice(&value(id + i).to_le_bytes());
            }
            counts.can_rx += 1;
            if let Some(message) = self.db.message_exact(id as u32, false) {
                counts.can_hit += 1;
                for (_, v) in message.decode(&data).expect("CAN DLC") {
                    values.push(v as u16);
                }
            }
        }
        for i in self.plan.can..self.plan.n {
            self.ecu.poke(
                0x1000 + 2 * (i - self.plan.can) as u32,
                &value(i).to_le_bytes(),
            );
        }
        let out = self.ecu.on_tick();
        assert_eq!(out.dropped, 0);
        for frame in out.frames {
            counts.dto += 1;
            for bytes in self
                .layout
                .decode(frame.data[0], &frame.data[1..])
                .expect("DAQ")
            {
                values.push(u16::from_le_bytes(bytes.try_into().unwrap()));
            }
        }
        for i in 0..self.plan.poll() {
            values.push(read(&mut self.ecu, 0x1000 + 2 * (self.plan.daq + i) as u32));
            counts.poll_pairs += 1;
        }
        assert_eq!(values.len(), self.plan.n);
        assert!(values.iter().enumerate().all(|(i, &v)| v == value(i)));
        let mut changes = Vec::new();
        if tick % 100 == 50 {
            for i in 0..BURST {
                let slot = (tick / 100 * BURST + i) % self.plan.n;
                let address = 0x4000 + 2 * slot as u32;
                let data = value(slot).to_le_bytes().to_vec();
                transact(
                    &mut self.ecu,
                    Command::SetMta {
                        address_extension: 0,
                        address,
                    },
                );
                transact(&mut self.ecu, Command::Download { len: 2, data });
                let actual = read(&mut self.ecu, address);
                assert_eq!(actual, value(slot));
                changes.push((slot, actual));
                counts.verified += 1;
            }
        }
        Batch {
            tick,
            due,
            ready: Instant::now(),
            values,
            changes,
            counts,
        }
    }
}

pub struct Stream {
    rx: Receiver<Batch>,
    history: Vec<[u16; WIDTH]>,
    next: usize,
    file: PathBuf,
    csv: String,
    last: Option<Instant>,
    latest: Option<Instant>,
}
impl Stream {
    pub fn from_env() -> Option<Self> {
        let file = std::env::var_os("OPENAPE_MIXED_LOG")?;
        let plan = Plan::new(
            std::env::var("OPENAPE_SIGNALS").unwrap().parse().unwrap(),
            &std::env::var("OPENAPE_MODE").unwrap(),
        );
        // 补足第一屏之前的合成历史，避免前 1024 次刷新主要绘制空值。
        let history = (0..plan.n)
            .map(|i| {
                std::array::from_fn(|t| ((t as i32 - WIDTH as i32) * 137 + i as i32 * 997) as u16)
            })
            .collect();
        let (tx, rx) = sync_channel(128);
        thread::spawn(move || {
            let mut source = Source::new(plan);
            let start = Instant::now();
            for tick in 0..TICKS {
                let due = start + PERIOD * tick as u32;
                thread::sleep(due.saturating_duration_since(Instant::now()));
                tx.try_send(source.tick(tick, due))
                    .expect("UI queue overflow");
            }
        });
        Some(Self {
            rx,
            history,
            next: 0,
            file: file.into(),
            last: None,
            latest: None,
            csv: String::from(
                "tick,interval_us,age_us,oldest_us,consumed,deadline_misses,can_rx,can_hit,dto,poll_pairs,verified,burst_age_us\n",
            ),
        })
    }
    pub fn update(&mut self, cells: &mut [[f32; 8]]) {
        let mut counts = Counts::default();
        let mut oldest = None;
        let mut consumed = 0;
        let mut late = 0;
        let mut burst = None;
        while self.next < TICKS {
            let b = match self.rx.try_recv() {
                Ok(b) => b,
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(e) => panic!("acquisition failed: {e}"),
            };
            assert_eq!(b.tick, self.next);
            for (i, v) in b.values.into_iter().enumerate() {
                self.history[i][b.tick % WIDTH] = v;
                // 交错排列各来源，让首屏也显示 DAQ 与轮询数据。
                let order = (i % (self.history.len() / 10)) * 10 + i / (self.history.len() / 10);
                cells[2 + order / 8][order % 8] = v as f32 / 65535.;
            }
            for (j, (i, v)) in b.changes.into_iter().enumerate() {
                cells[j / 8][j % 8] = v as f32 / 65535.;
                cells[2 + self.history.len().div_ceil(8) + i / 8][i % 8] = v as f32 / 65535.;
            }
            self.next += 1;
            if b.tick < WARM {
                continue;
            }
            self.latest = Some(b.due);
            oldest.get_or_insert(b.due);
            consumed += 1;
            late += usize::from(b.ready > b.due + PERIOD);
            counts.can_rx += b.counts.can_rx;
            counts.can_hit += b.counts.can_hit;
            counts.dto += b.counts.dto;
            counts.poll_pairs += b.counts.poll_pairs;
            counts.verified += b.counts.verified;
            if b.counts.verified > 0 {
                burst = Some(b.due);
            }
        }
        let now = Instant::now();
        let last = self.last.replace(now);
        if let (Some(last), Some(latest)) = (last, self.latest) {
            let age = |t: Instant| now.duration_since(t).as_micros();
            writeln!(
                self.csv,
                "{},{},{},{},{consumed},{late},{},{},{},{},{},{}",
                self.next - 1,
                age(last),
                age(latest),
                oldest.map(age).unwrap_or(0),
                counts.can_rx,
                counts.can_hit,
                counts.dto,
                counts.poll_pairs,
                counts.verified,
                burst.map(age).unwrap_or(0)
            )
            .unwrap();
        }
        if self.next == TICKS {
            std::fs::write(&self.file, &self.csv).expect("write workload log");
            std::process::exit(0);
        }
    }
    pub fn point(&self, lane: usize, i: usize) -> f32 {
        let signal = lane * (self.history.len() - 1) / 7;
        self.history[signal][(self.next + i) % WIDTH] as f32 / 65535.
    }
}

#[test]
fn filtering_packing_polling_and_burst_counts() {
    for (n, mode, dto, poll_pairs) in [
        (500, "mixed", 50, 50),
        (1000, "mixed", 100, 100),
        (2000, "mixed", 200, 200),
        (1000, "daq", 134, 0),
        (1000, "poll", 0, 400),
    ] {
        let mut source = Source::new(Plan::new(n, mode));
        for tick in [49, 50, 51] {
            let batch = source.tick(tick, Instant::now());
            assert_eq!(
                batch.counts,
                Counts {
                    can_rx: n * 6 / 10,
                    can_hit: n * 6 / 40,
                    dto,
                    poll_pairs,
                    verified: if tick == 50 { 16 } else { 0 }
                }
            );
            assert_eq!(batch.changes.len(), batch.counts.verified);
        }
    }
}
