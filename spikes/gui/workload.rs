use std::{env, fs, time::Instant};

#[cfg(feature = "mixed")]
#[path = "mixed.rs"]
mod mixed;

pub struct Workload {
    #[cfg(feature = "mixed")]
    live: Option<mixed::Stream>,
    pub cells: Vec<[f32; 8]>,
    samples: Vec<f32>,
    offset: usize,
    last: Instant,
    intervals: Vec<u128>,
}
impl Workload {
    pub fn load() -> Self {
        #[cfg(test)]
        let path = "capture.txt";
        #[cfg(not(test))]
        let path = env::args_os()
            .skip(1)
            .find(|a| a != "--demo")
            .expect("capture.txt");
        let samples: Vec<f32> = fs::read_to_string(path)
            .expect("read capture")
            .lines()
            .map(|s| s.parse().expect("capture value"))
            .collect();
        assert!(samples.len() >= 1024 && samples.iter().all(|v| (0.0..=1.0).contains(v)));
        let cells = (0..10000)
            .map(|r| std::array::from_fn(|c| samples[(r * 8 + c) % samples.len()]))
            .collect();
        Self {
            #[cfg(feature = "mixed")]
            live: None,
            cells,
            samples,
            offset: 0,
            last: Instant::now(),
            intervals: Vec::new(),
        }
    }
    pub fn advance(&mut self) {
        #[cfg(feature = "mixed")]
        {
            if self.live.is_none() && self.offset == 0 {
                self.live = mixed::Stream::from_env();
            }
            if let Some(live) = &mut self.live {
                live.update(&mut self.cells);
                return;
            }
        }
        let now = Instant::now();
        self.offset = (self.offset + 1) % self.samples.len();
        if let Some(out) = env::var_os("OPENAPE_FRAME_LOG") {
            self.intervals.push((now - self.last).as_micros());
            if self.intervals.len() == 330 {
                let rows = self.intervals[30..]
                    .iter()
                    .map(u128::to_string)
                    .collect::<Vec<_>>()
                    .join("\n");
                fs::write(out, rows).expect("frame log");
                std::process::exit(0);
            }
        }
        self.last = now;
    }
    pub fn curve(&self, lane: usize) -> impl Iterator<Item = f32> + '_ {
        (0..1024).map(move |index| {
            #[cfg(feature = "mixed")]
            if let Some(live) = &self.live {
                return live.point(lane, index);
            }
            self.samples[(self.offset + lane * 113 + index) % self.samples.len()]
        })
    }
}

#[test]
fn curves_scroll_and_edits_survive_wraparound() {
    let mut model = Workload::load();
    assert_eq!(model.cells.len(), 10000);
    model.cells[9999][7] = 12.25;
    let start: Vec<_> = (0..8).map(|i| model.curve(i).collect::<Vec<_>>()).collect();
    assert!(start.iter().all(|lane| lane.len() == 1024));
    model.advance();
    for (i, lane) in start.iter().enumerate() {
        assert!(model.curve(i).take(1023).eq(lane.iter().skip(1).copied()));
    }
    for _ in 1..model.samples.len() {
        model.advance();
    }
    assert!(model.curve(0).eq(start[0].iter().copied()));
    assert_eq!(model.cells[9999][7], 12.25);
}
