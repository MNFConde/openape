---
name: openape-session
description: 在 daemon 独占会话中检查配置、核对代次、变更和回滚，并在模拟 ECU 上核对写入、读回、恢复、写权释放与拒绝。
---

在空状态目录启动未连接的本机 daemon 后运行 `openape session --actor bench`。指定地址用
`openape --via-daemon=http://127.0.0.1:47711 session`。启动即申请独占交互权，
每 10 秒自动心跳。保持标准输入打开，每行一个 JSON 对象，等待同号结果后再继续。

```json
{"request_id":1,"op":"capabilities"}
{"request_id":2,"op":"effective"}
{"request_id":3,"op":"check","toml":"schema_version = 2\n"}
{"request_id":4,"op":"probe","toml":"schema_version = 2\n"}
```

检查结果，核对目标来源、命令行覆盖和已有字段。第 4 步在空配置没有硬件通道时预期返回 probe_unavailable，不能将它当作探测成功。
以下只用于断开连接的空白模拟工程。实际使用时替换为完整候选配置及刚回读的代次。
若步骤失败立即停止变更，查询 transactions 和 effective，禁止重放不确定的写入。

```json
{"request_id":5,"op":"apply","revision":0,"operation_id":"demo-apply","toml":"schema_version = 2\n[adapter]\nsource_id = \"test-bench\"\n"}
{"request_id":6,"op":"effective"}
{"request_id":7,"op":"rollback","revision":1,"operation_id":"demo-restore"}
{"request_id":8,"op":"effective"}
{"request_id":9,"op":"exit"}
```

exit 或输入结束释放交互权，异常断线后等待租约到期。交互权不包含 ECU 写权。

## 模拟 ECU 写入、核对、恢复、释放与拒绝闭环

`openape --help` 可定位到 `openape session --guide`，该命令无需连接 daemon 即可打印本指南。
本节保留单次 CLI 的 `read`/`write` 用法；正常写入不需要先启动 `session`，只在验证交互锁拒绝时临时占用一个会话。
若前面的空状态 daemon 仍占用 `47711`，先停止它，或改用空闲端口并同步替换后续的 `--listen` 与
`--via-daemon`。以下按安装包路径演示：在解压目录使用 `demo/test.elf`、`demo/elf-export-golden.a2l`。
命令以 `openape`/`openaped` 书写，安装包内可直接写成 `./openape`、`./openaped`（Windows 为 `.\openape.exe`、
`.\openaped.exe`），或先加入 `PATH`；源码树在仓库根改用 `fixtures/elf/test.elf`、`fixtures/a2l/elf-export-golden.a2l`。
`--via-daemon=URL` 是全局参数，自定义地址必须用等号形式并放在子命令前。

在终端 A 用新的空状态目录启动演示模拟 ECU，保持运行：

```sh
openaped --demo --listen 127.0.0.1:47711 --state-dir ./m9-04-write-state
```

`--demo` 自带进程内 sim-ecu UDP 回环、示例工程和动态曲线，不能再叠加 `--elf`、`--a2l`、`--config` 等参数。
经 daemon 写入时，快照与审计落在 daemon 的 `--state-dir`；`openape write --state-dir` 只对直连写入有效。
daemon 已装载示例工程，但 CLI 按符号编码 `--value` 仍需在本地给描述文件；本示例同时给 `--elf` 和 `--a2l`。

在终端 B 只读核对初始值（`cal_kp` 为 1.5f32，小端字节）：

```sh
openape --json --via-daemon=http://127.0.0.1:47711 read --channel demo --address 0x2090 --len 4
```

预期退出码 0，JSON 中 `channel` 为 `"demo"`、`address` 为 `"0x00002090"`、`len` 为 `4`、`data_hex` 为 `"00 00 c0 3f"`。

**拒绝与释放交互权**：在终端 C 启动独占会话并保持标准输入打开；启动即申请交互权并每 10 秒心跳：

```sh
openape --via-daemon=http://127.0.0.1:47711 session --actor bench
```

标准错误提示已获得独占交互权后，在终端 B 执行单次写入：

```sh
openape --json --via-daemon=http://127.0.0.1:47711 write --channel demo --elf demo/test.elf --a2l demo/elf-export-golden.a2l --symbol cal_kp --value 2.5 --actor bench
```

预期退出码 40、标准输出为空；标准错误为 JSON，`code` 为 `4004`，消息指出当前交互持有者正在独占操作并提示等待释放或由人工接管。
拒绝发生在取得写权之前（`WriteLease/Acquire` 被交互守卫拒绝），不会新增 `snapshots/` 快照或 `write-audit.jsonl` 记录，拒绝记在 `interaction.jsonl`，ECU 值仍为 `1.5`。
在终端 C 输入 `{"request_id":1,"op":"exit"}`（或关闭标准输入）释放交互权；预期输出 `status` 为 `"ok"`、`result` 为 `"exit"` 的 JSON，退出码 0。

**显式申请写权、写入与读回**：交互权释放后，在终端 B 重试同一条 `write` 命令。当前 CLI 没有独立的
`openape lease acquire/release` 子命令；`openape session` 的 JSON `op` 只支持 `capabilities`、`effective`、
`transactions`、`check`、`probe`、`connect`、`disconnect`、`apply`、`rollback`、`exit`，不含 `write`、`write_memory`、
`write_batch` 或写权申请/释放操作。单次 `openape write --via-daemon` 是显式写权路径：它先调用
`WriteLease/Acquire`（`kind=cli`，名称取 `--actor`），再把服务端令牌放入 `x-openape-lease` 调用
`Write/WriteMemory`，并在命令返回前调用 `WriteLease/Release`；取得写权后即使写入失败也会尝试释放，且不会借用其他会话令牌或自动接管。
不要省略 `--via-daemon=...`：直连写入不经过 daemon 写权租约，不能用于本闭环。

预期退出码 0；核对 JSON 的 `channel` 为 `"demo"`、`symbol` 为 `"cal_kp"`、`address` 为 `"0x00002090"`、
`before_hex` 为 `"00 00 c0 3f"`、`after_hex` 为 `"00 00 20 40"`、`snapshot_path` 位于状态目录的 `snapshots/` 下、
`audited_at` 非空。`range_checked` 为 `false` 时不得记作量程校验通过。再在终端 B 独立读回：

```sh
openape --json --via-daemon=http://127.0.0.1:47711 read --channel demo --address 0x2090 --len 4
```

预期退出码 0，`data_hex` 为 `"00 00 20 40"`；`./m9-04-write-state/snapshots/` 多一个快照，
`./m9-04-write-state/write-audit.jsonl` 多一条写入审计，`actor` 形如 `cli:bench@...`，输出与日志均不含令牌。

**恢复原值并再次核对**：再次执行经 daemon 的单点写入（同样显式申请并释放写权）：

```sh
openape --json --via-daemon=http://127.0.0.1:47711 write --channel demo --elf demo/test.elf --a2l demo/elf-export-golden.a2l --symbol cal_kp --value 1.5 --actor bench
```

预期退出码 0，`before_hex` 为 `"00 00 20 40"`、`after_hex` 为 `"00 00 c0 3f"`。再执行上一条 `read`，预期
`data_hex` 回到 `"00 00 c0 3f"`；此时共 2 个快照、2 条 `write-audit.jsonl` 记录。命令返回时本命令的写权已归还，
第二次写入因此能直接重新申请成功；后续可继续单次 CLI。`openape dataset restore` 是直连恢复命令，
不走 `--via-daemon` 路径，daemon 占用设备时不能替代本闭环的恢复步骤。需要再次验证拒绝时，重新启动一个 `session` 即可。
