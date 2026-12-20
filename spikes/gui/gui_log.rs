//! 输出窗口、显卡和字体初始化错误，避免静默失败。
pub fn init() {
    struct Log;
    impl log::Log for Log {
        fn enabled(&self, _: &log::Metadata) -> bool {
            true
        }
        fn log(&self, record: &log::Record) {
            eprintln!("{}", record.args());
        }
        fn flush(&self) {}
    }
    log::set_logger(&Log).expect("安装原型日志");
    log::set_max_level(log::LevelFilter::Warn);
}
