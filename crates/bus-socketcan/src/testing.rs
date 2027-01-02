//! 测试夹具：临时 vcan 通道。
//!
//! 三个 crate 的集成测试都要"建一条用完即删的 vcan"，重复实现不仅啰嗦，
//! 还各自踩同一个并发坑：多个测试进程同时 `ip link add` 时 netlink 会短暂
//! 返回 EBUSY。这里统一重试，避免覆盖率统计因偶发失败而误报 0%。

use std::process::Command;
use std::time::Duration;

/// 经典 CAN 接口的 MTU，也是经典帧的身位上限。
pub const CAN_MTU: u32 = 16;
/// CAN-FD 接口的 MTU。内核在发送路径上按 `dev->mtu >= CANFD_MTU`
/// 允许 FD 帧，后端的能力探测用同一条判据。
pub const CANFD_MTU: u32 = crate::CANFD_MTU;

/// 重试退避：等内核 rtnl 把上一轮的链路操作结算完（并发时 netlink 先回 EBUSY）。
const RETRY_BACKOFF: Duration = Duration::from_millis(50);

/// 一个用完即删的 vcan 通道。丢弃时自动 `ip link del`。
#[derive(Debug)]
pub struct VcanGuard {
    name: String,
}

impl VcanGuard {
    /// 建一条以标签区分的 vcan。需要 root 与 vcan 模块。
    ///
    /// 建不起来时返回 `None` **并打印原因**——跳过必须留痕，否则"全绿"会
    /// 掩盖没测。
    pub fn create(tag: &str) -> Option<Self> {
        Self::create_with_mtu(tag, None)
    }

    /// 建一条 MTU 指定为 72 的 vcan：内核据此允许收发 FD 帧。
    pub fn create_fd(tag: &str) -> Option<Self> {
        Self::create_with_mtu(tag, Some(CANFD_MTU))
    }

    /// 建一条 MTU 指定为 16 的 vcan：只有经典帧身位。
    pub fn create_classic_only(tag: &str) -> Option<Self> {
        Self::create_with_mtu(tag, Some(CAN_MTU))
    }

    fn create_with_mtu(tag: &str, mtu: Option<u32>) -> Option<Self> {
        let mut last_error = String::new();
        let pid = std::process::id() % 10_000;
        let report = |err: &std::io::Error| eprintln!("跳过：无法运行 ip 创建 vcan {tag}（{err}）");
        for attempt in 0..10 {
            let suffix = (pid + attempt) % 10_000;
            let name = format!("v{suffix}{tag}");
            let added = Command::new("ip")
                .args(["link", "add", &name, "type", "vcan"])
                .output()
                .inspect_err(report)
                .ok()?;
            // 同名接口可能属于其他进程。只有 add 成功后才有权配置或删除。
            if !added.status.success() {
                last_error = String::from_utf8_lossy(&added.stderr).trim().to_owned();
                std::thread::sleep(RETRY_BACKOFF);
                continue;
            }
            let guard = Self { name };
            if let Some(mtu) = mtu {
                let set = Command::new("ip")
                    .args(["link", "set", guard.name(), "mtu", &mtu.to_string()])
                    .output()
                    .inspect_err(report)
                    .ok()?;
                if !set.status.success() {
                    last_error = String::from_utf8_lossy(&set.stderr).trim().to_owned();
                    drop(guard);
                    std::thread::sleep(RETRY_BACKOFF);
                    continue;
                }
            }
            let up = Command::new("ip")
                .args(["link", "set", guard.name(), "up"])
                .output()
                .inspect_err(report)
                .ok()?;
            if up.status.success() {
                return Some(guard);
            }
            last_error = String::from_utf8_lossy(&up.stderr).trim().to_owned();
            drop(guard);
            std::thread::sleep(RETRY_BACKOFF);
        }
        eprintln!("跳过：建 vcan {tag} 失败（{last_error}）");
        None
    }

    /// 通道名。
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl Drop for VcanGuard {
    fn drop(&mut self) {
        let _ = Command::new("ip")
            .args(["link", "del", &self.name])
            .output();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 独立确认当前网络命名空间能建链，避免夹具故障被当成环境跳过。
    fn can_create_vcan() -> bool {
        let name = format!("vp{}", std::process::id());
        let added = Command::new("ip")
            .args(["link", "add", &name, "type", "vcan"])
            .output();
        if !added.is_ok_and(|out| out.status.success()) {
            return false;
        }
        // 只有本次 add 成功的探针才由我们清理。
        let probe = VcanGuard { name };
        Command::new("ip")
            .args(["link", "set", probe.name(), "up"])
            .output()
            .is_ok_and(|out| out.status.success())
    }

    #[test]
    fn guard_creates_and_removes_the_channel() {
        let Some(guard) = VcanGuard::create("u") else {
            assert!(!can_create_vcan(), "独立探测可建链，但夹具创建失败");
            return;
        };
        let name = guard.name().to_owned();
        assert!(
            crate::available_channels().contains(&name),
            "{name} 应在通道列表里"
        );
        drop(guard);
        assert!(
            !crate::available_channels().contains(&name),
            "丢弃后通道应被删除"
        );
    }
}
