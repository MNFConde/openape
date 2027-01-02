//! 与厂商库解耦的设备生命周期与串行收发逻辑。
//!
//! Windows 生产路径由 `win.rs` 实现 [`Driver`]；单测用内存假驱动验证句柄成对
//! 释放、错误口径与并发串行，不需要 `zlgcan.dll` 或硬件。

use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use openape_bus::{BusError, CanFrame};
use openape_diag::{Domain, Fault, FaultCode, Severity};

use crate::wire::{self, WireFrame};
use crate::{BACKEND, ZlgConfig};

/// 厂商库六个调用的安全边界。句柄用整数表示，空句柄为 0。
pub(crate) trait Driver: Send + Sync {
    fn open_device(&self, device_type: u32, device_index: u32) -> usize;
    fn close_device(&self, device: usize) -> u32;
    fn init_channel(&self, device: usize, channel_index: u32, config: &ZlgConfig) -> usize;
    fn start_channel(&self, channel: usize) -> u32;
    fn transmit(&self, channel: usize, frame: &WireFrame) -> u32;
    fn receive(&self, channel: usize, wait_ms: i32) -> Option<WireFrame>;
}

/// 已打开的设备与通道。丢弃时关闭设备。
pub(crate) struct Device {
    api: Arc<dyn Driver>,
    device: usize,
    channel: usize,
    io: Mutex<()>,
}

impl fmt::Debug for Device {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Device")
            .field("device", &self.device)
            .field("channel", &self.channel)
            .finish_non_exhaustive()
    }
}

impl Device {
    /// 开设备、初始化通道、启动通道。任一步失败都关闭已经打开的句柄。
    pub(crate) fn open(
        api: Arc<dyn Driver>,
        channel_name: &str,
        config: &ZlgConfig,
    ) -> Result<Self, Fault> {
        let device = api.open_device(config.device_type, config.device_index);
        if device == 0 {
            return Err(open_fault(
                channel_name,
                format!(
                    "{channel_name}: 打不开周立功设备（类型 {} 第 {} 台）",
                    config.device_type, config.device_index
                ),
                "确认驱动已装、设备已插好、型号号与设备一致",
            ));
        }
        let channel = api.init_channel(device, config.channel_index, config);
        if channel == 0 {
            api.close_device(device);
            return Err(open_fault(
                channel_name,
                format!(
                    "{channel_name}: 周立功通道 {} 初始化失败",
                    config.channel_index
                ),
                "确认波特率与线束一致；FD 需要数据段波特率",
            ));
        }
        if api.start_channel(channel) != 1 {
            api.close_device(device);
            return Err(open_fault(
                channel_name,
                format!(
                    "{channel_name}: 周立功通道 {} 启动失败",
                    config.channel_index
                ),
                "确认设备未被别的进程占用",
            ));
        }
        Ok(Self {
            api,
            device,
            channel,
            io: Mutex::new(()),
        })
    }

    pub(crate) fn send(&self, frame: &CanFrame) -> Result<(), BusError> {
        let wire = wire::encode(frame)?;
        let _guard = self.io.lock().map_err(|_| BusError::Closed)?;
        if self.api.transmit(self.channel, &wire) != 1 {
            return Err(BusError::Transport(
                "厂商库拒绝发送（通道忙或离线）".to_owned(),
            ));
        }
        Ok(())
    }

    pub(crate) fn recv(&self, timeout: Duration) -> Result<CanFrame, BusError> {
        let start = Instant::now();
        self.recv_with_clock(timeout, || start.elapsed(), std::thread::sleep)
    }

    fn recv_with_clock(
        &self,
        timeout: Duration,
        mut elapsed: impl FnMut() -> Duration,
        mut sleep: impl FnMut(Duration),
    ) -> Result<CanFrame, BusError> {
        // 厂商调用必须串行，长超时分片，让发送方有机会在两次接收之间拿锁。
        const SLICE: Duration = Duration::from_millis(5);
        const MIN_INTERVAL: Duration = Duration::from_millis(1);
        let timed_out = || BusError::Timeout {
            waited_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        };
        loop {
            let (before, received) = {
                let _guard = self.io.lock().map_err(|_| BusError::Closed)?;
                let before = elapsed();
                let remaining = timeout.saturating_sub(before);
                // 零时限仍向驱动查询一次。重试时把等锁时间也计入预算。
                if remaining.is_zero() && !timeout.is_zero() {
                    return Err(timed_out());
                }
                let wait_ms = remaining.min(SLICE).as_millis() as i32;
                (before, self.api.receive(self.channel, wait_ms))
            };
            if let Some(raw) = received {
                return wire::decode(raw);
            }
            let after = elapsed();
            if after >= timeout {
                return Err(timed_out());
            }
            // 驱动可能立即空返，且不足一毫秒时只能轮询。在锁外补足最小间隔。
            let pause = MIN_INTERVAL.saturating_sub(after.saturating_sub(before));
            if !pause.is_zero() {
                sleep(pause.min(timeout - after));
            }
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        self.api.close_device(self.device);
    }
}

/// 动态库加载失败的统一口径。
pub(crate) fn dll_load_fault(channel_name: &str, dll: &Path, detail: &str) -> Fault {
    open_fault(
        channel_name,
        format!("{channel_name}: 加载 {} 失败（{detail}）", dll.display()),
        "安装周立功 ZLG CAN 驱动，确认 zlgcan.dll 在程序目录，并与程序位数一致",
    )
}

/// 动态库存在但版本不匹配时的统一口径。
pub(crate) fn dll_symbol_fault(channel_name: &str, dll: &Path, symbol: &str) -> Fault {
    open_fault(
        channel_name,
        format!("{channel_name}: {} 缺少导出符号 {symbol}", dll.display()),
        "安装与 bus-zlg 匹配的周立功驱动版本",
    )
}

fn open_fault(channel_name: &str, message: String, hint: &str) -> Fault {
    Fault::new(
        FaultCode::from_const(Domain::Bus, 41),
        Severity::Error,
        message,
    )
    .with_context("backend", BACKEND.to_owned())
    .with_context("channel", channel_name.to_owned())
    .with_hint(hint)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use openape_bus::CanId;

    use super::*;

    #[derive(Debug)]
    struct MockDriver {
        device_handle: usize,
        channel_handle: usize,
        fail_init: bool,
        fail_start: bool,
        transmit_result: u32,
        close_calls: AtomicUsize,
        transmit_calls: AtomicUsize,
        waits: Mutex<Vec<i32>>,
        events: Mutex<Vec<String>>,
        sent: Mutex<Vec<WireFrame>>,
        inbound: Mutex<VecDeque<WireFrame>>,
        hold_for_overlap: bool,
        active: AtomicUsize,
        max_active: AtomicUsize,
    }

    impl MockDriver {
        fn new() -> Self {
            Self {
                device_handle: 0x100,
                channel_handle: 0x200,
                fail_init: false,
                fail_start: false,
                transmit_result: 1,
                close_calls: AtomicUsize::new(0),
                transmit_calls: AtomicUsize::new(0),
                waits: Mutex::new(Vec::new()),
                events: Mutex::new(Vec::new()),
                sent: Mutex::new(Vec::new()),
                inbound: Mutex::new(VecDeque::new()),
                hold_for_overlap: false,
                active: AtomicUsize::new(0),
                max_active: AtomicUsize::new(0),
            }
        }

        fn record(&self, event: String) {
            self.events.lock().expect("测试锁未中毒").push(event);
        }

        fn events(&self) -> Vec<String> {
            self.events.lock().expect("测试锁未中毒").clone()
        }

        fn overlap_window(&self) {
            if !self.hold_for_overlap {
                return;
            }
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_active.fetch_max(active, Ordering::SeqCst);
            let deadline = Instant::now() + Duration::from_millis(20);
            while self.active.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
                std::thread::yield_now();
            }
            self.active.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl Driver for MockDriver {
        fn open_device(&self, device_type: u32, device_index: u32) -> usize {
            self.record(format!("open:{device_type}:{device_index}"));
            self.device_handle
        }

        fn close_device(&self, device: usize) -> u32 {
            self.close_calls.fetch_add(1, Ordering::SeqCst);
            self.record(format!("close:{device}"));
            1
        }

        fn init_channel(&self, device: usize, channel_index: u32, config: &ZlgConfig) -> usize {
            self.record(format!(
                "init:{device}:{channel_index}:{}:{}",
                config.nominal_bitrate,
                config.can_fd()
            ));
            if self.fail_init {
                0
            } else {
                self.channel_handle
            }
        }

        fn start_channel(&self, channel: usize) -> u32 {
            self.record(format!("start:{channel}"));
            u32::from(!self.fail_start)
        }

        fn transmit(&self, channel: usize, frame: &WireFrame) -> u32 {
            self.transmit_calls.fetch_add(1, Ordering::SeqCst);
            self.overlap_window();
            self.record(format!("transmit:{channel}:{:X}", frame.can_id));
            self.sent.lock().expect("测试锁未中毒").push(*frame);
            self.transmit_result
        }

        fn receive(&self, _channel: usize, wait_ms: i32) -> Option<WireFrame> {
            self.waits.lock().expect("测试锁未中毒").push(wait_ms);
            self.overlap_window();
            self.inbound.lock().expect("测试锁未中毒").pop_front()
        }
    }

    fn driver() -> Arc<MockDriver> {
        Arc::new(MockDriver::new())
    }

    fn open(driver: &Arc<MockDriver>) -> Result<Device, Fault> {
        let api: Arc<dyn Driver> = driver.clone();
        Device::open(api, "zlg:0", &ZlgConfig::default_for(0))
    }

    #[test]
    fn opening_a_channel_passes_configuration_to_the_driver() {
        let mock = driver();
        let _device = open(&mock).expect("打开成功");
        assert_eq!(
            mock.events(),
            ["open:41:0", "init:256:0:500000:true", "start:512"]
        );
    }

    #[test]
    fn a_null_device_handle_is_neither_initialized_nor_closed() {
        let mock = Arc::new(MockDriver {
            device_handle: 0,
            ..MockDriver::new()
        });
        open(&mock).expect_err("空句柄应拒绝打开");
        assert_eq!(mock.events(), ["open:41:0"]);
    }

    #[test]
    fn failed_init_closes_the_opened_device_once() {
        let mock = Arc::new(MockDriver {
            fail_init: true,
            ..MockDriver::new()
        });
        let fault = open(&mock).expect_err("初始化失败");
        assert_eq!(fault.code().domain(), Domain::Bus);
        assert!(fault.message().contains("初始化失败"), "{fault}");
        assert_eq!(mock.close_calls.load(Ordering::SeqCst), 1);
        assert_eq!(mock.events().last().map(String::as_str), Some("close:256"));
    }

    #[test]
    fn failed_start_closes_the_opened_device_once() {
        let mock = Arc::new(MockDriver {
            fail_start: true,
            ..MockDriver::new()
        });
        let fault = open(&mock).expect_err("启动失败");
        assert!(fault.message().contains("启动失败"), "{fault}");
        assert_eq!(mock.close_calls.load(Ordering::SeqCst), 1);
        assert_eq!(mock.events().last().map(String::as_str), Some("close:256"));
    }

    #[test]
    fn dropping_a_device_closes_it_exactly_once() {
        let mock = driver();
        let device = open(&mock).expect("打开成功");
        assert_eq!(mock.close_calls.load(Ordering::SeqCst), 0);
        drop(device);
        assert_eq!(mock.close_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn send_uses_the_driver_and_reports_a_rejected_frame() {
        let mock = driver();
        let device = open(&mock).expect("打开成功");
        let frame = CanFrame::new(CanId::Extended(0x18DA_F110), vec![1, 2]).expect("合法帧");
        device.send(&frame).expect("发送成功");
        let mut expected_data = [0; CanFrame::MAX_DATA_LEN];
        expected_data[..2].copy_from_slice(&[1, 2]);
        assert_eq!(
            mock.sent.lock().expect("测试锁未中毒").as_slice(),
            &[WireFrame {
                can_id: 0x98DA_F110,
                len: 2,
                data: expected_data,
            }]
        );

        let rejecting = Arc::new(MockDriver {
            transmit_result: 0,
            ..MockDriver::new()
        });
        let device = open(&rejecting).expect("打开成功");
        let error = device.send(&frame).expect_err("驱动拒绝发送");
        assert!(matches!(error, BusError::Transport(_)));
    }

    #[test]
    fn an_oversized_payload_is_rejected_before_calling_the_driver() {
        let mock = driver();
        let device = open(&mock).expect("打开成功");
        let frame = CanFrame {
            id: CanId::Standard(0x100),
            data: vec![0; CanFrame::MAX_DATA_LEN + 1],
            timestamp: None,
        };
        assert!(matches!(device.send(&frame), Err(BusError::Transport(_))));
        assert_eq!(mock.transmit_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn recv_decodes_a_frame_and_times_out_without_one() {
        let mock = driver();
        mock.inbound.lock().expect("测试锁未中毒").push_back(
            wire::encode(&CanFrame::new(CanId::standard_const(0x201), vec![4, 5]).expect("合法帧"))
                .expect("编码成功"),
        );
        let device = open(&mock).expect("打开成功");
        let received = device.recv(Duration::ZERO).expect("收到一帧");
        assert_eq!(received.id, CanId::Standard(0x201));
        assert_eq!(received.data, [4, 5]);

        let error = device.recv(Duration::ZERO).expect_err("队列已空，应当超时");
        assert!(matches!(error, BusError::Timeout { waited_ms: 0 }));
        assert_eq!(*mock.waits.lock().expect("测试锁未中毒"), [0, 0]);
    }

    #[test]
    fn zero_timeout_polls_once_even_when_the_clock_does_not_advance() {
        let mock = driver();
        let device = open(&mock).expect("打开成功");
        let mut times = [Duration::ZERO; 2].into_iter();
        let result = device.recv_with_clock(
            Duration::ZERO,
            || times.next().expect("零时限不应重试"),
            |_| panic!("零时限不应休眠"),
        );
        assert!(matches!(result, Err(BusError::Timeout { waited_ms: 0 })));
        assert_eq!(*mock.waits.lock().expect("测试锁未中毒"), [0]);
    }

    #[test]
    fn recv_max_duration_limits_each_driver_wait_and_accepts_a_frame() {
        let mock = driver();
        let device = open(&mock).expect("打开成功");
        let frame = CanFrame::new(CanId::Standard(0x201), vec![7]).expect("合法帧");
        mock.inbound
            .lock()
            .expect("测试锁未中毒")
            .push_back(wire::encode(&frame).expect("编码成功"));
        assert_eq!(device.recv(Duration::MAX).expect("收到一帧").data, [7]);
        assert_eq!(*mock.waits.lock().expect("测试锁未中毒"), [5]);
    }

    #[test]
    fn recv_charges_driver_and_lock_time_and_stops_at_exact_timeout() {
        let mock = driver();
        let device = open(&mock).expect("打开成功");
        // 首轮耗时 3 ms，再次拿锁时又过去 1 ms，第二轮只能等 2 ms。
        let mut times = [0, 3, 4, 6].into_iter().map(Duration::from_millis);
        let result = device.recv_with_clock(
            Duration::from_millis(6),
            || times.next().expect("到期后不应重试"),
            |_| panic!("驱动已阻塞，无需补眠"),
        );
        assert!(matches!(result, Err(BusError::Timeout { waited_ms: 6 })));
        assert_eq!(*mock.waits.lock().expect("测试锁未中毒"), [5, 2]);
    }

    #[test]
    fn early_empty_reads_sleep_outside_the_lock_and_preserve_submillisecond_budget() {
        let mock = driver();
        let device = open(&mock).expect("打开成功");
        let now = std::cell::Cell::new(Duration::ZERO);
        let mut reads = 0;
        let mut sleeps = Vec::new();
        let result = device.recv_with_clock(
            Duration::from_micros(1500),
            || {
                reads += 1;
                assert!(reads <= 5, "空返后不应忙等");
                now.get()
            },
            |delay| {
                assert!(device.io.try_lock().is_ok());
                assert!(sleeps.len() < 2, "到期后不应继续等待");
                sleeps.push(delay);
                now.set(now.get() + delay);
            },
        );
        assert!(matches!(result, Err(BusError::Timeout { waited_ms: 1 })));
        assert_eq!(
            sleeps,
            [Duration::from_millis(1), Duration::from_micros(500)]
        );
        assert_eq!(*mock.waits.lock().expect("测试锁未中毒"), [1, 0]);
    }

    #[test]
    fn send_and_recv_do_not_enter_the_driver_together() {
        let mock = Arc::new(MockDriver {
            hold_for_overlap: true,
            ..MockDriver::new()
        });
        mock.inbound.lock().expect("测试锁未中毒").push_back(
            wire::encode(&CanFrame::new(CanId::standard_const(0x201), vec![7]).expect("合法帧"))
                .expect("编码成功"),
        );
        let device = Arc::new(open(&mock).expect("打开成功"));
        let barrier = Arc::new(Barrier::new(3));

        let sender = {
            let device = Arc::clone(&device);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                device.send(&CanFrame::new(CanId::standard_const(0x100), vec![1]).expect("合法帧"))
            })
        };
        let receiver = {
            let device = Arc::clone(&device);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                device.recv(Duration::ZERO).map(|_| ())
            })
        };

        barrier.wait();
        sender.join().expect("发送线程未 panic").expect("发送成功");
        receiver
            .join()
            .expect("接收线程未 panic")
            .expect("接收成功");
        assert_eq!(mock.max_active.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dll_failures_explain_where_to_install_the_driver() {
        let missing = dll_load_fault("zlg:0", Path::new("zlgcan.dll"), "找不到指定的模块");
        assert_eq!(missing.code().domain(), Domain::Bus);
        assert!(missing.message().contains("zlgcan.dll"), "{missing}");
        assert!(
            missing
                .hint()
                .is_some_and(|hint| hint.contains("ZLG CAN 驱动") && hint.contains("程序目录")),
            "{missing}"
        );

        let symbol = dll_symbol_fault("zlg:0", Path::new("zlgcan.dll"), "ZCAN_Receive");
        assert!(symbol.message().contains("ZCAN_Receive"), "{symbol}");
        assert!(symbol.hint().is_some_and(|hint| hint.contains("匹配")));
    }
}
