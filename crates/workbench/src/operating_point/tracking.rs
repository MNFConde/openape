use super::{Error, Grid, fraction};
use crate::{Point, assisted_view::MAX_SIGNAL_ID_CHARS, selection::Cell};

#[derive(Debug, Clone, Copy, PartialEq)]
/// 一帧有效工作点。
pub struct Position {
    /// 各轴最新采样时刻的最大值，单位微秒。
    pub time_us: u64,
    /// 横轴物理值。
    pub x: f64,
    /// 纵轴物理值。
    pub y: Option<f64>,
    /// 从零开始的连续行坐标。
    pub row: f64,
    /// 从零开始的连续列坐标。
    pub col: f64,
    /// 最近轴点，中点取较小下标。
    pub cell: Cell,
}

fn locate(axis: &[f64], v: f64) -> Result<(usize, f64), Error> {
    if !v.is_finite() || v < axis[0] || v > axis[axis.len() - 1] {
        return Err(Error::Range);
    }
    let hi = axis.partition_point(|&p| p < v);
    if v == axis[hi] {
        return Ok((hi, hi as f64));
    }
    let lo = hi - 1;
    let t = fraction(axis[lo], axis[hi], v);
    // 跨零区间的归一化可能把中点两侧同时舍入到 0.5。
    // 区间两端到内部点的距离相同时，用中点区分被舍去的小偏移。
    let left = v - axis[lo];
    let right = axis[hi] - v;
    let upper = left > right || (left == right && v > axis[lo].midpoint(axis[hi]));
    Ok((lo + usize::from(upper), lo as f64 + t))
}

#[cfg(test)]
#[test]
fn nearest_cell_distinguishes_small_offsets_at_zero() {
    let axis = [-1., 1.];
    for (v, index) in [(-1e-17, 0), (0., 0), (1e-17, 1)] {
        assert_eq!(locate(&axis, v).unwrap().0, index);
    }
    assert_eq!(locate(&axis, 1.0_f64.next_up()), Err(Error::Range));
}

fn channel(id: &str) -> Result<Option<&str>, Error> {
    if id.len() > 4 * MAX_SIGNAL_ID_CHARS
        || id.trim().is_empty()
        || id.chars().count() > MAX_SIGNAL_ID_CHARS
        || id.chars().any(char::is_control)
    {
        return Err(Error::Binding);
    }
    match id.split_once('/') {
        Some((c @ ("A" | "B"), rest)) if !rest.trim().is_empty() => Ok(Some(c)),
        Some(("A" | "B", _)) => Err(Error::Binding),
        _ => Ok(None),
    }
}

// 同一采集时刻先到的一轴可能暂用另一轴的旧值。
// 只保留这一笔增量，补齐的同拍快照越界时可在常数时间撤回。
struct HeldStep {
    time: u64,
    cell: usize,
    bin: usize,
    old: u64,
    peak: u64,
    maximum: u64,
    last: [Point; 2],
}

impl Tracker {
    fn reject_held_step(&mut self, pair: [Point; 2]) {
        let Some(s) = self.held.take() else { return };
        if !pair.iter().all(|p| p.time_us == s.time) {
            return;
        }
        self.heat[s.cell] = s.old;
        self.peaks[s.bin] = s.peak;
        self.maximum = s.maximum;
        self.visited -= usize::from(s.old == 0);
        self.last = Some(s.last);
    }
}

/// 每个来源单独建立。实时与回放都用来源的采集时钟，禁止混入墙钟。
pub struct Tracker {
    grid: Grid,
    x: String,
    y: Option<String>,
    ttl: u64,
    heat: Vec<u64>,
    held: Option<HeldStep>,
    peaks: Vec<u64>,
    maximum: u64,
    visited: usize,
    current: Option<Position>,
    last: Option<[Point; 2]>,
    clock: u64,
    floor: u64,
    paused: bool,
    connected: bool,
}

impl Tracker {
    /// 绑定同通道信号，最大样本年龄以微秒计。
    pub fn new(grid: Grid, x: &str, y: Option<&str>, max_age_us: u64) -> Result<Self, Error> {
        let source = channel(x)?;
        if grid.y.is_some() != y.is_some() || max_age_us == 0 {
            return Err(Error::Binding);
        }
        if let Some(id) = y
            && (id == x || channel(id)? != source)
        {
            return Err(Error::Binding);
        }
        Ok(Self {
            heat: vec![0; grid.size()],
            held: None,
            peaks: vec![0; grid.rows().min(32) * grid.x.len().min(64)],
            maximum: 0,
            visited: 0,
            grid,
            x: x.into(),
            y: y.map(Into::into),
            ttl: max_age_us,
            current: None,
            last: None,
            clock: 0,
            floor: 0,
            paused: false,
            connected: true,
        })
    }
    /// 按行优先返回各格累计微秒数。
    pub fn dwell_us(&self) -> &[u64] {
        &self.heat
    }
    /// 结束当前连续时段，重连前拒绝采样。
    pub fn disconnect(&mut self) {
        self.connected = false;
        self.current = None
    }
    /// 同源新流可从零计时，保留已有驻留和暂停状态。
    pub fn reconnect(&mut self) {
        self.connected = true;
        self.current = None;
        self.last = None;
        self.held = None;
        self.clock = 0;
        self.floor = 0
    }
    /// 切换暂停状态，恢复后须重新采样。
    pub fn set_paused(&mut self, paused: bool, now_us: u64) -> Result<(), Error> {
        self.advance(now_us)?;
        if self.paused != paused {
            self.paused = paused;
            self.current = None;
            self.floor = now_us;
        }
        Ok(())
    }
    fn advance(&mut self, now: u64) -> Result<(), Error> {
        if now < self.clock {
            self.current = None;
            return Err(Error::Timestamp);
        }
        self.clock = now;
        if self
            .last
            .is_some_and(|pair| pair.iter().any(|p| now - p.time_us > self.ttl))
        {
            self.current = None
        }
        Ok(())
    }
    /// 无新样本时仅检查过期，不累计时间。
    pub fn current(&mut self, now_us: u64) -> Result<Option<Position>, Error> {
        self.advance(now_us)?;
        Ok(self.current)
    }
    /// 传入绑定信号的完整快照，顺序不限。相邻有效快照之间的采样间隔归上一格。
    pub fn sample(&mut self, now_us: u64, points: &[(&str, Point)]) -> Result<Position, Error> {
        self.advance(now_us)?;
        let previous = self.current.take();
        if previous.is_none() {
            self.held = None;
        }
        if self.paused || !self.connected {
            return Err(Error::Inactive);
        }
        let count = 1 + usize::from(self.y.is_some());
        if points.len() != count {
            return Err(Error::Missing);
        }
        let get = |id: &str| {
            points
                .iter()
                .find(|(key, _)| *key == id)
                .map(|p| p.1)
                .ok_or(Error::Missing)
        };
        let x = get(&self.x)?;
        let y = self.y.as_deref().map(get).transpose()?;
        let pair = [x, y.unwrap_or(x)];
        self.validate(pair, previous.is_some())?;
        let xc = locate(&self.grid.x, x.value);
        let yc = match (&self.grid.y, y) {
            (Some(axis), Some(p)) => locate(axis, p.value),
            _ => Ok((0, 0.)),
        };
        let (Ok((c, col)), Ok((r, row))) = (xc, yc) else {
            self.reject_held_step(pair);
            return Err(Error::Range);
        };
        self.held = None;
        let time_us = x.time_us.max(pair[1].time_us);
        let pos = Position {
            time_us,
            x: x.value,
            y: y.map(|p| p.value),
            cell: Cell::new(r, c),
            row,
            col,
        };
        if let Some(prev) = previous {
            let slot = &mut self.heat[self.grid.index(prev.cell)];
            let old = *slot;
            *slot = slot
                .checked_add(time_us - prev.time_us)
                .ok_or(Error::Limit)?;
            let value = *slot;
            if old == 0 && value != 0 {
                self.visited += 1;
            }
            if value > old {
                let bin = self.bin(prev.cell);
                if pair[0].time_us != pair[1].time_us {
                    self.held = self.last.map(|last| HeldStep {
                        time: time_us,
                        cell: self.grid.index(prev.cell),
                        bin,
                        old,
                        peak: self.peaks[bin],
                        maximum: self.maximum,
                        last,
                    });
                }
                self.maximum = self.maximum.max(value);
                self.peaks[bin] = self.peaks[bin].max(value);
            }
        }
        self.last = Some(pair);
        self.current = Some(pos);
        Ok(pos)
    }
    fn validate(&self, pair: [Point; 2], continuous: bool) -> Result<(), Error> {
        for (i, p) in pair.iter().enumerate() {
            if p.time_us > self.clock || p.time_us < self.floor {
                return Err(Error::Timestamp);
            }
            if self.clock - p.time_us > self.ttl {
                return Err(Error::Expired);
            }
            if let Some(last) = self.last {
                let old = last[i];
                if p.time_us < old.time_us
                    || (p.time_us == old.time_us && (p.value != old.value || !continuous))
                {
                    return Err(Error::Timestamp);
                }
            }
        }
        Ok(())
    }
}

/// 全表热力缩略图。大表每个显示格取对应矩形内的峰值，避免稀疏热点被抽样遗漏。
#[derive(Debug, PartialEq, Eq)]
pub struct Heatmap {
    /// 原表行数。
    pub rows: usize,
    /// 原表列数。
    pub cols: usize,
    /// 缩略图行数，最高 32 行。
    pub height: usize,
    /// 缩略图列数，最多 64 列。
    pub width: usize,
    /// 行优先峰值，单位微秒。原始驻留不做缩放。
    pub peaks: Vec<u64>,
    /// 当前工作点在缩略图中的下标。
    pub active: Option<usize>,
}

impl Tracker {
    /// 当前格的原始驻留微秒，不需要调用方重新推导布局。
    pub fn current_dwell_us(&self) -> Option<u64> {
        self.current.map(|p| self.heat[self.grid.index(p.cell)])
    }

    fn bin(&self, cell: Cell) -> usize {
        let rows = self.grid.rows();
        let cols = self.grid.x.len();
        let width = cols.min(64);
        (cell.row * rows.min(32) / rows) * width + cell.col * width / cols
    }

    /// 累计驻留最大值，未驻留时为零。
    pub fn max_dwell_us(&self) -> u64 {
        self.maximum
    }

    /// 至少驻留一微秒的原始格点数。
    pub fn visited(&self) -> usize {
        self.visited
    }

    /// 构造不超过 2048 格的只读缩略图。
    pub fn heatmap(&self) -> Heatmap {
        let rows = self.grid.rows();
        let cols = self.grid.x.len();
        let height = rows.min(32);
        let width = cols.min(64);
        let active = self.current.map(|p| self.bin(p.cell));
        let peaks = self.peaks.clone();
        Heatmap {
            rows,
            cols,
            height,
            width,
            peaks,
            active,
        }
    }
}
