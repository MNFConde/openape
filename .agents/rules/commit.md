# 提交信息格式规范（Conventional Commits）

> 作用范围：本仓库所有提交。安装钩子（一次性，本地配置不入库）：`git config core.hooksPath .githooks`

> 本文件为提交相关经验/坑的**必选登记处**：后续任何提交相关教训，必须在本文件
> 「经验与坑」节登记精简版；详情另存 cairn/ 知识专题文档并附指针（沉淀层已初始化），不得只沉淀在会话记忆里。

## 一、标准完整格式

```
<类型>(<可选范围>): <主题描述>

<可选正文：为什么这么改，改动了什么逻辑，解决了什么问题>

<可选脚注：BREAKING CHANGE: <描述> / Closes #123, #456>
```

## 二、核心类型速查表

| 类型 | 含义 | 版本号 |
|---|---|---|
| feat | 新增功能 | MINOR |
| fix | 修复 Bug | PATCH |
| docs | 仅文档 | — |
| style | 格式调整，不影响逻辑 | — |
| refactor | 既非修 Bug 也非加功能 | — |
| perf | 性能优化 | PATCH |
| test | 测试用例 | — |
| build | 构建系统/外部依赖 | — |
| ci | CI/CD 配置 | — |
| chore | 杂项，不涉及 src/test | — |
| revert | 回滚 | — |

## 三、编写规范

**主题行**：类型开头 + 冒号空格；祈使句/现在时；结尾无句号；不以 ASCII 大写字母/编号开头；整行 ≤72 显示列（全角按 2 列计）。

**正文**：解释"为什么改"和"怎么改的"；每行 ≤72 显示列；有效行 ≤20 行（脚注段不计入）——超过通常意味着该拆分提交，或先把根因/论证沉淀到 `docs/` 后附指针。

## 四、钩子强制项 vs 语义人工项

- **钩子强制**：结构、类型白名单、冒号后空格、主题非空/无句号/首字符规则、显示宽度、正文有效行数、`BREAKING CHANGE:`/`Closes #` 格式、空信息拦截；豁免 `Merge`/`Revert`/`fixup!`/`squash!` 与 `#` 注释行。
- **语义人工项**：类型选型是否准确、是否真在解释"为什么"、是否真算 BREAKING——靠提交者判断与 review。

## 五、质量门禁流水线（命令单一源）

> 本节是门禁命令的**唯一源**；根 AGENTS.md、docs/ 地图、台账只指针回指。流水线固定顺序：格式化 → 静态零警告 → 测试 → 安全审计，再加文档三检查。

```
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo audit
python3 script/check-links.py
python3 script/check-frontmatter.py
python3 script/check-markers.py
cargo build --locked -p openape-cli
python3 -B script/check-capabilities.py --openape target/debug/openape --require-complete-events
python3 -B script/test_check_capabilities.py
python3 -B -m unittest discover -s script -p 'test_mutation*.py'
cargo test --locked -p openape-format-mf4 --features asammdf-interop --test events asammdf_reads
OPENAPE_ASAMMDF_INTEROP=1 cargo test --locked -p openape-desktop-source --test live_recording marks_during_pause
cargo semver-checks check-release --baseline-rev origin/main
```

- cargo 四条自 workspace 脚手架落地（todo M1）起生效；此前文档三检查即门禁。
- `cargo semver-checks` 自 M5-15 起生效：守公开面 semver（D-17/D-20），改动 L1 契约 crate（cal-core / xcp-proto / proto）公开面后必跑。网络失败/离线时与 cargo audit 同口径用 `--offline`。
- 2026-12-27 更正：`openape-script` 已随 main 快进 `65d6788` 入库；按基线缺失期的摘除规定，移除 `--exclude openape-script` 及 CI 的 `exclude` 入参，恢复全仓 semver 检查。
- **CI 是本节的下游副本，不是另一个源**：[.github/workflows/ci.yml](../../.github/workflows/ci.yml) 逐 job 复刻上面的命令（push main 与 PR 都跑，M5-14 落地）。改本节必须同步改工作流；反之报告 CI 缺某项检查时改的是工作流，不是往这里加条款。
- 触发细则（python3 / python / py -3 / uv run 四级探测，Windows 商店占位 stub 问题）单一源见 [script/scripts.md](../../script/scripts.md) 台账——本开发机实际执行 `uv run --no-project python script/{name}.py`。
- 版本约束只钉一处（workspace 根 Cargo.toml 的 workspace.dependencies）；升级后必须跑全量测试 + `cargo audit`，勿随手升级。
- **批量机械改写后跑未使用符号扫描**：perl/sed/脚本批量改写会静默丢测试属性/函数——`cargo clippy --all-targets` 的 dead_code 警告即探测器，改写后该类警告必须清零。
- 提交信息门禁 = commit-msg 钩子（安装与活性证明见「钩子安装」节）。
- **前端构建检查不进本流水线、也不挂提交钩子**：`npm ci && tsc --noEmit && vite build` 耗时长且依赖本地 node 环境，挂 pre-commit 只会逼人用 `--no-verify`，连带绕过 commit-msg 校验。以独立脚本 `script/frontend-check.sh` 提供，跑在 CI 的 `frontend` job（口径见 [docs/13-deployment.md](../../docs/13-deployment.md#前端构建与产物)）。

## 六、提交前自检清单

- [ ] 首行 `类型: 主题`，冒号后带空格，类型与改动性质匹配
- [ ] 主题为祈使句/现在时，结尾无句号，不以 ASCII 大写/编号开头
- [ ] 主题行 ≤72 显示列；正文解释了"为什么"，每行 ≤72 列、有效行 ≤20 行
- [ ] 破坏性变更已注明 `BREAKING CHANGE: <描述>`；关联 Issue 用 `Closes #xxx`
- [ ] 质量门禁全绿（第五节流水线）
- [ ] CJK 写入完整性闸已过（第七节）
- [ ] 本轮做过批量机械改写（perl/sed/脚本）：未使用符号扫描已跑且清零
- [ ] 产物有变更时，验收口径适用项已过（「验收口径」节）
- [ ] 提交后核对钩子确有通过输出（无输出或"跳过格式校验" = 门没活着，查 `core.hooksPath`、执行位与 python 环境）

## 七、非 ASCII 写入完整性（启用：本项目为 CJK 项目）

AI 侧写入偶发把 CJK 字符坏成 U+FFFD 替换符，且能静默混进提交（肉眼扫 diff 难察觉）。三件防线：

- **提交信息一律走文件**：`git commit -F <file>`，不用命令行内联（内联串不可 grep、坏字符不可见）。
- **提交前过闸**：`grep -c $'\xEF\xBF\xBD'` 扫全部改动文件与提交信息文件，**零命中才放行**。文档里引用该符号一律写转义形式 `\xEF\xBF\xBD`、不写字面替换符——否则闸门永远非零、形同虚设。
- **命中按字节级修复**：按 UTF-8 字节序列匹配替换（如 perl `-pe` 字节替换），不做编码层转换（转换会引入二次歧义）。

## 八、提交相关经验与坑（必选登记）

- 2026-12-29 增加 protobuf 字段虽兼容旧线格式，仍可能破坏公开 Rust 结构体构造。批次补充信息采用可选元数据，保留兼容性检查，见 D-42。
> 提交相关教训必须在本节登记精简版（详情另存 cairn/ 知识专题文档并附指针），供提交时一眼可见。

### 1. Windows 商店 python 占位 stub 骗过探测

- 坑：商店占位 python.exe 会被 `command -v` 找到但一跑就败（本开发机 python/python3 即如此，py 未装），探测误判"有 python"而钩子实际不执行校验。
- 对策：钩子薄壳探测用 `$cand -c "import sys"` 实跑判定，不只看 `command -v`；本开发机依赖第 4 级 `uv run --no-project python` 探测命中。
- 校验：装完钩子立即做活性双探针（坏信息必须被拒、好信息必须通过），见「钩子安装」节。
- 详情：就地展开（commit-msg 薄壳注释；2026-11-04 初始化时本机实测）。

### 2. 钩子 sh 文件被 CRLF 破坏

- 坑：Windows autocrlf 环境下 checkout 把 sh 钩子行尾转成 CRLF，sh 解析失败或行为异常，格式门静默失效。
- 对策：`.gitattributes` 钉 `.githooks/commit-msg text eol=lf`。
- 校验：`grep -c $'\r' .githooks/commit-msg` 为零。
- 详情：就地展开（`.gitattributes` 注释）。

### 3. commit -m 内联信息不可审

- 坑：内联在命令行上的提交信息不落文件，CJK 坏字符不可 grep、不可见，能静默进历史。
- 对策：提交信息一律 `git commit -F <file>`；提交前对改动文件与信息文件跑 U+FFFD 零命中闸。
- 校验：`grep -c $'\xEF\xBF\xBD' <files>` 零命中才提交。
- 详情：见「非 ASCII 写入完整性」节（就地承担完整职能）。

### 4. 正文写成超长整句会被钩子拒

- 坑：AI 侧习惯把"为什么改"写成一条不断行的长句；钩子按全角 2 列算显示宽度，单行 137 列直接被拒（`格式错误：正文第 2 行显示宽度 137 列，超过 72 列`），提交失败但容易误以为已提交。
- 对策：提交信息先写文件，正文手动按 ≤72 列断行；提交前用 `.githooks/commit-msg <file>` 预检，再 `git commit -F`。
- 校验：预检输出「提交信息格式校验通过」；`git log --oneline -1` 确认新提交存在。
- 详情：就地展开（2026-11-05 M0-2 文档提交实测，重排后才通过）。

### 5. 主题里的英文词首字母大写会被钩子拒

- 坑：主题写成 `docs: M0-3 spike 结论落文档`，钩子报「主题英文首字母不要大写」——它检查的是主题中**首个英文词**的首字母，里程碑编号（`M0-3`、`D-13`）与专名（`Rust`、`OpenAPE`）都在管辖范围内，唯一豁免是放在括号里（`（D-13）` 实测通过）。
- 对策：主题以中文开头，编号与专名放进括号或改成小写（`docs: 记录 m0-3 spike 结论（grpc-web 流式可行）`）。
- 校验：`.githooks/commit-msg <file>` 预检通过后再 `git commit -F`。
- 详情：就地展开（2026-11-05 M0-3 提交实测，首次被拒后改主题才通过）。

### 6. 正文行数有上限，论证写长了要拆提交

- 坑：把根因、取舍、验证三段都塞进一条 message，正文 21 行被拒（`格式错误：正文有效行数 21 行，超过 20 行`）。这与第 4 条是两条独立闸：一个管单行宽度，一个管总行数。
- 对策：message 只留"为什么这么改"的骨架；论证、数据、对照细节沉到 `docs/` 或 `cairn/`，message 里给指路的一句。
- 校验：预检输出「提交信息格式校验通过」。
- 详情：就地展开（2026-11-05 M3-01 提交实测，删掉两行合并句后通过）。

### 7. `git add -A` 会把文档混进代码提交

- 坑：代码改动提交时用 `git add -A`，同一工作区里未提交的 `docs/` 与 `fixtures/README.md` 一起被带走，message 只写了代码，内容与描述不符；且这类提交事后要 `--amend` 修，而 amend 又会重跑一遍格式闸。
- 对策：**按路径 `git add <具体路径>`**；确需全量时先 `git status --short` 看清单，并在 message 里交代混入的文档改动。
- 校验：`git show --stat HEAD` 确认文件清单与 message 所述一致。
- 详情：就地展开（2026-11-05 M3-01 提交实测，amend 两次才把文档改动写进 message）。

### 8. `grep -c` 零命中时返回 1，会把 `&&` 链断在提交前

- 坑：把闸门串成 `grep -c $'\xEF\xBF\xBD' <files> && git add … && git commit`。文件干净（命中数 0）时 `grep -c` 的退出码是 **1**，整条链静默停下——命令看起来跑完了，实际提交没发生，只有一句 `exit code 1` 提示。
- 对策：闸门**单独跑并把计数打印出来**（或显式 `grep … || true`），提交命令不接在 `&&` 链尾；提交后一律 `git log --oneline -1` 核对主题。
- 校验：`git log --oneline -1` 出现本次主题；`git status --short` 的改动已清空。
- 详情：就地展开（2026-11-07 M4 写入面提交实测：U+FFFD 闸零命中导致提交未执行，首轮误以为已提交）。

### 9. 主题的首个英文词不能全大写，专有名词开头会被拒

- 坑：主题写成 `feat(format-mf4): MDF4 写出端落 crate…`，钩子拒绝（`格式错误：主题英文首字母不要大写`）。专有名词（MDF4、XCP、UI）全大写开头满足不了"首个英文词小写"的闸，改一次多跑一轮预检。
- 对策：主题开头放小写英文动词，或直接以中文开句、把专有名词放后（如 `feat(format-mf4): 搭起 MDF4 写出端，第三方互测过关`）。
- 校验：`.githooks/commit-msg <file>` 预检通过后再 `git add` 具体路径。
- 详情：就地展开（2026-11-08 M5-02 提交实测，改写主题后通过）。

### 10. WSL 里非 login shell 的 cargo 是旧版本

- 坑：`wsl -d Ubuntu-24.04 -- bash tmp/x.sh` 走非 login shell，PATH 落在
  `/usr/bin/cargo`（1.75），解析不了 workspace 的 `resolver = "3"`，报
  「resolver setting 3 is not valid」；同一命令写成 `bash -lc` 就正常，容易
  误判成 workspace 配置坏了。
- 对策：脚本开头统一 `export PATH="$HOME/.cargo/bin:$PATH"`；门禁命令一律
  落成 `tmp/*.sh` 再调，不靠 login shell 继承。
- 详情：就地展开（2026-11-11 RH-01 执行时实测，`cargo --version` 双探针确认）。

### 11. 抓 lint 清单时 cargo 不重放缓存的警告

- 坑：用 `--message-format=json` 抓 `clippy::expect_used` 等清单做批量修复，
  第二轮（源码没动）输出为空，清单"假空"，脚本静默零命中还报成功。
- 对策：抓清单前 `find crates -name '*.rs' -exec touch {} +` 逼它重编译，
  或 `cargo clean -p <crate>`；清单为空时先确认是不是缓存命中。
- 详情：就地展开（2026-11-11，`total=0` 与上一轮 `total=95` 对照发现）。

### 12. PowerShell → wsl.exe 的引号会被重新拼接

- 坑：`wsl -- bash -lc "… $(grep …) …"` 里的命令替换与内层双引号被
  PowerShell 与 wsl.exe 各自处理一遍，结果把文件内容当命令执行，凭空在仓库
  根留下 `,` 之类的空文件。
- 对策：复杂脚本一律落地成 `tmp/*.sh`，命令行只传路径；`$HOME`、`$?` 这类
  变量也放进脚本里，不在 PowerShell 侧拼。
- 详情：就地展开（2026-11-11，误执行后删掉 `,` 空文件并改用脚本封装）。

### 13. CI 装系统工具别走 apt

- 坑：2026-11-11 连续两轮 CI 的四个 job 都卡在
  `apt-get install protobuf-compiler`——runner 解析不了
  `archive.ubuntu.com` / `security.ubuntu.com`，编译一行都没跑。表现是
  "稳定地红"，不是偶发；main 与 PR 一起红，容易误判成代码问题。
- 对策：工具走预编译包。protoc 已抽成 `.github/actions/setup-protoc`
  （GitHub Releases 取 zip，与 checkout 同一条出网路径），版本钉在
  action.yml 默认值里；apt 只留在有 `|| true` 兜底且随后直接判结果的地方。
- 校验：push 后 workflow 全绿；本地用同一版本 protoc 能编通
  `crates/proto`（`PROTOC=... cargo clippy -p openape-proto`）。
- 详情：就地展开（2026-11-11 RH-01 收尾实测）。

### 14. 删 pub 方法会被 semver job 拦下

- 坑：本节只写"改 L1 契约 crate（cal-core / xcp-proto / proto）公开面
  后必跑 semver-checks"，但 CI 的 semver job 对**全 workspace 每个 crate**
  都跑 baseline 对比。删掉 `DaqCapture::set_paused` 即被
  `inherent_method_missing` 判为需要 major，PR 红。
- 对策：0.x 阶段删公开方法就 bump workspace 版本（那本就是 breaking
  窗口），别只改代码；本地先复验再推：
  `cargo semver-checks check-release --baseline-rev origin/main -p <crate>`（单个 crate 就不必带 `--exclude`）。
- 校验：semver job 绿（0.x 的 minor 变化时它把检查全部 skip）。
- 详情：就地展开（2026-11-11，0.2.0 → 0.3.0）。

### 15. 中文提交正文超宽

内联正文容易漏检显示宽度。先落消息文件，逐行核宽并预扫编码，再用钩子校验。见 cairn/code-quality.md（2026-12-26）。

### 16. 同步 workspace 锁时漏改独立原型锁

- 坑：`b1ca4f5` 只更新根 `Cargo.lock`，未同步 Windows `egui`、`gpui`
  两个 mixed 原型的独立 `Cargo.lock`，导致其 `--locked` 构建因
  `socket2` 依赖变化失败。
- 对策：修改 workspace 依赖或 workspace 锁后，同步受影响原型的独立锁文件；
  `65d6788` 同步两处锁文件后 CI 通过。
- 校验：Windows 两个 mixed 原型均能 `--locked` 构建，CI 回归通过。
- 详情：由主会话统一沉淀至 cairn。

## 九、钩子安装

一次性执行（本地配置，不入库，不自动推送）：

```
git config core.hooksPath .githooks
```

装完立即做**活性双探针**（钩子探测 python 失败时会静默放行，装了 ≠ 活着）：

```
echo "bad message no type prefix" > /tmp/probe-bad.txt
echo "docs: 活性探针" > /tmp/probe-good.txt
.githooks/commit-msg /tmp/probe-bad.txt    # 期望非零退出 + 格式错误输出（拒）
.githooks/commit-msg /tmp/probe-good.txt   # 期望零退出 + 校验通过输出（过）
```

（用消息文件而非管道——git 实际就以文件路径调钩子，且管道 stdin 在部分环境不可读。）

## 十、验收口径（产物层，按条件启用）

> 代码层门禁见第五节；本节管**产物**对不对，判定与细则依据见 vibe-project-init `references/acceptance.md`。本项目按档判定结果：

2026-12-20 更正：首版开发阶段只执行适用的自动检查，原逐里程碑真机抽验和逐次 golden 人工确认统一迁至 M9。2026-12-23 排期更正：现场扩展与 AI 适配改为 M9，原人工验收顺延为 M10。未解释的差异仍阻止合入。

- [ ] 档一·权威校验器（**适用，M3 起**）：A2L 导出件用 a2lfile 重新解析 + 版本降级检查，零 fatal 零 error 才算过
- [ ] 档二·golden 基线（**适用，M3 落地**）：ELF→A2L 导出与 CDF 解析做字节级 golden 测试，fixtures 入库；更新 golden 须自动对比原基线、校验预期差异并留档，人工复核集中到 M10；纯重构以字节零 diff 为通过线
- [ ] 档三·人工抽验（**适用，M1 起建清单**）：首版 M10 集中真机抽验——周立功 CAN-FD 卡 + 目标 ECU，检查点矩阵随 M1 产出；发现问题按"发现 → 固化进 fixtures/golden → 门禁覆盖"回路回灌
- 档四·决策日志：**不适用**——无运行时判定通道；条件成立时按 `references/acceptance.md` 启用
