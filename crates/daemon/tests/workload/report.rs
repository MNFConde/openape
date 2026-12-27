//! 每分钟记录一次采集、处理与录制的端到端延迟、队列和完整性证据。
use openape_session::daq_stream::DaqStats;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fs::File, io::Write};

pub struct Report {
    file: Option<File>,
    histogram: Vec<u64>,
    count: u64,
    backlog: usize,
    max_us: u64,
}
impl Report {
    pub fn new(seconds: u64, split: bool) -> Self {
        let file=std::env::var_os("OPENAPE_STRESS_OUT").map(|path|{
            std::fs::create_dir_all(&path).expect("报告目录");
            let path=std::path::PathBuf::from(path);
            let mut binary=File::open(std::env::current_exe().expect("测试路径")).expect("测试程序");
            let mut hash=Sha256::new();
            let mut block=[0;16384];
            loop { let n=std::io::Read::read(&mut binary,&mut block).expect("读取程序"); if n==0 {break;} hash.update(&block[..n]); }
            let sha=std::env::var("GITHUB_SHA").expect("须提供受测 GITHUB_SHA");
            assert!(sha.len()==40 && sha.bytes().all(|v|v.is_ascii_hexdigit()));
            let mut digest=String::new(); for byte in hash.finalize(){std::fmt::Write::write_fmt(&mut digest,format_args!("{byte:02x}")).expect("摘要");}
            let transport = if split && std::env::var_os("OPENAPE_STRESS_GLOBAL_CTR").is_some() {"XCP UDP global CTR, one datagram per DTO"} else if split {"XCP UDP headered, one datagram per DTO"} else {"XCP UDP headered, one datagram per tick"};
            let manifest=json!({"sha":sha,"platform":std::env::consts::OS,"seconds":seconds,"binary_sha256":digest,"daq":600,"can":100,"transport":transport,"can_source":"in-memory DBC"});
            std::fs::write(path.join("manifest.json"),manifest.to_string()).expect("清单");
            File::create(path.join("samples.jsonl")).expect("分段报告")
        });
        Self {
            file,
            histogram: vec![0; 10001],
            count: 0,
            backlog: 0,
            max_us: 0,
        }
    }
    pub fn sample(&mut self, latency: u64, stats: DaqStats) {
        self.histogram[latency.div_ceil(100).min(10000) as usize] += 1;
        self.count += 1;
        self.max_us = self.max_us.max(latency);
        self.backlog = self.backlog.max(stats.backlog);
        assert_eq!(stats.dropped_slow_consumer, 0);
        assert_eq!(stats.rejected, 0);
    }
    pub fn flush(&mut self, rows: u64, us: u64) {
        if self.count == 0 {
            return;
        }
        let mut seen = 0;
        let bucket = self
            .histogram
            .iter()
            .position(|n| {
                seen += n;
                seen * 100 >= self.count * 99
            })
            .expect("P99");
        self.emit(json!({"rows":rows,"elapsed_us":us,"window_rows":self.count,"p99_us_upper_bound":if bucket==10000 {self.max_us}else{bucket as u64*100},"max_us":self.max_us,"peak_sampled_backlog":self.backlog,"lost":0}));
        self.histogram.fill(0);
        self.count = 0;
        self.max_us = 0;
        self.backlog = 0;
    }
    pub fn emit(&mut self, entry: serde_json::Value) {
        println!("{entry}");
        if let Some(file) = &mut self.file {
            writeln!(file, "{entry}").expect("写报告");
        }
    }
}
