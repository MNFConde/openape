//! 延迟与阶段计数。
//!
//! 分位数按 M9-03.11 的口径取：升序第 `ceil(p × N)` 项，样本里**不删慢拍**
//! （禁止从稳态样本里剔除慢样本）。

/// 延迟样本集（微秒）。
///
/// 常驻进程会一直跑下去，样本缓冲必须有上限：到顶后**丢掉最老的四分之一**
/// （不是丢慢样本——最大值与分位仍按当前窗口算，窗口外的历史不再参与）。
/// 单次基准（`script_bench`）跑固定 10000 拍，碰不到这个上限。
#[derive(Debug, Default, Clone)]
pub struct Latency {
    samples: Vec<u64>,
    /// 因为超过窗口被丢掉的老样本数。
    dropped: u64,
    /// 见过的最大值。丢样本不丢它。
    max: u64,
}

/// 延迟样本缓冲上限。65536 个 u64 约 512 KB。
pub const LATENCY_CAPACITY: usize = 65_536;

impl Latency {
    /// 新建空样本集。
    pub fn new() -> Self {
        Self::default()
    }

    /// 预留容量。
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            samples: Vec::with_capacity(capacity.min(LATENCY_CAPACITY)),
            dropped: 0,
            max: 0,
        }
    }

    /// 记一个样本（微秒）。
    pub fn record(&mut self, micros: u64) {
        if micros > self.max {
            self.max = micros;
        }
        if self.samples.len() >= LATENCY_CAPACITY {
            let drop = LATENCY_CAPACITY / 4;
            self.samples.drain(..drop);
            self.dropped += drop as u64;
        }
        self.samples.push(micros);
    }

    /// 因为超过窗口被丢掉的老样本数。
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// 样本数。
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// 取第 `ceil(p × N)` 小的样本。空集返回 0。
    pub fn quantile(&self, p: f64) -> u64 {
        if self.samples.is_empty() {
            return 0;
        }
        let mut sorted = self.samples.clone();
        sorted.sort_unstable();
        let index = ceil_index(p, sorted.len());
        sorted[index]
    }

    /// 最大值（见到的最大样本，不受窗口上限影响）。
    pub fn max(&self) -> u64 {
        self.max
    }

    /// 排序后的全部样本（报告原始数据用）。
    pub fn sorted(&self) -> Vec<u64> {
        let mut sorted = self.samples.clone();
        sorted.sort_unstable();
        sorted
    }
}

/// 升序第 `ceil(p × N)` 项的下标（1 起算，越界钳到两端）。
pub fn ceil_index(p: f64, count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    let raw = (p * count as f64).ceil() as usize;
    let one_based = raw.clamp(1, count);
    one_based - 1
}

/// 各阶段计数。对账用：上游发的、宿主收的、进脚本的、跑完的、丢的。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StageCounters {
    /// 上游声称发出的批数。
    pub sent_upstream: u64,
    /// 宿主收到的批数。
    pub received: u64,
    /// 被宿主拒收的批数（批号、代次、超限）。
    pub rejected: u64,
    /// 进入脚本执行的批数。
    pub entered: u64,
    /// 跑完并提交的批数。
    pub completed: u64,
    /// 因为队列满或替换被丢弃的批数（无状态只保留最新批）。
    pub dropped: u64,
    /// 输出迟于截止期被丢弃的批数。
    pub late: u64,
    /// 缺批次数（有状态路径暂停的批数）。
    pub gaps: u64,
    /// 进了脚本但没提交的批数（脚本报错、越权意图、队列满）。
    pub failed: u64,
    /// 提交的事务意图条数。
    pub intents: u64,
}

impl StageCounters {
    /// 一行 JSON。
    pub fn to_json(&self) -> String {
        format!(
            concat!(
                "{{\"sent_upstream\":{},\"received\":{},\"rejected\":{},\"entered\":{},",
                "\"completed\":{},\"dropped\":{},\"late\":{},\"gaps\":{},\"failed\":{},",
                "\"intents\":{}}}"
            ),
            self.sent_upstream,
            self.received,
            self.rejected,
            self.entered,
            self.completed,
            self.dropped,
            self.late,
            self.gaps,
            self.failed,
            self.intents
        )
    }

    /// 排空对账：每一批要么在进门时被拒，要么进脚本，要么按队列/暂停丢弃；
    /// 进了脚本的必须落在完成、迟到、缺批或失败之一。
    ///
    /// `rejected` 含进门被拒与进门后失败两部分，所以先减去 `failed` 才是"没进
    /// 脚本就被拒"的那部分；缺批暂停的批没进脚本，算在 `dropped` 一侧，`gaps`
    /// 只是缺批次数的诊断量，不进第二个等式。两个等式分开看不会重复计数。
    pub fn balanced(&self) -> bool {
        self.received == (self.rejected - self.failed) + self.entered + self.dropped
            && self.entered == self.completed + self.late + self.failed
    }
}
