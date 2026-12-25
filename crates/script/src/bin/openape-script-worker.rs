//! 受限脚本工作进程入口。
//!
//! 这个进程只做一件事：按角色（`OPENAPE_SCRIPT_ROLE`）从标准输入读请求、把
//! 编译或执行做完、把结果写回标准输出。它不碰硬件、不碰 daemon 状态、不读任何
//! 现场目录——编译与执行都在 daemon 之外的受限进程里（M9-03.07）。

fn main() {
    std::process::exit(openape_script::worker::run_worker());
}
