---
name: openape-session
description: 在同一个 daemon 交互会话中检查配置、核对代次、变更和回滚。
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
