//! 共用的能力描述。声明提供入口和预检信息，设备权限仍由服务端按实时会话核验。
use crate::AssistedAction;

/// 一项操作到达业务处理器的路径。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// 无副作用的本机工具。
    Session,
    /// 人工界面与 MCP 共用的无参查询。
    Query,
    /// 绑定单次人工审批的动作。
    Approval,
    /// 纯视觉操作，无 MCP 入口。
    Visual,
}

impl Route {
    /// 是否须经桌面协作确认。
    pub const fn needs_approval(self) -> bool {
        matches!(self, Self::Query | Self::Approval)
    }
}

/// 操作的执行类别，区分只读、临时切页和真实写入。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// 读取设备或本机摘要。
    Read,
    /// 修改本机草稿、视图或文件。
    Local,
    /// 修改运行配置或连接状态。
    Control,
    /// 临时切页并恢复。
    PageSwitch,
    /// 受保护的标定写入。
    Write,
}

/// 入口须提示的权限条件。实际租约不可由描述替代。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Permissions {
    /// 受交互独占条件约束。
    pub interaction: bool,
    /// 需要设备写权。
    pub write: bool,
    /// 需要操作者明确确认。
    pub confirm: bool,
}

/// 人工界面与工具共享的静态描述。
#[derive(Debug, Clone, Copy)]
pub struct Capability {
    /// 跨入口的稳定操作标识。
    pub id: &'static str,
    /// 人工可见的操作名称。
    pub title: &'static str,
    /// 工具名，纯视觉项为空。
    pub tool: Option<&'static str>,
    /// 分发路径。
    pub route: Route,
    /// 仅本机只读路由具有执行标识，禁止将审批和视觉入口降级成本机调用。
    pub local_tool: Option<LocalTool>,
    /// 执行类别。
    pub effect: Effect,
    /// 特定操作的步骤标题。
    pub step: Option<&'static str>,
    /// 参数错误是否须使用固定信息以免回显载荷。
    pub private_arguments: bool,
    /// 权限要求。
    pub permissions: Permissions,
}

include!(concat!(env!("OUT_DIR"), "/capabilities.rs"));

/// 未注册的工具不能获得业务分发。
pub fn by_tool(name: &str) -> Option<&'static Capability> {
    ALL.iter().find(|entry| entry.tool == Some(name))
}

/// 按稳定标识查询，包括纯视觉项。
pub fn by_id(id: &str) -> Option<&'static Capability> {
    ALL.iter().find(|entry| entry.id == id)
}
