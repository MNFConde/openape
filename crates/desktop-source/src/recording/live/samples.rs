use super::*;
impl Recorder {
    /// 下一条成功入队的样本携带缺口边界，不额外占用队列槽位。
    pub fn interrupt(&mut self) {
        self.interrupted = true;
    }

    /// 提交一个接收事件，不等待磁盘。
    pub fn observe(&mut self, event: &Event) {
        let Event::Value(id, p) = event else {
            return;
        };
        let Some(&i) = self.index.get(id) else {
            return;
        };
        self.latest_time_us = Some(
            self.latest_time_us
                .map_or(p.time_us, |latest| latest.max(p.time_us)),
        );
        self.counts.received += 1;
        // 同一次状态转换只登记一个录制级事件。无样本的切换不制造缺口。
        if self.paused != self.marked_pause && self.pause_log.error.is_none() {
            let label = if self.paused {
                "录制暂停"
            } else {
                "录制恢复"
            };
            if let Err(error) = self.mark(label.into(), String::new()) {
                self.pause_log.error = Some(format!("{label}事件失败：{error}"));
            }
            self.marked_pause = self.paused;
        }
        if self.paused {
            self.counts.paused += 1;
            self.pause_log.observe_paused(i, p.time_us);
        } else {
            self.pause_log.observe_resumed(i, p.time_us);
            if self
                .tx
                .try_send(RecordMessage::Sample {
                    interrupted: self.interrupted,
                    channel: i,
                    time_us: p.time_us,
                    value: p.value,
                })
                .is_err()
            {
                self.counts.dropped += 1;
                self.interrupt();
            } else {
                self.interrupted = false;
            }
        }
    }
}
