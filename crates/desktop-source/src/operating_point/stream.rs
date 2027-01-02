use super::Rejection;
use crate::recording::Playback;
use openape_workbench::{
    Point, Raw,
    operating_point::{Grid, Position, Tracker},
};
use serde_json::json;
use std::path::PathBuf;

/// 只从已经打开的回放读取录制暂停边界，由现有标记后台任务调用。
pub fn replay_breaks(paths: &[PathBuf]) -> Option<Vec<u64>> {
    let mut breaks = std::collections::BTreeSet::new();
    for path in paths {
        let reader = openape_format_mf4::Reader::open(path).ok()?;
        for event in reader.events().ok()? {
            let interrupt = matches!(
                event.event_type,
                openape_format_mf4::EVENT_TYPE_ACQUISITION_INTERRUPT
                    | openape_format_mf4::EVENT_TYPE_RECORDING_INTERRUPT
            );
            let pause = event.event_type == openape_format_mf4::EVENT_TYPE_MARKER
                && event.cause == openape_format_mf4::EVENT_CAUSE_USER
                && event.comment.is_empty()
                && matches!(event.name.as_str(), "录制暂停" | "录制恢复");
            if interrupt || pause {
                breaks.insert(event.timestamp_us);
                if breaks.len() > 65536 {
                    return None;
                }
            }
        }
    }
    Some(breaks.into_iter().collect())
}

/// 实时和回放共用相同的信号保持与采样时钟，断点清除两轴缓存。
pub struct Stream {
    ids: [String; 2],
    latest: [Option<Point>; 2],
    watermark: [Option<u64>; 2],
    tracker: Tracker,
    current: Option<Position>,
}

impl Stream {
    /// 过期阈值 500 ms；轴必须来自同一通道。
    pub const TTL_US: u64 = 500_000;
    /// 绑定已解析的稳定信号 ID。
    pub fn new(grid: Grid, x: &str, y: Option<&str>) -> Result<Self, Rejection> {
        let tracker = Tracker::new(grid, x, y, Self::TTL_US).map_err(|_| Rejection::Binding)?;
        Ok(Self {
            ids: [x.into(), y.unwrap_or_default().into()],
            latest: [None; 2],
            watermark: [None; 2],
            tracker,
            current: None,
        })
    }
    /// 结束连续区间但保留热力。
    pub fn gap(&mut self) {
        self.latest = [None; 2];
        self.current = None;
        self.tracker.reconnect();
    }
    /// 热路径在取时钟前排除无关测量。
    pub fn accepts(&self, id: &str) -> bool {
        self.axis_index(id).is_some()
    }
    /// 返回绑定轴序号，供桌面逐轴维护到达时限。
    pub fn axis_index(&self, id: &str) -> Option<usize> {
        self.ids.iter().position(|key| !key.is_empty() && key == id)
    }
    /// 无关信号不参与配对。仅在收到新的绑定样本时刷新过期计时。
    pub fn observe(&mut self, id: &str, p: Point) -> bool {
        let Some(i) = self.axis_index(id) else {
            return false;
        };
        if self.watermark[i].is_some_and(|t| p.time_us <= t) {
            if self.latest[i].is_some_and(|old| old.time_us != p.time_us || old.value != p.value) {
                self.gap();
            }
            return false;
        }
        self.watermark[i] = Some(p.time_us);
        self.latest[i] = Some(p);
        let Some(x) = self.latest[0] else { return true };
        let pair = [
            (self.ids[0].as_str(), x),
            (self.ids[1].as_str(), self.latest[1].unwrap_or(x)),
        ];
        let n = if self.ids[1].is_empty() {
            1
        } else if self.latest[1].is_some() {
            2
        } else {
            return true;
        };
        self.current = self.tracker.sample(p.time_us, &pair[..n]).ok();
        true
    }
    /// 仅对同一录制目录、唯一匹配的信号作有界时间归并。
    pub fn replay(&mut self, tracks: &[Playback], breaks: &[u64]) -> Result<(), Rejection> {
        if self.watermark.iter().any(Option::is_some)
            || breaks.len() > 65536
            || breaks.windows(2).any(|w| w[0] > w[1])
        {
            return Err(Rejection::Replay);
        }
        let x = track(tracks, &self.ids[0])?;
        let y = (!self.ids[1].is_empty())
            .then(|| track(tracks, &self.ids[1]))
            .transpose()?;
        if y.is_some_and(|v| v.path.parent() != x.path.parent()) {
            return Err(Rejection::Replay);
        }
        let mut a = x.points.iter().peekable();
        let mut b = y.map_or(&[][..], |v| v.points.as_slice()).iter().peekable();
        let mut gaps = breaks.iter().peekable();
        self.gap();
        while a.peek().is_some() || b.peek().is_some() {
            let (id, item) = match (a.peek(), b.peek()) {
                (Some(p), Some(q)) if q.0 < p.0 => (&y.ok_or(Rejection::Replay)?.id, b.next()),
                (Some(_), _) => (&x.id, a.next()),
                _ => (&y.ok_or(Rejection::Replay)?.id, b.next()),
            };
            let &(time_us, value) = item.ok_or(Rejection::Replay)?;
            while gaps.next_if(|&&t| t <= time_us).is_some() {
                self.gap()
            }
            self.observe(
                id,
                Point {
                    time_us,
                    value,
                    raw: Raw::Daq(value),
                },
            );
        }
        if gaps.next().is_some() {
            self.gap()
        }
        Ok(())
    }
    /// 最后一次有效格点。
    pub fn position(&self) -> Option<Position> {
        self.current
    }
    /// 按行优先的累计驻留微秒。
    pub fn dwell_us(&self) -> &[u64] {
        self.tracker.dwell_us()
    }
    /// 不遍历整张表获取峰值。
    pub fn max_dwell_us(&self) -> u64 {
        self.tracker.max_dwell_us()
    }
    /// 与命令回执共用全表热力缩略图。
    pub fn heatmap(&self) -> openape_workbench::operating_point::Heatmap {
        self.tracker.heatmap()
    }
    /// 返回当前坐标和驻留摘要，不暴露信号名称或文件信息。
    pub fn query(
        &self,
        binding: &crate::point_request::Request,
        replay: bool,
        paused: bool,
    ) -> String {
        let map = self.heatmap();
        let position = self.current.filter(|_| !paused).map(|p| {
            json!({
               "time_us":p.time_us, "x":p.x, "y":p.y, "row":p.row, "col":p.col,
               "cell":[p.cell.row,p.cell.col],
               "dwell_us":self.tracker.current_dwell_us()
            })
        });
        json!({
           "shape":[map.rows,map.cols],"heat_shape":[map.height,map.width],"peak_us":map.peaks,
           "sheet":binding.sheet(),"binding":binding,"replay":replay,"paused":paused,
           "position":position,"visited":self.tracker.visited(),
           "max_dwell_us":self.max_dwell_us(),"max_age_us":Self::TTL_US
        })
        .to_string()
    }
}
fn track<'a>(tracks: &'a [Playback], id: &str) -> Result<&'a Playback, Rejection> {
    let mut matches = tracks.iter().filter(|t| t.id == id);
    let t = matches.next().ok_or(Rejection::Replay)?;
    if matches.next().is_some()
        || t.points.is_empty()
        || t.points.len() > 262144
        || t.points.windows(2).any(|p| p[0].0 > p[1].0)
    {
        return Err(Rejection::Replay);
    }
    Ok(t)
}
