//! 三档基准与资源标定共用的运行参数及延迟统计。

use std::path::PathBuf;

pub(super) struct RunArgs {
    pub(super) ticks: usize,
    pub(super) warmup_ms: u64,
    pub(super) cache_dir: Option<PathBuf>,
    pub(super) worker: PathBuf,
}

impl RunArgs {
    pub(super) fn new(ticks: usize) -> Self {
        Self {
            ticks,
            warmup_ms: 2_000,
            cache_dir: None,
            worker: PathBuf::from("openape-script-worker"),
        }
    }

    pub(super) fn parse_option(&mut self, flag: &str, args: &mut impl Iterator<Item = String>) {
        match flag {
            "--ticks" => self.ticks = value(args).parse().expect("ticks"),
            "--warmup-ms" => self.warmup_ms = value(args).parse().expect("warmup-ms"),
            "--cache-dir" => self.cache_dir = Some(value(args).into()),
            "--worker" => self.worker = value(args).into(),
            other => panic!("未知参数 {other}"),
        }
    }
}

pub(super) fn value(args: &mut impl Iterator<Item = String>) -> String {
    args.next().expect("缺少参数值")
}

pub(super) fn quantile(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let index = (p * sorted.len() as f64).ceil() as usize;
    sorted[index.clamp(1, sorted.len()) - 1]
}

#[cfg(test)]
mod tests {
    use super::quantile;

    #[test]
    fn nearest_rank_keeps_tail_and_clamps_endpoints() {
        assert_eq!(quantile(&[], 0.99), 0);
        let samples = [2, 4, 8, 100];
        assert_eq!(quantile(&samples, 0.0), 2);
        assert_eq!(quantile(&samples, 0.5), 4);
        assert_eq!(quantile(&samples, 0.99), 100);
        assert_eq!(quantile(&samples, 1.1), 100);
    }
}
