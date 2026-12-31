//! 会话域的故障序号。集中在此，避免各处散落魔法数字。
//!
//! 序号是故障分类的载体：CLI 的退出码与界面面板都按（域, 序号）分辨"锁被
//! 占用"与"写入长度不符"，随手加一个新数字等于给上层加一个未登记类别。

/// 设备锁被占用或竞争失败。
pub const LOCK: u32 = 1;
/// 锁文件读写失败。
pub const LOCK_IO: u32 = 2;
/// 发帧失败。
pub const SEND: u32 = 3;
/// 本地执行（而非经 daemon）无法进行。
pub const LOCAL: u32 = 4;
/// 写入长度与目标变量不符。
pub const WRITE_LEN: u32 = 10;
/// 快照落盘失败。
pub const SNAPSHOT: u32 = 11;
/// 审计日志读写失败。
pub const AUDIT: u32 = 12;
/// 回滚失败。
pub const RESTORE: u32 = 13;
/// 标定页操作未生效。
pub const PAGE: u32 = 14;
/// 写入值超出 A2L 量程。
pub const RANGE: u32 = 15;
/// 触发录制未命中或未收齐。
pub const TRIGGER: u32 = 16;
/// 常时录制（MF4 + CSV）配置或落盘失败。
pub const RECORDER: u32 = 17;
/// 运行时切换采集配置失败。
pub const DAQ_RECONFIGURE: u32 = 18;
/// 写权仍由其他会话持有。
pub const LEASE_HELD: u32 = 20;
/// 写权租约已经超时。
pub const LEASE_EXPIRED: u32 = 21;
/// 写权令牌不是本服务签发过的令牌。
pub const LEASE_INVALID_TOKEN: u32 = 22;
/// 写权令牌的线格式不合法。
pub const LEASE_TOKEN_FORMAT: u32 = 23;
/// 写权租约已被显式接管。
pub const LEASE_TAKEN_OVER: u32 = 24;
/// 写权租约已经释放。
pub const LEASE_RELEASED: u32 = 25;
/// 驱动者署名不合法。
pub const LEASE_ACTOR: u32 = 26;
/// 写权租约时限不合法。
pub const LEASE_TTL: u32 = 27;
/// 系统随机源不可用，无法签发写权令牌。
pub const LEASE_ENTROPY: u32 = 28;
/// 采集来源没有原始帧通道，做不了依赖原始帧的能力。
pub const NO_FRAMES: u32 = 29;
/// 调用了来源没有声明的能力。
pub const CAPABILITY: u32 = 30;
/// 事件身份或序号无法继续分配（计数到顶或来源重复）。
pub const IDENTITY: u32 = 31;
/// 配置事务（快照、账本、守卫）失败。
pub const CONFIG_TX: u32 = 32;
/// 标定写批在产生副作用前被拒绝。
pub const WRITE_PREFLIGHT: u32 = 33;
