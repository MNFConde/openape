//! 本机桌面代理。只发一次，超时或连接中断不得重发。
use openape_proto::AssistedAction;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpStream},
    time::Duration,
};

pub(crate) fn tools() -> [Value; 71] {
    [
        json!({"name":"marker_preview","description":"请求人工确认，在当前图表定位指定编号和微秒时刻的标记。仅调整视图。","inputSchema":{"type":"object","properties":{"number":{"type":"integer","minimum":0},"time_us":{"type":"integer","minimum":0}},"required":["number","time_us"],"additionalProperties":false}}),
        json!({"name":"workbench_group","description":"人工批准后操作当前页分组。assign 覆盖该组成员，其他操作 members 须为空。图表显隐 group 须为空。","inputSchema":{"type": "object", "properties": {"page": {"type": "string", "minLength": 1, "maxLength": 64}, "operation": {"type": "string", "enum": ["create", "remove", "collapse", "expand", "share", "split", "assign", "sort", "hide_chart", "show_chart"]}, "group": {"type": "string", "maxLength": 64}, "members": {"type": "array", "items": {"type": "string"}, "maxItems": 32, "uniqueItems": true}}, "required": ["page", "operation", "group", "members"], "additionalProperties": false}}),
        json!({"name":"experiment_publish","description":"请求发布桌面已预览的试验归档。仅本机选择材料和目标，逐次审批，复核后返回摘要。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"project_publish","description":"请求桌面发布已预览的工程包。用途、清单、路径均由人工指定和确认。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"project_binding_preview","description":"人工批准后共享桌面已生成的只读绑定预览。仅传显式映射文本，不接受路径；不导入、不写盘或设备。","inputSchema":{"type":"object","properties":{"channels":{"type":"string","maxLength":16384},"objects":{"type":"string","maxLength":16384}},"required":["channels","objects"],"additionalProperties":false}}),
        json!({"name":"project_descriptor_probe","description":"逐次人工批准后只读探测桌面已选并冻结的 ELF/A2L 内存快照并交叉校验。无参数，不接受路径，只返回计数与固定分类，不返回符号、自由文本、路径、原始值或解析错误。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"replay_report","description":"请求人工确认，将桌面当前回放的 MF4、统计图及可配对的样本密度、等高线、曲面和录制对比图保存在本机。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"replay_analysis","description":"经人工批准只读汇总桌面当前回放的离线分析结果，返回有界脱敏 JSON；不导出文件、不访问设备。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"session_channels_list","description":"逐次人工批准后查询主通道通道列表，只返回有界脱敏 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"session_report","description":"逐次人工批准后查询主通道会话参数，只返回有界脱敏 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"memory_read","description":"逐次人工批准后通过主通道按 32 位地址读取 1～256 字节原始内存（末字节不得越过 0xffffffff），只返回有界结构化 JSON，不申请写权。","inputSchema":{"type":"object","properties":{"address":{"type":"string","minLength":3,"maxLength":10,"pattern":"^0[xX][0-9a-fA-F]{1,8}$"},"len":{"type":"integer","minimum":1,"maximum":256}},"required":["address","len"],"additionalProperties":false}}),
        json!({"name":"calibration_audit_list","description":"逐次人工批准后查询主通道写入审计摘要，只返回有界脱敏 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"calibration_page_get","description":"逐次人工批准后通过主通道向 ECU 发送读页命令，只返回有界脱敏 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"adapter_capabilities","description":"逐次人工批准后查询主通道适配能力，只返回有界脱敏 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"configuration_read","description":"逐次人工批准后查询主通道配置摘要，只返回有界脱敏 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"adapter_config_effective","description":"逐次人工批准后查询主通道适配有效值，只返回有界脱敏 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"adapter_config_transactions","description":"逐次人工批准后查询主通道配置事务，只返回有界脱敏 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"adapter_config_check","description":"逐次人工批准后向主通道 dry-run 校验内联配置 TOML，不开设备、不写入或改变代次，只返回有界脱敏 JSON。","inputSchema":{"type":"object","properties":{"toml":{"type":"string","minLength":1,"maxLength":65536}},"required":["toml"],"additionalProperties":false}}),
        json!({"name":"recording_sample_stream","description":"人工逐次批准后只读查询主通道 · 录制样本，共享DAQ 时间、PID 与帧长度，订阅最多 1 秒、8 帧，不返回载荷字节。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"adapter_versioned_subscription","description":"人工逐次批准后只读查询主通道 · 版本订阅，共享版本、代次、序号、信号物理值与缺口，订阅最多 1 秒、8 帧，不返回载荷字节。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"telemetry_stream_values","description":"人工逐次批准后只读查询主通道 · 桌面观测，共享每帧最多 16 个信号物理值和帧摘要，订阅最多 1 秒、8 帧，不返回载荷字节。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"observation_stream_mixed","description":"人工逐次批准后只读查询主通道 · 混合观测，共享DAQ 帧长度和 CAN 物理值，订阅最多 1 秒、8 帧，不返回载荷字节。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"recording_live_continuous","description":"人工批准后按显式动作开始、暂停、恢复或停止本机连续录制。","inputSchema":{"type":"object","properties":{"operation":{"type":"string","enum":["start","pause","resume","stop"]}},"additionalProperties":false,"required":["operation"]}}),
        json!({"name":"recording_save_window","description":"人工批准后保存并重开当前单路窗口，不接受路径。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"recording_multi_track","description":"人工批准后保存并重开当前多路窗口，不接受路径。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"recording_playback_open","description":"人工批准后打开录制列表中已选录制的末段，不接受路径。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"session_channel_probe","description":"人工批准后探测指定本机 CAN 通道，可能短暂打开设备，不解锁。","inputSchema":{"type":"object","properties":{"channel":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Za-z0-9_.:-]+$"}},"additionalProperties":false,"required":["channel"]}}),
        json!({"name":"adapter_config_probe","description":"人工批准后按通道生成候选配置并探测设备锁，不应用配置。","inputSchema":{"type":"object","properties":{"channel":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Za-z0-9_.:-]+$"}},"additionalProperties":false,"required":["channel"]}}),
        json!({"name":"adapter_config_export","description":"人工批准后共享有效配置 v2 文档，包含连接地址、回放路径和字段映射。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"session_connect","description":"人工批准后按当前主通道配置连接 ECU，不重试。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"session_disconnect","description":"人工批准后断开主通道，写权随之失效。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"project_load","description":"人工批准后重载本机启动参数指定的工程，不接受路径。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"configuration_replace","description":"人工批准后整体应用桌面中人工编辑的配置草稿，不接受远程路径或文档。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"capture_set","description":"人工批准后按事件、预分频和完整信号列表替换主通道采集。","inputSchema":{"type":"object","properties":{"event":{"type":"integer","minimum":0,"maximum":65535},"divider":{"type":"integer","minimum":1,"maximum":255},"ids":{"type":"array","minItems":1,"maxItems":128,"uniqueItems":true,"items":{"type":"string","minLength":1,"maxLength":128}}},"additionalProperties":false,"required":["event","divider","ids"]}}),
        json!({"name":"daq_events_switch","description":"人工批准后切换已查询列表的事件，绑定原事件和目录代次。","inputSchema":{"type":"object","properties":{"list":{"type":"integer","minimum":0,"maximum":65535},"expected":{"type":"integer","minimum":0,"maximum":65535},"event":{"type":"integer","minimum":0,"maximum":65535}},"additionalProperties":false,"required":["list","expected","event"]}}),
        json!({"name":"project_a2l_export","description":"人工批准后从冻结 ELF 导出含符号和地址的 A2L，须列出全部角色。","inputSchema":{"type":"object","properties":{"measurements":{"type":"array","maxItems":2048,"items":{"type":"string","minLength":1,"maxLength":256}},"characteristics":{"type":"array","maxItems":2048,"items":{"type":"string","minLength":1,"maxLength":256}}},"additionalProperties":false,"required":["measurements","characteristics"]}}),
        json!({"name":"project_dbc_import","description":"人工批准后解析内联 DBC 并返回有界消息和信号清单。","inputSchema":{"type":"object","properties":{"text":{"type":"string","minLength":1,"maxLength":65536}},"additionalProperties":false,"required":["text"]}}),
        json!({"name":"project_cdf_import","description":"人工批准后解析内联 CDF 并按明确名称核对匹配项。","inputSchema":{"type":"object","properties":{"text":{"type":"string","minLength":1,"maxLength":65536},"names":{"type":"array","maxItems":256,"items":{"type":"string","minLength":1,"maxLength":128}}},"additionalProperties":false,"required":["text","names"]}}),
        json!({"name":"adapter_config_apply","description":"应用人工编辑的适配配置草稿并复读有效配置。","inputSchema":{"type":"object","properties":{"operation_id":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Za-z0-9_-]+$"},"expected_revision":{"type":"integer","minimum":0}},"additionalProperties":false,"required":["operation_id","expected_revision"]}}),
        json!({"name":"adapter_config_rollback","description":"回滚最近一次适配配置并复读有效配置。","inputSchema":{"type":"object","properties":{"operation_id":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Za-z0-9_-]+$"},"expected_revision":{"type":"integer","minimum":0}},"additionalProperties":false,"required":["operation_id","expected_revision"]}}),
        json!({"name":"workbench_calibration_panels","description":"在主通道标定网格选择单表零基单元格，或撤销最近一批本地编辑。","inputSchema":{"type":"object","properties":{"operation":{"type":"string","enum":["select","undo"]},"sheet":{"type":"string","maxLength":256},"cells":{"type":"array","maxItems":256,"items":{"type":"array","minItems":2,"maxItems":2,"items":{"type":"integer","minimum":0,"maximum":65535}}}},"additionalProperties":false,"required":["operation","sheet","cells"]}}),
        json!({"name":"workbench_portable_package","description":"将人工选定的便携包导入指定空目录，不加载设备。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"session_interactive_lease","description":"人工批准后一次申请、心跳确认并释放交互租约，不接管。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"session_write_lease","description":"人工批准后一次申请、复核并释放主通道写权，不接管。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"session_dual_channel","description":"人工批准后分别查询本机 A/B 通道状态，不传入端口。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"session_ecu_unlock","description":"人工批准后使用主通道现有授权服务请求 ECU 解锁一次。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"calibration_page_set","description":"按预期当前页切换主通道标定页并回读。","inputSchema":{"type":"object","properties":{"expected":{"type":"integer","minimum":0,"maximum":255},"target":{"type":"integer","minimum":0,"maximum":255}},"additionalProperties":false,"required":["expected","target"]}}),
        json!({"name":"script_host_runtime","description":"核查、隔离试运行、部署或回退无写权 Lua 宿主，部署前执行隔离样例。","inputSchema":{"type":"object","properties":{"operation":{"type":"string","enum":["inspect","trial","deploy","rollback"]},"source":{"type":"string","maxLength":65536}},"additionalProperties":false,"required":["operation","source"]}}),
        json!({"name":"calibration_raw_write","description":"人工核对单个标定符号、地址和前后字节，独占复核后写入。","inputSchema":{"type":"object","properties":{"expected":{"type":"object","properties":{"mode":{"type":"string","enum":["elf_only","with_a2l"]},"entries":{"type":"array","minItems":1,"maxItems":1,"items":{"type":"object","properties":{"symbol":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Za-z0-9_.]{1,64}$"},"address":{"type":"string","minLength":3,"maxLength":10,"pattern":"^0[xX][0-9a-fA-F]{1,8}$"},"raw_hex":{"type":"string","minLength":2,"maxLength":64,"pattern":"^[0-9a-fA-F]+$"}},"required":["symbol","address","raw_hex"],"additionalProperties":false}}},"required":["mode","entries"],"additionalProperties":false},"target":{"type":"object","properties":{"mode":{"type":"string","enum":["elf_only","with_a2l"]},"entries":{"type":"array","minItems":1,"maxItems":1,"items":{"type":"object","properties":{"symbol":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Za-z0-9_.]{1,64}$"},"address":{"type":"string","minLength":3,"maxLength":10,"pattern":"^0[xX][0-9a-fA-F]{1,8}$"},"raw_hex":{"type":"string","minLength":2,"maxLength":64,"pattern":"^[0-9a-fA-F]+$"}},"required":["symbol","address","raw_hex"],"additionalProperties":false}}},"required":["mode","entries"],"additionalProperties":false}},"additionalProperties":false,"required":["expected","target"]}}),
        json!({"name":"calibration_dataset_restore","description":"按已批准的符号和原始字节批量恢复同模式快照。","inputSchema":{"type":"object","properties":{"expected":{"type":"object","properties":{"mode":{"type":"string","enum":["elf_only","with_a2l"]},"entries":{"type":"array","minItems":1,"maxItems":64,"items":{"type":"object","properties":{"symbol":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Za-z0-9_.]{1,64}$"},"address":{"type":"string","minLength":3,"maxLength":10,"pattern":"^0[xX][0-9a-fA-F]{1,8}$"},"raw_hex":{"type":"string","minLength":2,"maxLength":64,"pattern":"^[0-9a-fA-F]+$"}},"required":["symbol","address","raw_hex"],"additionalProperties":false}}},"required":["mode","entries"],"additionalProperties":false},"target":{"type":"object","properties":{"mode":{"type":"string","enum":["elf_only","with_a2l"]},"entries":{"type":"array","minItems":1,"maxItems":64,"items":{"type":"object","properties":{"symbol":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Za-z0-9_.]{1,64}$"},"address":{"type":"string","minLength":3,"maxLength":10,"pattern":"^0[xX][0-9a-fA-F]{1,8}$"},"raw_hex":{"type":"string","minLength":2,"maxLength":64,"pattern":"^[0-9a-fA-F]+$"}},"required":["symbol","address","raw_hex"],"additionalProperties":false}}},"required":["mode","entries"],"additionalProperties":false}},"additionalProperties":false,"required":["expected","target"]}}),
        json!({"name":"script_intent_write","description":"隔离运行 Lua 一拍，仅当唯一意图与人工批准的标定地址和字节一致时写入。","inputSchema":{"type":"object","properties":{"expected":{"type":"object","properties":{"mode":{"type":"string","enum":["elf_only","with_a2l"]},"entries":{"type":"array","minItems":1,"maxItems":1,"items":{"type":"object","properties":{"symbol":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Za-z0-9_.]{1,64}$"},"address":{"type":"string","minLength":3,"maxLength":10,"pattern":"^0[xX][0-9a-fA-F]{1,8}$"},"raw_hex":{"type":"string","minLength":2,"maxLength":64,"pattern":"^[0-9a-fA-F]+$"}},"required":["symbol","address","raw_hex"],"additionalProperties":false}}},"required":["mode","entries"],"additionalProperties":false},"target":{"type":"object","properties":{"mode":{"type":"string","enum":["elf_only","with_a2l"]},"entries":{"type":"array","minItems":1,"maxItems":1,"items":{"type":"object","properties":{"symbol":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Za-z0-9_.]{1,64}$"},"address":{"type":"string","minLength":3,"maxLength":10,"pattern":"^0[xX][0-9a-fA-F]{1,8}$"},"raw_hex":{"type":"string","minLength":2,"maxLength":64,"pattern":"^[0-9a-fA-F]+$"}},"required":["symbol","address","raw_hex"],"additionalProperties":false}}},"required":["mode","entries"],"additionalProperties":false},"source":{"type":"string","minLength":1,"maxLength":65536}},"additionalProperties":false,"required":["expected","target","source"]}}),
        json!({"name":"session_health","description":"人工批准后共享主通道健康状态脱敏摘要，返回版本化 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"diagnostics_metrics","description":"人工批准后共享主通道运行指标脱敏摘要，返回版本化 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"diagnostics_faults","description":"人工批准后共享主通道最近故障脱敏摘要，返回版本化 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"project_catalog","description":"人工批准后共享主通道工程目录脱敏摘要，返回版本化 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"daq_events_query","description":"人工批准后共享主通道DAQ 事件脱敏摘要，返回版本化 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"task_history","description":"每次人工确认后查询主通道跨重启的脱敏任务步骤，按序号倒序最多 32 条，不重放设备操作。","inputSchema":{"type":"object","properties":{"before":{"type":"integer","minimum":0},"task":{"type":"string","pattern":"^[0-9a-fA-F]{32}$"}},"additionalProperties":false}}),
        json!({"name":"operation_history","description":"请求人工批准，查看本次工作台会话最近 32 条协作事件，可用 follow_seconds 持续订阅 1～60 秒的序号、时间、任务、来源、动作与进度，不含参数、路径或设备值。","inputSchema":{"type":"object","properties":{"follow_seconds":{"type":"integer","minimum":1,"maximum":60}},"additionalProperties":false}}),
        json!({"name":"session_status","description":"请求桌面确认并查询主通道写权和标定目录","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"calibration_batch_write","description":"主通道一次提交 1～256 项共至多 1024 个物理值。逐项核对完整形状和原值，人工批准后写前再次核查，失败逆序恢复，未知结果禁止自动重试。","inputSchema":{"type":"object","properties":{"changes":{"type":"array","items":{"type":"object","properties":{"symbol":{"type":"string","pattern":"^[A-Za-z0-9_.]{1,64}$"},"shape":{"type":"array","items":{"type":"integer","minimum":1,"maximum":1024},"maxItems":5},"expected":{"type":"array","items":{"type":"number"},"minItems":1,"maxItems":1024},"values":{"type":"array","items":{"type":"number"},"minItems":1,"maxItems":1024}},"required":["symbol","shape","expected","values"],"additionalProperties":false},"minItems":1,"maxItems":256}},"required":["changes"],"additionalProperties":false}}),
        json!({"name":"calibration_write","description":"请求人工确认主通道单个标量写入并回读。原值须匹配，未知结果禁止重试。","inputSchema":{"type":"object","properties":{"symbol":{"type":"string"},"expected":{"type":"number"},"value":{"type":"number"}},"required":["symbol","expected","value"],"additionalProperties":false}}),
        json!({"name":"calibration_selection","description":"请求人工确认，按通道汇总当前工程各页去重标定符号并载入桌面选量；不读写设备。","inputSchema":{"type":"object","properties":{"channel":{"type":"string","enum":["A","B"]}},"required":["channel"],"additionalProperties":false}}),
        json!({"name":"calibration_read_values","description":"逐次人工批准后只重读当前标定选量中的指定对象；优先复用桌面已持写权，否则临时取得并释放，返回有界脱敏数值，不写入设备。","inputSchema":{"type":"object","properties":{"symbols":{"type":"array","minItems":1,"maxItems":16,"uniqueItems":true,"items":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Za-z0-9_.]{1,64}$"}}},"required":["symbols"],"additionalProperties":false}}),
        json!({"name":"calibration_prepare","description":"逐次人工批准后对桌面当前暂存批次执行预检；优先复用桌面已持写权，否则临时取得并释放，只返回计数与脱敏符号，不写入设备。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"calibration_stage_preview","description":"逐次人工批准后只读试算拟暂存值，不修改真实暂存、不访问设备；返回有界差值摘要。","inputSchema":{"type":"object","properties":{"edits":{"type":"array","minItems":1,"maxItems":16,"items":{"type":"object","properties":{"symbol":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Za-z0-9_.]{1,64}$"},"values":{"type":"array","minItems":1,"maxItems":64,"items":{"type":"number"}}},"required":["symbol","values"],"additionalProperties":false}}},"required":["edits"],"additionalProperties":false}}),
        json!({"name":"calibration_page_diff","description":"逐次人工批准后优先复用桌面已持写权，否则临时取得并释放；比较两个 ECU 页并恢复进入时的页且核对，结果不含地址或原始字节，不写入标定值。","inputSchema":{"type":"object","properties":{"reference":{"type":"integer","minimum":0,"maximum":255},"working":{"type":"integer","minimum":0,"maximum":255}},"required":["reference","working"],"additionalProperties":false}}),
        json!({"name":"calibration_dataset_diff","description":"逐次人工批准后比较调用方内联的有界数据集，不读取文件、不接收路径、不访问设备；结果不含地址或原始字节。","inputSchema":{"type":"object","properties":{"left":{"type":"object","properties":{"mode":{"type":"string","enum":["elf_only","with_a2l"]},"entries":{"type":"array","minItems":1,"maxItems":64,"items":{"type":"object","properties":{"symbol":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Za-z0-9_.]{1,64}$"},"address":{"type":"string","minLength":3,"maxLength":10,"pattern":"^0[xX][0-9a-fA-F]{1,8}$"},"raw_hex":{"type":"string","minLength":2,"maxLength":64,"pattern":"^[0-9a-fA-F]+$"}},"required":["symbol","address","raw_hex"],"additionalProperties":false}}},"required":["mode","entries"],"additionalProperties":false},"right":{"type":"object","properties":{"mode":{"type":"string","enum":["elf_only","with_a2l"]},"entries":{"type":"array","minItems":1,"maxItems":64,"items":{"type":"object","properties":{"symbol":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Za-z0-9_.]{1,64}$"},"address":{"type":"string","minLength":3,"maxLength":10,"pattern":"^0[xX][0-9a-fA-F]{1,8}$"},"raw_hex":{"type":"string","minLength":2,"maxLength":64,"pattern":"^[0-9a-fA-F]+$"}},"required":["symbol","address","raw_hex"],"additionalProperties":false}}},"required":["mode","entries"],"additionalProperties":false}},"required":["left","right"],"additionalProperties":false}}),
        json!({"name":"workbench_pages","description":"人工批准后读取或调整工况页与跨页选量。operation 与附加字段须严格匹配，仅修改桌面视图，不访问设备、文件或日志。","inputSchema":{"type":"object","properties":{"operation":{"type":"string","enum":["snapshot","show_page","add_page","rename_page","move_page","close_page","copy_selection_to_page","move_selection_to_page","transfer_signal"]},"index":{"type":"integer","minimum":0},"target":{"type":"integer","minimum":0},"name":{"type":"string","minLength":1,"maxLength":64},"id":{"type":"string","minLength":1,"maxLength":256},"move_item":{"type":"boolean"}},"required":["operation"],"additionalProperties":false}}),
        json!({"name":"workbench_selection","description":"人工批准后读取或调整当前页信号选量与共轴状态。operation 与 id 须匹配，不访问设备、文件或日志。","inputSchema":{"type":"object","properties":{"operation":{"type":"string","enum":["snapshot","toggle_signal","remove_signal","clear_selection","toggle_coaxis"]},"id":{"type":"string","minLength":1,"maxLength":256}},"required":["operation"],"additionalProperties":false}}),
        json!({"name":"workbench_timeline_cursors","description":"人工批准后读取双游标读数或设置、清除桌面游标。readout 必须给出 ids、a_us 与 b_us；不访问设备、文件或日志。","inputSchema":{"type":"object","properties":{"operation":{"type":"string","enum":["snapshot","readout","set_cursors","clear_cursors"]},"ids":{"type":"array","items":{"type":"string","minLength":1,"maxLength":256},"maxItems":256,"uniqueItems":true},"a_us":{"type":"integer","minimum":0},"b_us":{"type":"integer","minimum":0}},"required":["operation"],"additionalProperties":false}}),
        json!({"name":"workbench_layout_export","description":"人工批准后共享当前已由人工选择导出目标并生成预览的布局导出脱敏计数；无参数，不接受路径，不写文件、不访问设备，实际导出仍须人工在桌面确认。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
    ]
}

/// 保留旧版文本错误，同时接受经审批的结构化诊断。
#[derive(Debug, serde::Deserialize)]
#[serde(untagged)]
pub(crate) enum Failure {
    Text(String),
    Diagnostic(Box<openape_diag::Diagnostic>),
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self::Text(message)
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        Self::Text(message.into())
    }
}

fn has_fixed_arguments(name: &str) -> bool {
    matches!(
        name,
        "calibration_batch_write"
            | "adapter_config_check"
            | "project_a2l_export"
            | "project_dbc_import"
            | "project_cdf_import"
            | "adapter_config_apply"
            | "adapter_config_rollback"
            | "workbench_calibration_panels"
            | "workbench_portable_package"
            | "session_interactive_lease"
            | "session_write_lease"
            | "session_dual_channel"
            | "session_ecu_unlock"
            | "calibration_page_set"
            | "script_host_runtime"
            | "calibration_raw_write"
            | "calibration_dataset_restore"
            | "script_intent_write"
            | "project_descriptor_probe"
            | "workbench_layout_export"
            | "calibration_read_values"
            | "calibration_prepare"
            | "calibration_stage_preview"
            | "calibration_page_diff"
            | "calibration_dataset_diff"
            | "memory_read"
    )
}

pub(crate) fn call(
    name: &str,
    arguments: Value,
    progress: Option<Value>,
) -> Result<String, Failure> {
    let action: AssistedAction =
        match serde_json::from_value(json!({"name":name,"arguments":arguments})) {
            Ok(action) => action,
            Err(_) if has_fixed_arguments(name) => {
                return Err(format!("MCP_ARGUMENT: {name} 参数不符合固定结构").into());
            }
            Err(error) => return Err(format!("MCP_ARGUMENT: {error}").into()),
        };
    openape_proto::validate_view_action(&action)?;
    let encoded = serde_json::to_vec(&action).map_err(|_| "MCP_ARGUMENT: 无法编码请求")?;
    if encoded.len() >= openape_proto::ASSIST_LINE_LIMIT {
        return Err("MCP_ARGUMENT: 协作请求超过传输上限".into());
    }
    if let AssistedAction::CalibrationSelection { channel } = &action
        && !matches!(channel.as_str(), "A" | "B")
    {
        return Err("MCP_ARGUMENT: channel 只接受 A 或 B".into());
    }
    let port = std::env::var("OPENAPE_ASSIST_PORT")
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|p| *p > 0)
        .ok_or("MCP_OFFLINE: 请先启用桌面协作并设置 OPENAPE_ASSIST_PORT")?;
    let stream = TcpStream::connect_timeout(
        &SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into(),
        Duration::from_secs(2),
    )
    .map_err(|e| format!("MCP_OFFLINE: {e}"))?;
    if let AssistedAction::OperationHistory {
        follow_seconds: Some(seconds),
    } = action
    {
        return follow(stream, &action, seconds, progress)
            .map_err(|_| "MCP_STOP: 订阅已断开，需重新批准".to_owned())?;
    }
    exchange(stream, &action)
        .map_err(|e| format!("MCP_UNKNOWN: {e}，请核对桌面记录，禁止自动重试"))?
}

fn follow(
    mut stream: TcpStream,
    action: &AssistedAction,
    seconds: u8,
    progress: Option<Value>,
) -> std::io::Result<Result<String, Failure>> {
    use crate::assist_feed::{self, FeedError};
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.set_read_timeout(Some(Duration::from_secs(35)))?;
    serde_json::to_writer(&stream, action)?;
    stream.write_all(b"\n")?;
    let mut line = String::new();
    BufReader::new((&stream).take(4096)).read_line(&mut line)?;
    if line != "OPENAPE-FEED-1\n" {
        return Ok(serde_json::from_str(&line)?);
    }
    stream.set_nonblocking(true)?;
    let result = std::thread::Builder::new().name("mcp-history".into()).spawn(move || -> std::io::Result<_> {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        runtime.block_on(async {
            let socket = tokio::net::TcpStream::from_std(stream)?;
            let (_owner, stop) = assist_feed::stop_channel();
            let mut frames=Vec::new();
            let mut bytes=0;
            let receive=assist_feed::follow_approved(socket,None,stop,Default::default(),|frame| {
                let value=json!(frame);
                bytes+=value.to_string().len();
                if bytes>512*1024 {return Err(FeedError::Output)}
                if let Some(token)=progress.as_ref() {
                    let msg=json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":token,"progress":frames.len()+1,"message":value.to_string()}});
                    let mut out=std::io::stdout().lock();
                    writeln!(out,"{msg}").and_then(|_|out.flush()).map_err(|_|FeedError::Output)?;
                }
                frames.push(value);
                Ok(())
            });
            let summary=tokio::time::timeout(Duration::from_secs(u64::from(seconds)+4),receive).await.map_err(std::io::Error::other)?.map_err(std::io::Error::other)?;
            if summary.gaps != 0 {
                return Ok(Err(Failure::from(format!("MCP_STOP: 协作事件缺口至 #{}，请核对历史并重新授权",summary.watermark))));
            }
            Ok(Ok(json!({"watermark":summary.watermark,"gaps":summary.gaps,"frames":frames}).to_string()))
        })
    })?.join().map_err(|_|std::io::Error::other("订阅线程退出"))??;
    Ok(result)
}

fn exchange(
    mut stream: TcpStream,
    action: &AssistedAction,
) -> std::io::Result<Result<String, Failure>> {
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.set_read_timeout(Some(Duration::from_secs(90)))?;
    serde_json::to_writer(&stream, action)?;
    stream.write_all(b"\n")?;
    let mut response = String::new();
    let mut reader = BufReader::new(stream.take(1024 * 1024));
    reader.read_line(&mut response)?;
    if matches!(
        action,
        AssistedAction::WorkbenchPages { .. }
            | AssistedAction::WorkbenchSelection { .. }
            | AssistedAction::WorkbenchTimelineCursors { .. }
            | AssistedAction::SessionChannelsList {}
            | AssistedAction::SessionReport {}
            | AssistedAction::MemoryRead { .. }
            | AssistedAction::CalibrationAuditList {}
            | AssistedAction::CalibrationPageGet {}
            | AssistedAction::AdapterCapabilities {}
            | AssistedAction::ConfigurationRead {}
            | AssistedAction::AdapterConfigEffective {}
            | AssistedAction::AdapterConfigTransactions {}
            | AssistedAction::AdapterConfigCheck { .. }
            | AssistedAction::ExperimentPublish {}
            | AssistedAction::ProjectBindingPreview { .. }
            | AssistedAction::ProjectDescriptorProbe {}
            | AssistedAction::WorkbenchLayoutExport {}
            | AssistedAction::RecordingLiveContinuous { .. }
            | AssistedAction::RecordingSaveWindow { .. }
            | AssistedAction::RecordingMultiTrack { .. }
            | AssistedAction::RecordingPlaybackOpen { .. }
            | AssistedAction::SessionChannelProbe { .. }
            | AssistedAction::AdapterConfigProbe { .. }
            | AssistedAction::AdapterConfigExport { .. }
            | AssistedAction::SessionConnect { .. }
            | AssistedAction::SessionDisconnect { .. }
            | AssistedAction::ProjectLoad { .. }
            | AssistedAction::ConfigurationReplace { .. }
            | AssistedAction::CaptureSet { .. }
            | AssistedAction::DaqEventsSwitch { .. }
            | AssistedAction::ProjectA2lExport { .. }
            | AssistedAction::ProjectDbcImport { .. }
            | AssistedAction::ProjectCdfImport { .. }
            | AssistedAction::AdapterConfigApply { .. }
            | AssistedAction::AdapterConfigRollback { .. }
            | AssistedAction::WorkbenchCalibrationPanels { .. }
            | AssistedAction::WorkbenchPortablePackage { .. }
            | AssistedAction::SessionInteractiveLease { .. }
            | AssistedAction::SessionWriteLease { .. }
            | AssistedAction::SessionDualChannel { .. }
            | AssistedAction::SessionEcuUnlock { .. }
            | AssistedAction::CalibrationPageSet { .. }
            | AssistedAction::ScriptHostRuntime { .. }
            | AssistedAction::CalibrationRawWrite { .. }
            | AssistedAction::CalibrationDatasetRestore { .. }
            | AssistedAction::ScriptIntentWrite { .. }
            | AssistedAction::SessionHealth {}
            | AssistedAction::RecordingSampleStream {}
            | AssistedAction::AdapterVersionedSubscription {}
            | AssistedAction::TelemetryStreamValues {}
            | AssistedAction::ObservationStreamMixed {}
            | AssistedAction::DiagnosticsMetrics {}
            | AssistedAction::DiagnosticsFaults {}
            | AssistedAction::ProjectCatalog {}
            | AssistedAction::DaqEventsQuery {}
            | AssistedAction::CalibrationBatchWrite { .. }
            | AssistedAction::CalibrationWrite { .. }
            | AssistedAction::CalibrationReadValues { .. }
            | AssistedAction::CalibrationPrepare {}
            | AssistedAction::CalibrationStagePreview { .. }
            | AssistedAction::CalibrationPageDiff { .. }
            | AssistedAction::CalibrationDatasetDiff { .. }
            | AssistedAction::MarkerPreview { .. }
    ) && let Some(nonce) = response
        .strip_prefix("OPENAPE-CHECK ")
        .and_then(|v| v.strip_suffix('\n'))
        && nonce.len() == 16
        && nonce.bytes().all(|b| b.is_ascii_hexdigit())
    {
        reader.get_mut().get_mut().write_all(response.as_bytes())?;
        response.clear();
        reader.read_line(&mut response)?;
    }
    Ok(serde_json::from_str(&response)?)
}
