# BossAgent 软件架构文档

> **版本** v0.18（M6 缺陷复核回写） · **日期** 2026-12-08 · **状态** M0–M5 与 M6 三个阶段（A / B / C）均已落地，安装包已在开发机完成打包验收；M5「模拟面试」、M4「单目标沟通与换微信」、M3「定制简历」与 M2「简历与匹配」已通过自动化验证（M4 的平台交互全部打进程内 mock，M5 的面试流程全部打 mock Pi），真实平台的「招呼 → 消息 → 换微信」端到端、只读页面探针回传、真实 ChromeDriver 拉起、真实模型驱动的「上传 → 档案 → 匹配」「建议草案 → 审阅 → 定制简历」「8 题技术面 → 报告」端到端、真实模型下的确认卡片 / 失败横幅 / 面试恢复、干净机器（虚拟机）上的安装与首启、打包版的真实登录与采集、M1 的真实 Chrome 端到端与 MQTT spike 实跑仍待人工验收 · **作者** dxy
> **依据** 《BossAgent 需求文档（PRD）》v0.19 · **参考项目** BossFlow（`../BossFlow/BossFlow-main`）· BossKit（`../BossKit/BossKit-main`）· mcp-boss-zp（`../mcp-boss-zp/mcp-boss-zp-main`） · **Agent 平台** Pi（`@earendil-works/pi-coding-agent` 1.6.x，随包文档 `docs/rpc.md`、`docs/json.md`、`docs/rpc-commands.md`、`docs/mcp.md`、`docs/extensions.md`、`docs/skills.md`、`docs/sessions.md`、`docs/session-format.md`、`docs/models.md`、`docs/configuration.md`、`docs/security.md`、`docs/cli.md`、`docs/windows.md`）

---

## 目录

- [0. 文档信息](#0-文档信息)
- [1. 架构目标与约束](#1-架构目标与约束)
- [2. 技术选型与依赖](#2-技术选型与依赖)
- [3. 系统上下文](#3-系统上下文)
- [4. 容器视图](#4-容器视图)
- [5. 组件视图](#5-组件视图)
- [6. Pi 集成设计](#6-pi-集成设计)
- [7. 关键流程](#7-关键流程)
- [8. 并发与资源所有权](#8-并发与资源所有权)
- [9. 接口设计](#9-接口设计)
- [10. 数据架构](#10-数据架构)
- [11. 安全与信任边界](#11-安全与信任边界)
- [12. 横切关注点](#12-横切关注点)
- [13. 非功能需求映射](#13-非功能需求映射)
- [14. 测试与验证策略](#14-测试与验证策略)
- [15. 架构决策记录](#15-架构决策记录)
- [16. 风险与技术债](#16-风险与技术债)
- [17. 里程碑映射](#17-里程碑映射)
- [附录 A：Pi RPC 命令与事件速查](#附录-api-rpc-命令与事件速查)
- [附录 B：Sidecar JSONL Schema](#附录-bsidecar-jsonl-schema)
- [附录 C：错误码总表](#附录-c错误码总表)
- [附录 D：WebDriver 脚本与选择器清单](#附录-dwebdriver-脚本与选择器清单)
- [附录 E：Skill 与工具确认矩阵](#附录-eskill-与工具确认矩阵)
- [附录 F：settings 键全集](#附录-fsettings-键全集)

---

## 0. 文档信息

### 0.1 目的与范围

本文档是 PRD §0.1 所留白的"技术方案文档"：把 PRD 的功能需求（`F-xx-xx`）、Agent 能力规格（PRD §4）、数据模型（PRD §5）与架构概览（PRD §6）落实为可直接指导开发的技术架构——进程拓扑、容器与组件分解、关键流程时序、接口契约、并发与安全模型、数据架构，以及架构决策记录（ADR）。

本文档**包含**：模块划分与依赖规则、接口目录与跨模块契约 schema、关键时序、状态机、并发/锁/节流/熔断模型、表级设计与索引策略、令牌与信任边界、测试策略、里程碑映射。

本文档**不包含**：代码实现、UI 视觉稿与组件清单、`SKILL.md` 全文（位于资源目录）、完整 SQL DDL（§10.2 给出表级设计，DDL 在 M0 以 `V1__baseline.sql` 落地）。

### 0.2 读者

- 开发者（主笔与后续贡献者）：按 §5、§9、§10 开发；按 §15 理解"为什么这样设计"。
- 评审者：按 §1、§15、§16 评审架构合理性与风险。

### 0.3 约定

| 约定 | 含义 |
|---|---|
| 视图层级 | 采用 C4 模型：§3 系统上下文（L1）、§4 容器（L2）、§5 组件（L3）；不画代码级（L4） |
| 需求追溯 | 组件与接口标注所服务的 PRD 功能编号 `F-xx-xx` / 验收标准 `AC-xx-x`；PRD 章节以 `PRD §n` 表示 |
| ADR | 架构决策记录编号 `ADR-0xx`，集中在 §15；§1.4 提供摘要 |
| 术语 | 沿用 PRD 附录 B；本文新增术语在首次出现处解释 |
| 图 | mermaid；节点标签一律用双引号包裹 |
| 契约 | 跨模块契约（REST 信封、WS 信封、MCP 确认预览、sidecar 消息）给出完整 JSON 示例；其余接口只给目录表格 |

### 0.4 与 PRD 的关系

PRD 定义"做什么与为什么"，本文档定义"怎么做"。编写本文档时核对了 Pi 1.6.0 随包文档与三个参考项目源码，发现 PRD v0.4 §4.1 / §6.3 / §6.5 若干条目与实际能力不符，已在 **PRD v0.5** 中修正（见 PRD §0 变更记录）；本文档 §15 的 ADR-002 ~ ADR-005、ADR-011、ADR-012 记录了这些偏差的背景、候选与决定。v0.2 评审修订进一步把用户批准、统一账号、平台写预占、建议审阅与任务恢复落实为服务端强制契约，并同步 **PRD v0.6**（ADR-016 ~ ADR-020）。**v0.3 开发就绪评审修订**（同步 **PRD v0.7**）逐条复核了 Pi 随包文档与 BossFlow / BossKit / mcp-boss-zp 源码：补齐 M0 第一天即会碰到的缺口（子进程 env 白名单与令牌隔离 §6.1、开发模式 Origin 白名单 §5.4 / §9.1、自管 Pi 目录与模型就绪门控 ADR-021、`ws://` 注入验证项与回退 §14.1 / ADR-009、Pi 包目录定位 §6.1、会话目录递归扫描 §6.7、`tool_execution_end.result` 包装形状 §6.6）；修正被源码推翻的断言（CDP 9333 为 BossAgent 自有默认而非来自 BossFlow、BossFlow `webRequest` 只覆盖 REST、BossFlow MCP 工具 38 个、BossKit `normalize_message` 不含电话规则、视口归因、Cookie 过期检测归因）；落实平台写安全 20 项（`superseded`、`channel` 入指纹、`attempted` 在 CONNACK 后、`already_sent` 5 分钟窗口、`already_greeted` upsert、待核对 `resolve` 与 `not_sent`、熔断 scope 矩阵、未登录不熔断、明确身份不一致一律熔断（尝试点前 `released`、点后 `rejected`）、页面会话身份探针、`rejected` 收窄、`get_conversation` 本地优先、ADR-022 ChromeDriver 启动归属、招呼卡片导航、MQTT spike 提前、M4 拆分、换微信判定统一、交换卡片占位、错误码补全、`pending` 行生命周期、执行器等待 `WRITE_IN_PROGRESS`）。两者后续若再冲突：需求以 PRD 为准，实现以本文档为准，并补 ADR。

**v0.4 M0 实现回写**（2026-12-03）：M0「脚手架打通」已按本架构落地并实机联调（Windows 11 · Electron 37.10 · Rust 后端 · React 渲染进程 · Pi 1.6.0 · Python sidecar），§14.1 十二项清单逐项记录结论。据此修订：§5.3 / §5.4 / §7.1 / §9.1 / ADR-009（**打包版渲染进程改为 Rust 同源托管**，原 `file://` 方案作废——Chromium 对 `file://` 页面发出 `Origin: null`，无法做精确 Origin 白名单；同源后 REST 与 `ws://` 升级请求均由一个 URL 前缀覆盖注入，M0 实测无需 IPC 中继回退）、ADR-021（清单 #12 结论：表单写 `models.json`；重启生效；Pi 自选默认模型的行为说明）、§6.1 / §6.7 / §6.9 / 附录 A（Pi 实测行为：显式 `--session-dir` 下会话文件**不**按 cwd 分子目录且懒创建；未指定模型时 Pi 自行默认选中首个可用模型；重启先进入 `Stopping`；`registerCommand` handler 返回 void）、§9.2（M0 新增 provider / messages / diagnostics / restart 202 端点）、§9.3（快照字段）、§10.5 / §12.2 / §12.3（日志文件命名 `app.<YYYY-MM-DD>.log`、环境变量全集、health 实际形状）、§5.8（实际仓库结构）、§16（两项风险关闭，新增技术债）。其中测试数字与验收结论仅属于当次执行记录。

**v0.5 M0 审核修复回写**（2026-12-03，同步 PRD v0.8）：修复生命周期重叠操作与旧 monitor 误伤新进程、Pi 自动模型绕过显式选择、open 票据刷新丢失、批准通知不可恢复、streaming 静默中断、`models.json` 非原子写及 jobs 基线缺列；新增 `GET /api/confirmations`、V2 增量迁移与共享 streaming 确认守卫。可选 Pi 配置导入明确排至 M6。真实 provider 端到端、Windows 手工场景仍待闭环，不能以历史测试数字替代本轮验证。

**v0.6 M1 开发中回写（一）**（2026-12-03）：M1 开工评审固定四项实现决策（ADR-023）：(1) 应用关闭独立为 `POST /api/system/shutdown`，`POST /api/tasks/current/stop` 回归 PRD 语义「只停当前任务」，任何情况下不关应用；(2) 自动重试按 PRD §3.2 收窄为「仅读请求、首次 + 最多 3 次、指数退避 + 抖动」，登录 / 采集任务不自动重试；(3) 任务启动时序明确为「占槽 → 非阻塞加锁 → CDP 预检 → 落库 → 发事件 → spawn」，锁守卫随任务体生存、队列结构不存锁，早期失败按逆序释放；(4) sidecar 的 PyInstaller 打包顺延至 M6，M0 真实模型端到端验收并入 M1 人工验收。据此修订 §2.3 / §5.3 / §7.1 / §7.5 / §7.6 / §8.2 / §9.2 / §12.1 / §12.5 / §14.1 / §16 / §17。本段只记录设计决策，不代表 M1 已验证；M1 验证结论待里程碑收尾时回写 §14.2。

**v0.7 M1 实现回写（二）**（2026-12-04，同步 PRD v0.9）：M1「采集与岗位库」的 S1–S9 已全部落地于 `main`（M0 之后的 28 个功能 / 测试 / spike 提交，`f2e3eb2` … `0298cd5`；本文档的回写是随后的第 29 个提交），§14.2 记录当次自动化验证结果。据此修订：§2.1 / §2.2（实际依赖——无 `md-5` / `cookies` / `url`，`tokio-tungstenite` 仅 `connect`，测试专用 `tokio-rustls` + `webpki-roots`）、§4.3 / §4.4（端口先绑定后探测、遗留 Chrome 自动关闭、退出与删方向时关闭已登记实例）、§5.1 / §5.4 / §5.5 / §5.6 / §5.7 / §5.8（实际模块与仓库结构、worker 线程模型、`before_agent_start` 内联随包技能）、§7.1 / §7.5 / §7.6（退出序列、登录 `pending`、断点续采）、§8.2 / §9.2 / §9.3 / §9.4 / §9.6 / §9.8（已实现端点、11 个工具、`process_partial` 可选字段、`max_jobs` 语义）、§10.2 / §10.5（`similarity_key` 改为 sha256、新增路径）、§11.5 / §12.1 / §12.2 / §12.5 / §13 / §16 / §17、§14.1–§14.4（v0.7 验证记录、M1 验收表、测试矩阵与 AC 映射）、附录 B / C / E / F，新增 ADR-024 并修订 ADR-011（spike 交付物）。与 PRD 的唯一偏差（`similarity_key` 的哈希算法）已同步进 PRD。真实 Chrome、真实模型端到端与 MQTT spike 实跑属于待人工验证项，不以自动化测试数字替代。

**v0.8 M1 缺陷复核回写**（2026-12-04）：统一账号设置读取改为 fail-closed，损坏或读取失败不得当作首次绑定；sidecar 广播 `Lagged` 以 `SIDECAR_EVENT_LOST` 失败并重启，不再静默继续；删除方向由任务 reservation 与 `ProjectDelete` 浏览器锁双重保护；退出先停止并等待活动任务收尾，超时后才进入既有有界强杀；`WorkerError` 快照由 sidecar 落盘、Rust 校验入库，失败任务保留 `partial_file / pending_details` 续采入口；修正跨组合 `combo_new`、stdin EOF 停止与 Cookie 域名边界。Web 任务流以连接代际隔离旧请求，仅新连接首快照允许低 seq 重置，日志按游标分页补齐；Jobs 空方向 / 非法筛选不再遗留 loading。详见 §7–§9、§14.1–§14.3、ADR-016 / ADR-023 / ADR-024 与附录 C。

**v0.9 应用内扫码登录回写**（2026-12-04，同步 PRD v0.10）：桌面端默认以隔离、非持久化的模态 `BrowserWindow` 展示 BOSS 官方登录页；第三方页面不加载应用 preload，也不进入运行时令牌注入范围。Electron 主进程轮询自己的临时 session，将白名单 Cookie 经带运行时令牌的回环 REST 直交 Rust；Rust 在完整登录任务与浏览器锁内验证账号，再以可选 `cookies + headless` 的 sidecar `login` 命令把登录态写入方向 `.chrome_profile` 并复用原有导出 / 绑定链路。新建临时 headless 实例由 Rust 收尾关闭，复用的同方向实例保留；外部 Chrome 和 MCP `request_login` 路径不变。新增 ADR-025，并同步 §4–§5、§7.5、§9.2 / §9.6、§11.5、§14 与附录 B。真实扫码和重启后采集仍需人工验收，不以 fake sidecar 测试替代。

**v0.10 M2 实现回写**（2026-12-05，同步 PRD v0.11）：M2「简历与匹配」的 S1–S9 已全部落地于 `main`（M1 之后的 18 个功能 / 测试提交，`e75b275` … `dd5a74d`——最后一个是纯测试清理，把测试与示例里出现的真实样本文件名换成合成的「示例-后端工程师」；本文档的回写是随后的第 19 个提交），§14.2 记录当次自动化验证结果。实现要点：简历原件与提取文本落在方向工作区 `resume/`，`pdf-extract` / `docx-rs` / `encoding_rs` 负责取文本（已用用户提供的真实中文简历样本验证，ADR-026）；Pi 经 `get_resume` 读文本、经 `upsert_profile_items` 写入**待确认**档案项（`source_quote` 由服务端在原文定位，定位不到的项逐条拒绝）；档案页审阅（编辑 / 合并 / 拆分 / 拒绝 / 全部确认）后，已确认档案进入画像摘要，任何档案变更都由去抖调度器对全库岗位重评（ADR-013）；匹配分析经独立写工具 `save_job_assessments` 持久化为 `agent_assessment`，工具总数由 31 变为 32（ADR-027）。据此修订：§1.4、§2.1 / §2.2（实际依赖）、§5.1 / §5.4 / §5.7 / §5.8（模块、组件、技能与仓库结构）、§6.2、§7.6 / §7.8（重评时序与 M2 流程）、§9.2–§9.4（端点、事件、18 个工具）、§10.5 / §10.7（简历文件命名、档案项状态机）、§13、§14.1–§14.4（v0.10 验证记录、M2 验收表、测试矩阵与 AC 映射）、§16 / §17、附录 C / E，新增 ADR-026 / ADR-027 并修订 ADR-002 / ADR-013 / ADR-018。`evidence` 快照模块顺延至 M3（只服务定制简历）。真实 Pi 驱动的端到端属于待人工验证项，不以 mock Pi 测试替代。

**v0.11 M3 实现回写**（2026-12-05，同步 PRD v0.12）：M3「定制简历」的阶段 1–8 已全部落地于 `main`（M2 之后的 9 个提交 `c2786aa` … `5f00335`——依次是证据模块、建议草案服务、定制简历服务、REST、MCP 工具、`tailor-resume` 技能与两批 Web；本文档的回写是随后的第 10 个提交），§14.2 记录当次自动化验证结果。实现要点：Agent 经 `save_resume_suggestions` 为每个岗位保存**一份**建议草案（重新保存即 `revision + 1` 并清空审阅层），可选的 `jd_requirements` 与每条的 `jd_quote` 非空时须（空白折叠后）逐字出现在岗位 JD 中；用户在「简历 → 建议审阅」做的接受 / 拒绝 / 编辑写入独立的审阅层 `decisions_json`（整单原子），编辑过文本或重新绑定（rebind）的条目回到 `pending`、必须重新明确接受，`avoid` 不可批准；Agent 重读最新决定后经 `save_tailored_resume` 生成定制简历，每块内容都必须绑定已确认档案项或「已批准且文本未变」的建议条目，证据快照在保存时冻结；界面编辑器经 `PUT /api/tailored/:id` 保存时，与上一版完全相同的内容块豁免校验（ADR-028）。工具总数由 18 变为 23（12 读 + 11 写）；F-04-08 固定岗位随 M3 实现（`pinned_job_id` 必须属于 Agent 当前方向，否则 404 且不下发）。据此修订：§1.4、§5.1 / §5.4 / §5.7 / §5.8（模块、组件、技能与仓库结构）、§6.8、§7.9（M3 流程）、§9.2 / §9.4（端点与 23 个工具）、§10.2 / §10.5 / §10.6 / §10.7（存储、文件、证据校验与建议状态机）、§14.1–§14.4（v0.11 验证记录、M3 验收表、测试矩阵与 AC 映射）、§16 / §17、附录 C / E，新增 ADR-028。与原计划的差异：编辑建议文本**不做持久化降级 risk**，而是要求 rebind 后才能接受（接受未重绑的编辑条目 → `EVIDENCE_STALE{reason: text_changed}`）；对话来源档案项只能由界面经 REST 创建，Agent 无法伪造 `source_ref`；固定岗位的界面呈现是输入框上方的固定条（而非右侧面板）。PDF / DOCX 导出、F-07-06 与 OCR 仍为 P1。真实模型驱动的端到端属于待人工验证项，不以 mock Pi 测试替代。

**v0.12 M4 实现回写**（2026-12-06，同步 PRD v0.13）：M4「单目标沟通与换微信」的阶段 1–9 已全部落地于 `main`（M3 之后的 10 个提交 `b55bcfa` … `76b5866`——依次是传输层与平台写安全基件、会话读取与同步、平台写执行链与 MQTT 通道、MCP 沟通工具组与 `hr-communication` 技能、Web M4a、WebDriver / ChromeDriver 与只读探针、页面招呼与页面消息通道、换微信与「在浏览器中查看」、故障注入矩阵与剩余验收覆盖；本文档的回写是随后的第 11 个提交），§14.2 记录当次自动化验证结果。实现要点：平台写只有 `messaging::execute` 一个实现，界面（REST）与 Agent（MCP）共用同一票据库、同一规范化参数与同一全局执行器；每次平台写按「只读预占 → 尝试点 → 权威核验 → 结算」分四段落库，尝试点之前失败只把尝试行标 `released`（节流键尚未写入，无需退还）且零平台写，尝试点之后不重试、不换通道、不释放预占，进程崩溃后由启动对账转入「待核对」并由用户补录为已发送 / 未发送；节流键（最小间隔 + 每日招呼上限）按账号跨方向共享，熔断按 `send` / `page_write` 两个 scope 持久化、重启不自动解除；MQTT 与页面输入框是两条对等的正式通道（默认招呼走 `page`、消息走 `mqtt`），`wss` 由手写 WebSocket 客户端 `zhipin::ws` 承担（ADR-029）；会话内容先脱敏再入库与外发，本地外发行只以 `text_sha256` 关联票据、正文（脱敏后）由历史同步认领平台条目时补齐；工具总数由 23 变为 28（14 读 + 14 写）。据此修订：§1.2–§1.4、§2.1 / §2.2（`tokio-rustls` + `webpki-roots` 进入生产依赖，`rcgen` 仅测试）、§4.3 / §4.4、§5.1 / §5.2 / §5.4 / §5.7 / §5.8、§7.11–§7.14、§8.3–§8.5、§9.2–§9.4 / §9.7、§10.2 / §10.7 / §10.8、§11.6、§12.1 / §12.2 / §12.5、§14.1–§14.4（v0.12 验证记录、M4 验收表、测试矩阵与 AC 映射）、§16 / §17、附录 C / D / E / F，新增 ADR-029。与原计划的差异：节流键改在尝试点（T2）写入，点前无需退还；外发 `chat_messages` 行在尝试点与节流键同一事务创建（`source` 记 `agent_draft` / `user`，不记 `platform`）；`already_*` 由本地会话行即可判定的（已招呼过 / 已换微信 / 5 分钟内已发同文）在预览与尝试点之前判定，不建尝试行、不占预占；要读平台好友列表或页面按钮 / 卡片才能判定的 `already_greeted` / `already_exchanged` 在预占之后、尝试点之前判定，落一张 `released` 尝试行并补齐会话行（不扣额度、零平台写）；ChromeDriver 定位顺序为「设置 `chromedriver.path` → `<HOME>/driver` → PATH」，`DriverManager` 不强制校验大版本（版本匹配只在环境检测里报告）；`POST /api/browser/focus` 只用浏览器级 CDP 命令切到已打开的聊天标签（没有则新开），不发 `Page.bringToFront`；附录 D 里标 ✱ 的页面选择器仍待用户回传只读探针报告后确认。真实平台的招呼 / 消息 / 换微信、真实 MQTT 握手与真实 ChromeDriver 拉起属于待人工验证项，不以 mock 测试替代。

**v0.13 M5 实现回写**（2026-12-06，同步 PRD v0.14）：M5「模拟面试」的阶段 1–7 已全部落地于 `main`，§14.2 记录当次自动化验证结果。实现要点：面试只能由 Agent 经 `create_interview` 创建（两段确认，创建即 `active`，并绑定 Agent 当时所在的 Pi 会话），也只能由 Agent 经 `finish_interview`（两段确认）提交报告；问答不经工具——随包扩展在 `message_end` 解析面试官消息里的可见标记，以自定义条目 `bossagent.interview_turn` 写入会话，Rust 在 `agent::manager::apply_effects` 落库，且只认「方向 + Pi 会话」都匹配的 `active` 面试（ADR-030）；报告在预览与 consume 两处对照库内事实校验（已问题目集合、回答原文引用、已确认档案项、JD 逐字引用），总分一律由 Rust 计算并在读取时重算、不入库；界面只拿到只读、放弃、快捷动作（提示 / 下一题 / 跳过 / 结束）与「转入简历建议」（只向 Agent 下发带岗位引用行的提示词，服务端不写草案），题纲 `outline` 只经 MCP `get_interview` 给 Agent；新建 / 切换 / 删除 Pi 会话与切换方向自动中止 `active` 面试，重启 Pi、关闭应用与崩溃不中止；工具总数由 28 变为 32（16 读 + 16 写），随包技能增至五个。据此修订：§1.4、§5.1 / §5.2 / §5.4 / §5.5 / §5.7 / §5.8、§6.6 / §6.7、§7.10、§9.2–§9.4 / §9.8、§10.2–§10.5 / §10.7、§14.1–§14.4、§16 / §17、附录 C / E，新增 ADR-030。与原计划的差异：捕获条目由「单 kind」改为多段 `{version, text, segments}`（同一条消息可以先【点评】再【追问】），前提是 Pi 先通知扩展、再通知 RPC 订阅者，条目先于同一条消息的 `message_end` 到达；`get_interview` / `finish_interview` 的入参是 `interview_id`（不是 Pi 会话 id）；快捷动作「提示」「跳过」各写一行 `role=system` 的记录，首题提出之前的用户消息不记为回答；「转入简历建议」不代写草案；`report_path` 由 V3 迁移加入；§17 原列的 `agent::extension_ui` 桥顺延出 M5（随包扩展没有发起 `extension_ui_request` 的场景）；中断恢复界面（P1）未做。真实模型驱动的 8 题面试端到端、面试界面走查与面试中切方向的实机验证属于待人工验证项，不以 mock Pi 测试替代。

**v0.14 M5 缺陷复核回写**（2026-12-07，同步 PRD v0.15）：封闭面试创建与会话 / 方向切换的竞态——创建在 `interview_lock` 内核对当前方向与 Pi 会话，新建 / 切换会话在 RPC 成功后复核中止旧会话的 active 面试，方向切换在更新 `current_project` 后复核旧方向；锁不跨 `abort` 或会话切换 RPC，避免与等待 Agent idle 的 `abort` 相互等待；快捷动作与「转入简历建议」仍按既有规则持锁到 `pi.prompt` 受理。`finish_interview` 的预览与 consume 都校验面试绑定的当前 Pi 会话；「转入简历建议」在当前会话有 active 面试时以 409 拒绝，避免 plain prompt 污染另一场问答。Rust 捕获与扩展一致跳过 `aborted` / `error` 消息并以换行连接多个文本块；完成横幅的关闭状态提升到 `useAgentStream`，跨页面重挂不复活，历史列表去掉残留时间占位。新增 mock Pi session-change 门闩的确定性竞态测试、两阶段会话所有权与提示词防污染回归；不改变工具 schema、marker 协议、事件 envelope 或 ADR-030 的基本决策。

**v0.15 M6 阶段 A 实现回写**（2026-12-07，同步 PRD v0.16）：M6「打磨与发布」分三段实施（A 设置页 / 审计 / 诊断 / Pi 配置导入 → B 对话体验 → C 打包），本段为阶段 A（A1–A6），已落地于 `main`，§14.1 记录当次自动化验证结果。实现要点：设置页新增「沟通与浏览器」分区（`throttle.min_interval_s` · `throttle.daily_greetings` · `cdp.port` · `chromedriver.path` · `chromedriver.port` 五个可写键的输入框，按 BOSS 账号共享、对所有方向生效，保存 `chromedriver.*` 后重跑环境检测）与分方向登录状态表（当前方向取任务流的实时登录态，其余方向并行经 REST 查询，`LoginDialog` 按方向登录）；审计查看器把 `GET /api/audit` 扩为「方向 / 动作前缀 / 结果」筛选 + 按 id 倒序的键集翻页（**响应由数组变为 `{items, next_cursor}`**）；熔断面板并列两个 scope、按原因词汇给出说明并在解除前二次确认；`GET /api/workspace/paths` 只读给出数据目录位置，`GET /api/diagnostics` 导出白名单诊断包（仅存储 ZIP，日志逐行打码，审计只记文件名与字节数）；「从我的 Pi 配置导入」只读用户 Pi 目录的 `models.json` 与 `auth.json`、按 Pi 的凭据解析次序分类、只把所选 provider 节点复制进自管 `models.json`（ADR-031）。不新增 MCP 工具、技能、Agent 流事件与迁移（工具目录仍为 32 = 16 读 + 16 写）。据此修订：§1.4、§5.1–§5.4、§5.8、§9.2、§10.8、§11.5、§12.2 / §12.3 / §12.5、§14.1–§14.3、§16 / §17、附录 F，新增 ADR-031；ADR-021 的「可选导入」待办随之关闭。与原计划的差异：诊断包的单文件上限为 1 MiB、任务日志取最新 50 个且每个截到 256 KiB（其余只在清单里计数），`audit-tail.jsonl` 取最近 500 条；`GET /api/audit` 的游标是上一页最后一条的 id；导入的 `ImportCandidate.refusal`（`invalid_id` · `invalid_node` · `oauth_login` · `builtin_no_key` · `custom_no_node` · `env_not_set`）与恒为数组的 `missing_env` 是契约的一部分。设置页的「MCP 状态」展示与外部 MCP 只读访问仍是未做的 P1 项。阶段 B（对话体验）与阶段 C（打包）尚未开始；真实 `~/.pi/agent` 的导入、打包版「另存为」对话框与真实模型流程属于待人工验证项，不以 mock 测试替代。

**v0.16 M6 阶段 B 实现回写**（2026-12-08，同步 PRD v0.17）：M6 的阶段 B「对话体验」（B1–B5）已落地于 `main`，§14.1 记录当次自动化验证结果。实现要点：**确认卡片**——通用 `ConfirmationCard` 渲染纯函数 `chat/confirmationPreview.ts` 的整理结果：一句本地化摘要 → 目标行（岗位可点击回到抽屉）→ 关键字段 → 逐项列表，其余参数折叠；`approved` 显示「已批准，等待 Agent 执行…」，过期与用户拒绝各有说明；不在对话页时导航「对话」显示待确认数量；每个通用写工具的预览形状在出票前经 `mcp::preview_contract::check` 核对，Rust 契约测试保证两侧动作清单一致（§8.5）。**重试折叠与失败横幅**——Pi 的 `agent_end.willRetry` / `auto_retry_start` / `auto_retry_end` 原样进入 `/ws/agent`，界面只用它们维护重试进度；连续出错的助手消息在渲染时折叠（`chat/retryFolding.ts`），结束后仍失败给出按原因分类的横幅与「重新发送上一条」「检查模型配置」（`chat/connectionBanner.ts`，§9.3）。**面试中断恢复界面**——对话页恢复横幅与面试页「回到面试」只切会话，不重新绑定、不向 Agent 发指令（§5.4）。**会话未读数**——迁移 V4 给 `conversations` 加已读水位 `last_read_at`，未读数是晚于水位的对方消息数；只有界面经 REST 读会话详情与本人发送成功推进水位，Agent 经 MCP 读取不推进；新增只读 `GET /api/conversations/unread`（§9.2、§10.2、§10.4）。**首启引导清单**——`onboarding/steps.ts` 由只读事实推导步骤，纯界面、不写业务数据（§5.8、§12.5）。不新增 MCP 工具、技能与方向级事件类型，`PiAgentEvent` 联合只为上述三个事件补上类型（`agent_end` 加 `willRetry`），仍是严格联合；迁移只加 V4。据此修订：§5.3 / §5.4 / §5.8 / §8.5 / §9.2 / §9.3 / §10.2 / §10.4 / §12.5 / §14.1–§14.4 / §16 / §17。与原计划的差异：抽屉读到会话详情后先乐观清掉该岗位的未读再重取，避免迟到的快照把徽标带回来；「回到面试」在 Agent 正在回复、切换会话或 Pi 未运行时不可点并说明原因；`GET /api/conversations/unread` 只返回未读数大于 0 的岗位。两个实机确认的事实：Electron 37 下 CDP `Fetch.fulfillRequest` 合成的响应不带响应头（`ProxyingURLLoaderFactory` 的 header-client 模式），脚本走查因此改用页面内 `window.fetch` 替身；Pi 1.6.1 的 `get_messages` 返回模型上下文投影，被自动重试替代的失败尝试经 `context_edit` 从投影里去掉（原始会话文件仍保留），所以重新加载后没有「已自动重试 N 次」一行，可见错误条目数与实时流一致。阶段 C（打包）尚未开始；真实模型下的确认卡片 / 失败横幅 / 面试恢复与真实 HR 消息到达后的未读徽标属于待人工验证项，不以 mock 测试替代。

**v0.17 M6 阶段 C 实现回写**（2026-12-08，同步 PRD v0.18）：M6 的阶段 C「打包与发布」（C1–C4）已落地于 `main`，§14.1 记录当次自动化验证结果。实现要点：**随包采集 sidecar**——`crawler/bossagent-worker.spec` 以 PyInstaller one-dir 冻结 `worker.py`，`desktop/scripts/build-sidecar.mjs` 在仓库根的 `.venv-sidecar/` 里构建并强制对产物执行 `--self-test`、`--import-check` 与一次 `ping` 协议冒烟，产物经 `extraResources` 放到 `<资源目录>/crawler/`；既有的 `WorkerTarget::locate` 不改即先命中 `worker.exe`，找不到时仍回退到 `worker.py` 源码 + 本机 Python（ADR-023 的遗留项就此关闭，ADR-032）。**随包模式的环境检测**——`EnvReport` 增加 `worker`（随包 `exe` / 脚本 `script` / 缺失），随包时不再要求本机 Python；设置页环境表多一行「采集 sidecar」（§9.2、§12.5）。**应用图标**——`desktop/scripts/make-icon.mjs` 零依赖生成 `desktop/build/icon.{ico,png}`（字节确定，入库），exe / 安装包图标取自 `win.icon`，打包版的窗口图标经 `extraResources` 取 `<资源根>/app-icon.ico`；不配置代码签名。**退出次序**——Pi 连上 `/mcp` 后一直持有一条不结束的 SSE 流，旧次序「先等 HTTP 服务器排空、再停 Pi」在 Pi 在线时互相等待，后端从不自行退出，只能靠 Electron 超时后的 `taskkill` 结束；新增 `shutdown::run`：服务器在独立任务里运行，收尾时**先停 Pi 再等排空**（排空上限 2 s），Electron 的宽限相应由 8 s 改为 12 s（§5.1、§5.3、§7.1、ADR-032）。**主进程随包文件**——`build.files` 改为通配符并由 `desktop/asar-files.test.mjs` 守住：此前按文件名列举，漏了阶段 A 新增的 `download-policy.mjs`，打包版启动即报「A JavaScript error occurred in the main process」。不新增 MCP 工具、技能、Agent 流事件与迁移（工具目录仍为 32 = 16 读 + 16 写）；对外只有 `GET /api/env` 与 health 的 `env` 摘要多一个 `worker` 字段（只增不改）。据此修订：§1.2、§1.4、§2.1、§2.3、§5.1、§5.3、§5.4、§5.6、§5.7、§5.8、§7.1、§9.2、§12.3、§12.5、§14.1–§14.4、§16 / §17、ADR-023 / ADR-031，新增 ADR-032。与原计划的差异：窗口图标不是 asar 内的 `build/icon.png`，而是经 `extraResources` 随包的 `app-icon.ico`（与 exe 图标是同一个 .ico；asar 内的 PNG 能否被读到没有实测）；sidecar 只带 DrissionPage 及其依赖，PRD 预估里的 OCR 依赖仍是 P1、未进包，所以体积远小于预估（35.49 MB，安装包约 112 MiB）；开发机上没有 ChromeDriver，打包版的 `env.all_ok` 如实为 `false`。打包验收（随包后端的协议冒烟、`settings` / `chat` 两种脚本走查）都在本开发机完成，使用临时数据目录与测试用模型，不登录真实账号、不调用真实模型；系统「另存为」对话框、「打开数据目录」、窗口与托盘图标的目检，以及干净机器上的安装仍是待人工项。

**v0.18 M6 缺陷复核回写**（2026-12-08，同步 PRD v0.19）：逐路复核 M6 三个阶段后修正七项缺陷，不改变工具目录、MCP schema、事件 envelope、迁移或平台写尝试点规则。**秘密边界**——sidecar 事件反序列化失败不再把原始行写进 `tracing`，只保留解析错误、行字节长度与 SHA-256；诊断打码在 `audit::sanitize` 之上补敏感事件上下文（例如 `type=cookies` 下 `items[].value`）、跨行敏感键值与单引号键，普通上下文里的 `value` 保持不变（§9.6、§11.5、§12.2、ADR-031）。**桌面与打包**——sidecar 冒烟环境从进程 env 按键名不区分大小写取白名单值，Windows 缺少或空 `SystemRoot` 直接失败，PATH 不再可能变成 `undefined\System32`；应用内登录的每个隔离 session 自己注册 `will-download` 并全部取消，不放宽 default session 的诊断包白名单（§5.3、ADR-032）。**Web**——失败重发保存并直接回放原完整用户文本及原 `pinned_job_id`，不经过当前固定岗位的普通发送路径；熔断原因改读实际存在的 `breaker.reasonKind.*`；设置页诊断与审计改按排序后的票据 `id:status` 版本刷新，审计以请求代际丢弃筛选变化、刷新或卸载前的迟到响应（§5.4、§9.3）。**退出**——HTTP server 在关闭信号之前返回 Err 或其任务 JoinError 时，先执行同一 `finish`（含停任务 / Pi / sidecar / 浏览器、PID 释放、有界 drain 与 `app.stop`），再返回原错误；正常信号路径及 ADR-032 的「先停 Pi 再排空」不变（§7.1）。混合 RFC3339 offset 的未读 / 已读水位时间比较另列为统一时间模型治理，不在本批只改单条 SQL。

---

## 1. 架构目标与约束

### 1.1 架构驱动力

把 PRD 的设计原则（PRD §1.4）与非功能需求（PRD §7）转写为可验证的质量属性场景：

| 编号 | 质量属性 | 场景 | 设计回应 | 验证 |
|---|---|---|---|---|
| QA-1 | 本地优先 / 隐私 | 除 BOSS 与用户选择的模型提供商外断网，应用仍可浏览岗位库、简历、面试记录 | 全部业务数据在本机 SQLite + 工作区文件；后端不依赖任何云服务 | 断网冒烟 |
| QA-2 | 人在回路 | Agent 未经 UI 的 REST approve 直接重放，或用户拒绝后重放，数据库与平台均无变化 | MCP 票据状态机 + 运行时令牌保护的 approve / reject（§8.5、§9.4） | AC-04-2、AC-10-1 |
| QA-3 | 方向隔离 | 在 A 方向会话中调用任何工具只返回 / 只能写 A 方向数据 | `project_id` 自 Pi 进程环境 → MCP 方向作用域 → 服务层 → SQL 强制条件（§6.4、§10.2） | AC-01-3 |
| QA-4 | 事实可追溯 | 保存的定制简历 100% 事实块绑定 confirmed 证据，否则拒绝保存 | 共享 `evidence` 模块在 MCP 与 REST 两条路径上强制校验（§10.6） | AC-07-1 ~ AC-07-8 |
| QA-5 | 账号安全 | 平台写操作 100% 逐条确认、账号级全局限频、触发风控即持久化熔断 | 节流 + 熔断 + 全局浏览器锁 + 预览/执行双校验（§8.3、§8.4、§11.6） | AC-10-4、AC-10-11、AC-10-12 |
| QA-6 | 可恢复 | Pi / Python 崩溃不影响后端与 UI；重启后会话与面试可恢复 | 子进程隔离、会话索引派生、面试状态持久化（§6.9、§7.4） | AC-04-5、AC-08-6 |
| QA-7 | 可观测 | 任务进度、Agent 行为、子进程异常可在 UI 与日志中定位 | EventBus + 审计 JSONL + health + Pi stderr 尾部（§12.2） | 手工 |
| QA-8 | 可控的平台自动化 | 用户能看到真实点击、随时停止；失败不做重试点击 | 可见窗口、WebDriver 每步超时、锁与熔断（§9.7） | AC-10-7 |

### 1.2 硬约束

| 约束 | 来源 | 影响 |
|---|---|---|
| Windows 10/11；Chrome 最新两个大版本；ChromeDriver 大版本需与 Chrome 一致 | PRD §2.1、§7 | 进程管理用 `taskkill /t`；环境检测报告 ChromeDriver 大版本是否与 Chrome 一致（M4 起落地：只报告，`DriverManager` 启动时不强制校验，见 §9.7 / ADR-029）；安装包自带采集 sidecar，不要求本机 Python（M6 阶段 C，ADR-032） |
| Pi 1.6.x，以 `--mode rpc` 子进程运行；RPC 协议随版本变化 | PRD §4.1、§9 | 桥接层做字段适配；升级前跑协议冒烟测试（§14.1） |
| BOSS 直聘 web / wapi / `wss://ws.zhipin.com/chatws`；不绕过验证；限频 | PRD §1.5、§7 | 采集随机延迟；平台写节流；验证页 / 限流即停止并熔断 |
| 三语言栈边界：Python 仅采集与 OCR；TypeScript 仅 UI 与桌面壳；Rust 做其余 | PRD §9 | 协议以 JSONL 契约固定并有契约测试（§14.1） |
| 后端零 LLM 依赖 | PRD §1.4-5 | 生成式任务全部由 Pi 承担 |
| 不随包分发 Node / Pi / ChromeDriver | PRD §6.7 | 启动时检测并引导安装 |

### 1.3 架构原则的技术落地

| PRD 原则 | 技术原则 |
|---|---|
| 本地优先 | 单机进程拓扑；仅监听 `127.0.0.1`；无远程依赖；Cookie 仅驻留内存 |
| 人在回路 | **所有写入经确认层**：MCP 写工具 → `mcp::confirm`（预览 → UI REST approve → 重放）；reject 立即撤销票据；REST 写 → 运行时令牌 + 用户显式 UI 动作（界面发起的平台写同样先经 REST 预览起票、批准后再经 REST 执行，M4 落地）；平台写 → 额外执行器 / 只读预占 + 尝试点 / 节流 / 熔断 / 浏览器锁 / 全文绑定 |
| 事实约束 | **所有事实经证据模块**：`evidence::validate_suggestion_items` 与 `evidence::validate_content_blocks` 是 MCP 与 REST 的唯一校验入口，不得复制 |
| 方向隔离 | **`project_id` 自进程环境向下传递**：Pi env → MCP token 作用域 → 服务层上下文 → SQL 条件；写操作禁止从请求参数读取 `project_id` |
| Agent 原生 | 后端只做数据、规则、流程；Agent 没有工具就无法改业务数据（`--tools` 仅 MCP） |
| 对话优先、面板辅助 | UI 以 WS 事件流驱动，REST 提供快照与补偿；面板与对话共享同一服务层 |
| 克制的平台写 | 一次一个目标、逐条确认、预览与执行双校验、锁冲突不排队、尝试点之后不自动重试也不换通道 |

### 1.4 决策摘要

| ADR | 决定 | 影响章节 |
|---|---|---|
| ADR-001 | Rust 后端为单 crate 多模块（`lib.rs` + 薄 `main.rs`），v1 不拆 workspace | §5.1 |
| ADR-002 | MCP 工具全部 `exposure:"direct"`（原 31 个，ADR-027 起规划为 32 个，M5 起全部注册）；以 `--tools "mcp__bossagent__*"` 限制为仅 MCP 工具 | §6.2 |
| ADR-003 | Windows 下以 `node <pi>/dist/bundle/cli.js` 直接启动 Pi，不经 `pi.cmd` 垫片 | §6.1 |
| ADR-004 | 以 `--approve` 实现进程级项目信任，不在扩展中处理 `project_trust`、不读写用户 `~/.pi/agent/trust.json`（Pi 以自管目录启动） | §6.3、§6.1 |
| ADR-005 | 会话列表由 Rust 递归扫描 `--session-dir`（Pi 按 cwd 分子目录）派生并校验文件头 `cwd`，`agent_sessions` 为可重建索引 | §6.7 |
| ADR-006 | 面试问答捕获 = skill 可见标记 + 扩展解析 + Rust 状态机（M5 落地时细化为多段条目，见 ADR-030） | §6.6、§7.10 |
| ADR-007 | 浏览器锁在任务内部获取；登录 / 采集 / 页面写预览与执行**全部**用 `try_acquire`，冲突即 409 | §8.3 |
| ADR-008 | 确认票据内存态，服务端强制 pending / approved / rejected / consumed；UI REST approve / reject | §8.5 |
| ADR-009 | 渲染进程令牌由主进程 `webRequest` 注入（导航 + 静态资源 + REST + WS）并校验 `Origin` / `Host`；打包版渲染进程由 Rust 同源托管（v0.4） | §11.2 |
| ADR-010 | 每方向独立 MCP token，token 本身即 `project_id` 作用域 | §6.4、§9.4 |
| ADR-011 | MQTT：Rust 移植报文构造 + reqwest 历史；Cookie 由 sidecar 导出；API code 37 不求解、按熔断处理 | §7.12、§9.6、§11.5 |
| ADR-012 | 页面动作按 `boss_job_id` 定位；`execute/async` 事件驱动等待；sidecar 不随机化 UA | §9.7、§4.4 |
| ADR-013 | 粗评分在入库时与档案变更后各执行一次：入库即带已确认画像，档案任何变更后由每方向 500 ms 去抖调度器全库重评（M2 修订） | §7.6、§7.8 |
| ADR-014 | `V1__baseline.sql` 一次落地 PRD §5.2 全部表 | §10.4 |
| ADR-015 | UI 发起的平台写走 REST `preview` / `execute`，与 MCP 共用确认状态与全局平台写执行器 | §9.2、§11.6 |
| ADR-016 | 全方向统一 BOSS 账号；Cookie 按方向分桶；节流 / 熔断全账号共享 | §7.5、§11.5 |
| ADR-017 | 平台写经全局执行器串行；持久化保守预占与 attempted 崩溃对账 | §8.4、§10.2 |
| ADR-018 | 新增建议读取工具与 `suggestion_item_id`，服务端强制 approved + safe | §7.9、§10.6 |
| ADR-019 | 独立 `/ws/tasks` 全局任务事件与孤儿任务启动对账 | §8.2、§9.3 |
| ADR-020 | Pi 新建会话与 health 使用各自权威完成信号 | §6.7、§14.1 |
| ADR-021 | Pi 以 `PI_CODING_AGENT_DIR` 指向 BossAgent 自管目录；模型由设置页写入该目录的 `models.json`；`NoModel` 就绪门控；可选导入 | §6.1、§6.9、§11.3、§12.3 |
| ADR-022 | Rust 启动 / 退出 ChromeDriver 并自动检测版本匹配；页面动作始终 `debuggerAddress` 附加已登记的已登录实例，不另起 Chrome；`LOGIN_REQUIRED` | §4.4、§9.7、§12.5 |
| ADR-023 | 应用关闭独立为 `POST /api/system/shutdown`（`tasks/current/stop` 只停任务，不关应用）；自动重试仅限读请求（首次 + 最多 3 次，指数退避 + 抖动，风控码不重试）；任务启动时序「占槽 → `try_acquire` → CDP 预检 → 落库 → 事件 → spawn」，`LockGuard` 随任务体、队列不存锁；PyInstaller 延至 M6（已随 M6 阶段 C 交付，ADR-032） | §5.3、§7.1、§7.5、§7.6、§8.2、§9.2、§12.1、§12.5、§14.1、§16、§17 |
| ADR-024 | M1 实现决策：`similarity_key` 用 sha256（复用 `sha2`，不引入 `md-5`）；`max_jobs` 是整次任务的新增上限、`new_job_target` 是单个「关键词 × 城市」组合的目标；`process_partial` 在 sidecar 工作线程执行并先补登录探针，快照去留由 Rust 决定（整单处理完才删）；CDP 端口先试绑定再探测，命令行归属本应用的遗留 Chrome 自动关闭；停止应答期限 15 s，超时记 `STOP_TIMEOUT` 并重启 sidecar | §4.4、§5.6、§7.6、§8.2、§9.6、§10.2、§16 |
| ADR-025 | 默认使用隔离、非持久化的应用内 BOSS 扫码窗口；Cookie 仅由 Electron 主进程直传 Rust；临时 headless Chrome 播种方向 profile，外部 Chrome / MCP 登录保留备用 | §4、§5.3、§7.5、§9.2、§9.6、§11.5 |
| ADR-026 | 简历取文本用 `pdf-extract` + `lopdf`（只识别加密）+ `docx-rs` + `encoding_rs`；汉字间空格收起；扫描件 / 加密分别标记与拒绝 | §2.1、§10.5、§16 |
| ADR-027 | M2 实现决策：`save_job_assessments` 独立写工具（工具总数 32 = 16 读 + 16 写）；`upsert_profile_items` 只收简历来源且 `source_ref` 由服务端定位；`get_profile` 只出 confirmed；新增 `list_candidates` / `GET /api/candidates`；重评走去抖调度器；`evidence` 顺延 M3 | §5.1、§7.8、§9.2、§9.4、§10.7、§17 |
| ADR-028 | M3 实现决策：每岗位一份建议草案 + 独立审阅层 `decisions_json`；编辑文本或 rebind 后必须重新接受，接受未重绑的编辑条目 → `EVIDENCE_STALE`；定制简历以 `reviewed` 建议为前提并遵守 `expected_revision` 规则；REST 编辑保存豁免未变块、MCP 始终严格；校验只有 `evidence` 一个实现点；对话来源档案项只由界面经 REST 创建；固定岗位 404 校验；票据键带 `job_id` | §5.1、§6.8、§7.9、§9.2、§9.4、§10.2、§10.5、§10.6、§10.7、§14、§16、§17、附录 C、附录 E |
| ADR-029 | M4 实现决策：手写 WebSocket 客户端 `zhipin::ws` 提升为生产代码（不依赖子协议回显），`tokio-rustls`（ring）+ `webpki-roots` 进入生产依赖；MQTT 与页面输入框两条消息通道对等，默认通道不变；以只读页面探针替代点击式校验；界面执行经 `consume_ui` 并重传规范化参数；MQTT 招呼文本为服务端常量；无法识别的 MQTT 下行按 `unverified`；页面动作点击前先做身份探针；新增 `PageWritePreview` / `Focus` 两种锁用途；`already_sent` 在预览与 T1 之前判定且不建尝试行，招呼 / 换微信的 `already_*` 落 `released` 尝试行并补齐会话行；节流键在尝试点才写入（点前失败无需退还）；熔断只限三种明确信号；补录以用户判断为准；ChromeDriver 定位「设置 → `<HOME>/driver` → PATH」且启动时不强制版本匹配；外发行按 `text_sha256` 被历史同步认领 | §1.2、§2.1、§2.2、§4.4、§5.1、§7.11、§7.12、§8.3、§8.5、§9.2、§9.7、§10.2、§11.6、§12、§14、§16、§17、附录 D、附录 E、附录 F |
| ADR-030 | M5 实现决策：面试的创建与完成只走 MCP 两段确认并绑定 Agent 当前的 Pi 会话；捕获条目为多段 `{version, text, segments}` 且先于 assistant `message_end` 到达（Pi 1.6.x 通知顺序为前提）；落库在 `agent::manager::apply_effects`（与 `session_store::sync` 同一豁免），只认「方向 + Pi 会话」匹配的 `active` 面试，题号取 `max(库内最后题号 + 1, 标记里的 N)`；首题提出之前的用户消息不记为回答；快捷动作「提示」「跳过」写 `role=system` 行，`interview_lock` 持有到 Agent 接受提示为止；报告在预览与 consume 两处核对库内事实，总分由 Rust 计算且不入库；`report_path` 由 V3 迁移加入；「转入简历建议」只下发提示词；`outline` 只经 MCP 出 Agent；`agent::extension_ui` 桥顺延出 M5 | §5.1、§5.2、§6.6、§6.7、§7.10、§8.5、§9.2、§9.4、§10.2、§10.4、§10.5、§10.7、§14、§16、§17、附录 C、附录 E |
| ADR-031 | M6 阶段 A 实现决策：「从我的 Pi 配置导入」是用户主动发起的一次性只读复制——只读用户 Pi 目录（缺省 `~/.pi/agent`，可指定其它目录）的 `models.json` 与 `auth.json`，凭据按 Pi 的解析次序分类（`auth.json` 优先于 `models.json`，再按 `$ENV` / `!command` / OAuth），OAuth 登录、未设置的环境变量与非法 provider id 不可导入；只把用户勾选的 provider 节点复制进自管 `models.json`（节点原样、`apiKey` 取解析后的字面量），从不写自管 `auth.json`、从不写用户目录；预览只读且不审计，导入只审计 provider id 与计数，确有写入才重启 Pi。同段落地：设置页五个可写键的输入框、分方向登录状态表、审计筛选 + 键集翻页、分 scope 熔断面板、`GET /api/workspace/paths` 与白名单诊断包 `GET /api/diagnostics`（仅存储 ZIP、逐行打码、审计只记文件名与字节数）；不新增 MCP 工具、技能与迁移 | §5.1、§5.2、§5.3、§9.2、§10.8、§11.5、§12.2、§12.3、§14、§16、§17、附录 F |
| ADR-032 | M6 阶段 C 实现决策：采集 sidecar 以 PyInstaller one-dir 随包，按「先 `worker.exe` 后 `worker.py`」定位，随包时不要求本机 Python；应用图标由脚本生成、不签名；退出时先停 Pi 再等 HTTP 服务器排空；主进程随包文件用通配符加测试守住 | §1.2、§2.1、§2.3、§5.1、§5.3、§5.6、§5.7、§5.8、§7.1、§9.2、§12.5、§14、§16、§17 |

---

## 2. 技术选型与依赖

### 2.1 选型总表

在 PRD §6.2 基础上细化到具体依赖与版本策略：

| 层 | 选型 | 具体依赖 / 版本策略 |
|---|---|---|
| 桌面壳 | Electron 主进程（Node） | `electron ^37`、`electron-builder ^26`（NSIS）；复用 BossFlow `desktop/main.mjs` 模式 |
| 前端 | React 18 + Vite + TypeScript + Tailwind 4 | `react 18.3`、`vite 6`、`tailwindcss ^4`（`@tailwindcss/vite`）、`i18next` + `react-i18next`、`react-markdown` + `remark-gfm`、`lucide-react`；沿用 BossFlow 的"页面切换 + hooks"模式，不引入路由库与状态库 |
| 后端 | Rust stable（edition 2024） | 见 §2.2；`cargo build --release` 产出单 exe |
| 数据库 | `rusqlite`（`bundled`）+ `refinery` | 单库 `<HOME>/bossagent.db`；WAL；迁移内嵌 |
| MCP | `rmcp`（`transport-streamable-http-server`）+ `schemars` | Tower 服务直接挂 axum；参数 Schema 自动生成 |
| 平台消息 | 手写 WebSocket 客户端 `zhipin::ws` + `tokio-rustls`（`ring`）+ `webpki-roots`（M4，ADR-029）；`tokio-tungstenite` 只开 `connect`、不带 TLS | 报文构造移植 BossKit `zhipin_http.rs`，MQTT / Protobuf 编解码在 `zhipin::protocol`；不引入 paho / rumqttc，也不引入 WebSocket / MQTT crate 的异步客户端。`tokio-tungstenite` 自 M1 起只连 `ws://127.0.0.1`（CDP `Browser.close`、`browser::focus` 的浏览器级命令与测试服务端）；`wss://ws.zhipin.com/chatws` 由 `zhipin::ws` 直连——握手不依赖服务端回显子协议（`connect_async` 在不回显时以 `NoSubProtocol` 失败，故未采用；真实握手仍待人工验证，§16） |
| 页面动作 / BOSS 读接口 | `reqwest`（`rustls`、`json`、`query`）直连 W3C WebDriver 与 BOSS HTTPS | 不引入 WebDriver crate（与 BossKit 一致，避免额外依赖），客户端在 `browser::webdriver`（M4 落地：新会话的 `goog:chromeOptions` 只带 `debuggerAddress`，见 §9.7）；`chromedriver.exe` 由 Rust 启动 / 退出（`browser::driver`，ADR-022），版本匹配只在环境检测里报告；TLS 只用 ring（本机无 cmake / nasm，不用 aws-lc-rs），`reqwest` 不装默认 CryptoProvider |
| 爬虫 | Python 3.10+ · DrissionPage · PyInstaller（M6 阶段 C 起随包为 `worker.exe`，运行时不要求本机 Python） | 复用 BossFlow `crawler/boss.py`、`crawler/pipeline.py`；新增 `worker.py` 与打包说明 `bossagent-worker.spec` |
| OCR（P1） | PyMuPDF + RapidOCR（ONNX）+ onnxruntime | 随 sidecar 打包 |
| 文档解析 | `pdf-extract`（PDF 文本层）、`lopdf`（仅识别加密文档）、`docx-rs`（DOCX 段落与表格）、`encoding_rs`（UTF-8 失败回退 GB18030） | M2 已用用户提供的真实中文简历样本验证（ADR-026）：PDF / MD 中文可读、无替换字符，PDF 汉字间多余空格由后处理收起；未采用 `unpdf`。缺 ToUnicode 的 PDF 仍可能乱码且无法可靠检测（§16） |
| Agent | Node ≥ 22.19 + Pi 1.6.x | 不随包；入口 `dist/bundle/cli.js`（§6.1）；以 `PI_CODING_AGENT_DIR` 指向自管目录启动（ADR-021） |

### 2.2 Rust 依赖清单

| 用途 | crate |
|---|---|
| HTTP / 路由 / WS | `axum`（`ws`、`macros`、`multipart`：简历上传）、`tower`（`util`）、`tower-http`（`fs`、`trace`）、`http` |
| 异步运行时 | `tokio`（`full`）、`tokio-stream`（`sync`：事件总线）、`futures-util` |
| MCP | `rmcp`（`server`、`client`、`macros`，streamable-http server / client / worker 传输）、`schemars` |
| SQLite | `rusqlite`（`bundled`，停在 0.40：refinery-core 0.10 约束 `<= 0.40`）、`refinery`（`rusqlite-bundled`） |
| 平台通道 | `tokio-tungstenite`（仅 `connect`，不带 TLS：CDP `Browser.close` 与 `browser::focus` 的浏览器级命令、测试里的回环 WebSocket 服务端）、`tokio-rustls`（`ring`、`tls12`）+ `webpki-roots`（M4 起为生产依赖：`zhipin::ws` 直连 `wss://`，ADR-029）、`rustls`（`std`、`tls12`、`ring`）、`reqwest`（`json`、`query`、`rustls-no-provider`；M1 起为生产依赖：CDP 探测与 BOSS HTTPS 读；M4 起同时直连回环 WebDriver） |
| 序列化 | `serde`、`serde_json` |
| 哈希 / 编码 | `sha2`、`hex`、`base64`（无 `md-5`：`similarity_key` 用 sha256，ADR-024）、`encoding_rs`（简历文本非 UTF-8 时回退 GB18030） |
| 简历解析 | `pdf-extract`（PDF 文本层）、`lopdf`（`default-features = false`，生产依赖：只读文档目录判断是否加密；显式声明与 `pdf-extract` 自带的同一版本 0.42，依赖树里只有一份）、`docx-rs`（`default-features = false`：只读段落与表格，不处理图片）。合成夹具在测试里用 `lopdf` / `docx-rs` 的 writer 生成（ADR-026） |
| 时间 | `time`（`formatting`、`parsing`、`local-offset`、`macros`） |
| 错误 | `thiserror`（库）、`anyhow`（仅 `main.rs`） |
| 日志 | `tracing` + `tracing-subscriber`（`env-filter`、`fmt`）+ `tracing-appender` |
| 其他 | `uuid`（`v4`、`serde`）、`dirs`、`dunce`（Windows 路径规范化）、`tempfile`（原子写）、`subtle`（令牌常量时间比较） |
| 仅测试 | `http-body-util`、`tokio`（`test-util`：虚拟时钟）、`rmcp`（`transport-streamable-http-client-reqwest`）、`rcgen`（回环自签证书：`zhipin::ws` 的 `wss://` 路径单测） |

### 2.3 Python sidecar 依赖

`DrissionPage`、`pymupdf`、`rapidocr-onnxruntime`、`onnxruntime`（后两者 P1）。打包为 PyInstaller one-dir（**M6 阶段 C 已交付**：`crawler/bossagent-worker.spec` + `desktop/scripts/build-sidecar.mjs`，产物随安装包放在 `<资源目录>/crawler/`，ADR-023 / ADR-032）。Rust 的 `WorkerTarget::locate` 先找随包的 `worker.exe`，找不到再回退 `worker.py` 源码——开发期与源码方式仍以本机 Python 运行，由 `env_detect.python`（≥ 3.10）门控；随包时不要求本机 Python（§9.2）。随包的只有 DrissionPage 及其依赖，OCR 依赖仍是 P1、不进包。sidecar 只做登录、采集、OCR，不落库、不做业务决策。

### 2.4 版本锁定与升级策略

- `Cargo.lock`、`package-lock.json`、`requirements.txt` 全部入库。
- Pi 版本在根 `package.json` 锁定 `1.6.x`；Rust 启动 Pi 前读取其 `package.json` 的 `version`，与允许范围比对，大版本不一致时 UI 标红（PRD §9）。
- Pi 升级前执行 RPC 协议冒烟测试（§14.1）；桥接层 `agent::events` 对事件字段做容错解析（未知事件类型透传不报错）。

---

## 3. 系统上下文

C4 L1。BossAgent 是一个 Windows 桌面应用，与五类外部实体交互：

```mermaid
flowchart TB
  USER["用户（求职者）"]
  BOSS["BOSS 直聘<br/>web · wapi · MQTT over WebSocket"]
  LLM["模型提供商<br/>用户在设置页配置"]
  CHROME["本机 Chrome<br/>用户已安装"]
  DRIVER["本机 ChromeDriver<br/>Rust 启动 · 自动检测"]
  NODE["Node.js 运行时<br/>含 Pi 1.6.x"]
  FS[("本地磁盘<br/>Documents/BossAgent")]
  SYS["BossAgent 桌面应用"]

  USER -->|"操作 UI · 审阅确认卡片 · 在浏览器中手动处理验证"| SYS
  SYS -->|"CDP 自动化：登录 · 采集"| CHROME
  SYS -->|"WebDriver：页面原生点击（用户逐条确认后）"| DRIVER
  DRIVER --> CHROME
  CHROME -->|"HTTPS"| BOSS
  SYS -->|"MQTT over WebSocket 发消息 · HTTPS 历史核验"| BOSS
  SYS -->|"spawn · JSONL RPC"| NODE
  NODE -->|"模型 API（档案 / JD / 对话）"| LLM
  SYS --> FS
```

### 3.1 外部参与者与职责

| 参与者 | 交互 | BossAgent 的职责 | 不做 |
|---|---|---|---|
| 用户 | 操作 UI、审阅确认卡片、在浏览器中手动完成验证 | 提供可见、可控、可审计的操作面 | 代用户决定 |
| BOSS 直聘 | 采集 / 登录（经 Chrome）、发消息（MQTT）、页面动作（WebDriver）、历史核验（HTTPS） | 限频、单目标、核验、熔断 | 绕过验证、批量、高频 |
| 模型提供商 | Pi 直连；provider 与 API Key 由设置页写入自管 Pi 目录 | 首次配置模型时明示数据范围（PRD §1.4-1）；未配置时阻断对话（ADR-021） | 后端直连 LLM；读写用户 `~/.pi/agent/` |
| Chrome / ChromeDriver | Chrome 用户自行安装；ChromeDriver 由 Rust 自动检测并启动 / 退出 | 环境检测、版本匹配校验、仅本机地址、始终附加已登录实例 | 随包分发；以工作区 profile 另起 Chrome |
| Node / Pi | 用户安装或引导安装 | 检测版本、定位入口文件、以自管 Pi 目录 + RPC 拉起 | 随包分发 |

### 3.2 信任边界

```mermaid
flowchart LR
  subgraph TB1["边界 A · 渲染进程（不可信）"]
    UI["React"]
  end
  subgraph TB2["边界 B · Rust 后端（可信核心）"]
    BE["bossagent-backend"]
  end
  subgraph TB3["边界 C · 子进程（半可信）"]
    PI["Pi"]
    PY["Python sidecar"]
  end
  subgraph TB4["边界 D · 本机自动化工具"]
    CD["ChromeDriver"]
    CH["Chrome"]
  end
  subgraph TB5["边界 E · 外部服务"]
    BOSS["BOSS"]
    LLM["LLM"]
  end
  UI -->|"REST / WS · 运行时令牌（主进程注入）"| BE
  PI -->|"MCP Streamable HTTP · 方向作用域 Bearer"| BE
  PY -->|"JSONL stdout（数据不可信）"| BE
  BE -->|"JSONL stdin"| PY
  BE -->|"JSONL RPC"| PI
  BE --> CD
  CD --> CH
  BE --> BOSS
  PI --> LLM
```

边界的威胁与对策见 §11.1；令牌体系见 §11.2。

---

## 4. 容器视图

C4 L2。在 PRD §6.1 的基础上标注端口、令牌与协议。

### 4.1 容器图

```mermaid
flowchart TB
  MAIN["Electron 主进程<br/>desktop/main.mjs"]
  QW["BOSS 扫码 BrowserWindow<br/>隔离临时 session · 无应用 preload"]
  UI["Electron 渲染进程<br/>React · 五个页面"]
  BE["Rust 后端 bossagent-backend.exe<br/>axum · 同源托管 web/dist · /api · /ws/agent · /ws/tasks · /mcp"]
  PI["pi --mode rpc<br/>node dist/bundle/cli.js<br/>PI_CODING_AGENT_DIR = agent/pi"]
  PY["python crawler worker<br/>DrissionPage"]
  CD["ChromeDriver（Rust 启动）<br/>127.0.0.1:9515"]
  CH["Chrome<br/>.chrome_profile · CDP 9333"]
  DB[("SQLite<br/>bossagent.db")]
  FS[("方向工作区文件<br/>projects/p_<id>/")]
  AG[("自管 Pi 目录<br/>agent/pi/models.json")]
  RES[("随包资源目录<br/>RESOURCE_DIR：pi-extensions · skills")]
  BOSS["BOSS 直聘<br/>web · wapi · MQTT"]
  LLM["模型提供商"]

  MAIN -->|"spawn + env：PORT · RUNTIME_TOKEN · HOME · RESOURCE_DIR"| BE
  MAIN -->|"创建模态窗口 · 主进程读取白名单 Cookie"| QW
  QW -->|"HTTPS 官方登录页"| BOSS
  MAIN -->|"X-BossAgent-Token · 内存 Cookie 提交"| BE
  MAIN -->|"loadURL + webRequest 注入 X-BossAgent-Token（导航 · 静态资源 · REST · WS 升级）"| UI
  UI -->|"同源 http://127.0.0.1:<port>：页面 · REST /api · WS /ws/agent · WS /ws/tasks"| BE
  BE -->|"JSONL stdin/stdout（env 白名单，无运行时令牌）"| PI
  PI -->|"HTTP /mcp · Bearer 方向 token"| BE
  PI -->|"HTTPS"| LLM
  BE -->|"写入 models.json"| AG
  BE -->|"读取 -e 扩展与 skillPaths"| RES
  BE -->|"JSONL stdin/stdout"| PY
  PY -->|"CDP"| CH
  CH -->|"HTTPS"| BOSS
  BE -->|"spawn + WebDriver HTTP"| CD
  CD -->|"debuggerAddress 附加"| CH
  BE -->|"MQTT over WebSocket · HTTPS 历史"| BOSS
  BE --- DB
  BE --- FS
```

### 4.2 容器职责

| 容器 | 技术 | 职责 | 不做 |
|---|---|---|---|
| Electron 主进程 | Node | 单实例锁、空闲端口、运行时令牌生成、spawn / 结束 Rust、健康轮询、请求头注入、应用内 BOSS 扫码窗口生命周期与白名单 Cookie 直传、托盘、打开本地目录（路径校验） | 其他业务逻辑；把 Cookie / 令牌暴露给渲染进程 |
| 渲染进程 | React | 对话 / 岗位 / 简历 / 面试 / 设置五页；WS 事件消费；确认卡片；面试横幅；任务进度 | 持有令牌、访问文件系统、访问子进程 |
| Rust 后端 | axum + tokio | 唯一数据源；打包版同源托管 `web/dist`（`ServeDir` + SPA 回落，令牌层之下）；REST / WS / MCP；串行任务队列；全局浏览器锁；平台通道（MQTT / WebDriver）；粗评分；证据校验；审计；环境检测；模型配置文件写入；ChromeDriver 进程管理 | LLM 调用；页面抓取（交给 sidecar）；SSE |
| Pi | Node | 对话、工具调用（仅 `mcp__bossagent__*`）、Skills、随包扩展 | 直接读写业务文件（内置工具已禁用）；持有运行时令牌；加载用户 `~/.pi/agent/` 配置 |
| Python sidecar | Python | 登录、采集、OCR；Cookie 导出 | 落库、业务决策 |
| ChromeDriver | 由 Rust 启动 / 退出的独立进程 | 执行 WebDriver 会话与动作，始终附加已登记的已登录 Chrome | 以工作区 profile 另起 Chrome |
| Chrome | 由 sidecar 以工作区 profile 启动的独立进程 | 承载已登录的 BOSS 会话；供采集（CDP）与页面动作（`debuggerAddress`）共用 | — |
| SQLite / 文件 | — | 持久化 | — |

### 4.3 通信协议矩阵

| 从 | 到 | 协议 | 地址 / 载体 | 鉴权 | 内容 |
|---|---|---|---|---|---|
| 主进程 | Rust | spawn + env | `BOSSAGENT_HOME`、`BOSSAGENT_PORT`、`BOSSAGENT_RUNTIME_TOKEN`、`BOSSAGENT_RESOURCE_DIR` | 环境变量仅子进程可见 | 启动参数 |
| 主进程 | Rust | REST | `POST /api/tasks/login/in-app` · `POST /api/tasks/login/:id/cookies` · 任务查询 / 停止 | 主进程自行携带 `X-BossAgent-Token`，仅回环地址 | 任务参数；白名单 BOSS Cookie（仅进程内存） |
| BOSS 扫码窗口 | BOSS | HTTPS | `https://www.zhipin.com/web/user/?ka=header-login`；仅允许 BOSS 域导航 | 用户扫码 / 官方页面会话 | 登录页；无应用 preload / 令牌注入 |
| 渲染进程 | Rust | REST | `http://127.0.0.1:<port>/api/*` | `X-BossAgent-Token`（主进程注入）+ `Origin` / `Host` 校验 | JSON |
| 渲染进程 | Rust | WebSocket | `ws://127.0.0.1:<port>/ws/agent` | 同上（升级请求同样经 `webRequest` 注入） | 方向 Agent 事件流 |
| 渲染进程 | Rust | WebSocket | `ws://127.0.0.1:<port>/ws/tasks` | 同上 | 全局任务事件流（含日志增量；不设 SSE） |
| Rust | Pi | JSONL RPC | stdin / stdout | 子进程 env 白名单，不含运行时令牌 | 命令 / 响应 / 事件 |
| Pi | Rust | MCP Streamable HTTP | `http://127.0.0.1:<port>/mcp` | `Authorization: Bearer <方向作用域 token>`；若请求带 `Origin` 则必须为本地 | 工具调用 |
| Pi | 模型提供商 | HTTPS | 自管 Pi 目录 `agent/pi/models.json` 中的 provider | 用户 API Key | 档案 / JD / 对话 |
| Rust | Python | JSONL | stdin / stdout | 子进程 env 白名单，不含运行时令牌 | 命令 / 事件 |
| Python | Chrome | CDP | `127.0.0.1:9333`（Rust 预检后下发；端口被外部占用 → `CDP_PORT_IN_USE`） | — | 自动化 |
| Chrome | BOSS | HTTPS | — | 用户 Cookie | 页面 / wapi |
| Rust | ChromeDriver | WebDriver HTTP | `http://127.0.0.1:9515`（Rust 启动 chromedriver，端口由 `chromedriver.port` 配置） | 仅接受本机地址 | 会话 / 动作 / 脚本（始终 `debuggerAddress` 附加；消息正文只作脚本参数经回环传递，不进 chromedriver 日志） |
| ChromeDriver | Chrome | DevTools | — | — | 动作 |
| Rust | BOSS | MQTT over WebSocket | `wss://ws.zhipin.com/chatws` | 建连口令 `wt2`（`get/wt`，取不到退回 Cookie）与 `getUserInfo` 返回的 token；握手变体见 §9.7 | CONNECT / CONNACK / PUBLISH（QoS1）/ PUBACK；无法识别的下行按 `unverified` |
| Rust | BOSS | HTTPS | M1：`wapi/zpuser/wap/getUserInfo.json`（账号核验）与筛选项元数据 3 个公共接口（`wapi/zpgeek/pc/all/filter/conditions.json`、`wapi/zpCommon/data/position.json`、`wapi/zpCommon/data/industry.json`，不带 Cookie）；M4：`wapi/zprelation/friend/getGeekFriendList.json`（好友列表，≤ 5 页）、`wapi/zpchat/geek/historyMsg`（历史）、`wapi/zppassport/get/wt`（MQTT 口令） | 用户 Cookie（仅 Rust 内存） | M1：账号核验 / 筛选项元数据；M4：会话定位 / 历史与送达核验 / MQTT 口令 |

### 4.4 浏览器实例生命周期

两类操作共用同一个登录身份（工作区 `.chrome_profile`），但由不同容器驱动：

| 维度 | 采集 / 登录 Chrome | 页面动作 Chrome（打招呼 / 换微信） |
|---|---|---|
| 驱动者 | Python sidecar（DrissionPage / CDP） | Rust（WebDriver → ChromeDriver） |
| 启动方式 | 以 `.chrome_profile` 为 `user-data-dir`，CDP 端口 9333（BossAgent 自有默认值；BossFlow 为 9222 起向上扫描），窗口初始大小 1440×900，`--disable-blink-features=AutomationControlled` | **始终** `debuggerAddress=127.0.0.1:<port>` 附加到已登记的已登录实例；实例不存在 → `LOGIN_REQUIRED` 并引导"刷新登录态"，**不以同一 `.chrome_profile` 另起**（ADR-022） |
| 互斥 | 持有全局浏览器锁 | 持有全局浏览器锁（`try_acquire`，冲突 409） |
| UA / 视口 | **不随机化 UA、不随机化窗口**（改造 BossFlow）；保留 `--disable-blink-features=AutomationControlled` | 不覆盖 UA、不注入设备视口；附加现有实例时保持原窗口与视口（F-10-11） |
| 生命周期 | 可能在 sidecar 退出后仍存活；Rust 以 `BrowserInstance{port, pid, project_id, profile_dir}` 登记（sidecar 附着后以 `login_state{pending, pid}` 上报，Rust 登记） | WebDriver 会话在 `Drop` 时发 `DELETE /session`（平台写在尝试点前失败时显式关闭）；不结束附加的宿主 Chrome；`chromedriver.exe` 由 Rust 在应用退出时结束（只结束自己拉起的进程；启动时对账只结束镜像为 `chromedriver.exe` 的遗留进程） |
| 关闭 | sidecar 从不关闭 Chrome。Rust 在应用退出（`shutdown_all`）、删除方向前（`shutdown_project`，Windows 下 Chrome 占着工作区目录无法删除）、他方向预检时关闭已登记实例；只结束登记 pid 且镜像为 `chrome.exe` 的进程 | 同左 |

规则：
1. 采集运行中页面动作不得附加到采集中的实例（锁冲突 409）；采集结束并释放锁后，页面动作才可附加。
2. 同一 `.chrome_profile` 下两类操作必须呈现一致的 UA / 语言 / 平台指纹，避免"同一 Cookie 两种环境"的可疑信号（ADR-012）。
3. 页面动作默认非 headless，用户可看到真实点击。
4. **CDP 端口冲突处置**（M1 实现，ADR-024）：Rust 下发登录 / 采集前先做预检 `browser::cdp::preflight`。端口空闲判定先试 `TcpListener::bind`（绑定成功即空闲，冷路径零延迟；Windows 下对无人监听端口的连接探测要等超时），绑定失败再 `GET /json/version`（1 s 超时、8 KB 有界读）。有监听且是 DevTools 端点时：占用者是**登记 pid 仍在监听**的本方向实例 → 直接复用（`Ours`）；是他方向的已登记实例 → 关闭后等端口释放再下发（`ClosedOther`）；未登记但命令行归属本应用（`chrome.exe`、无 `--type=`、`--user-data-dir` 位于 `<HOME>/projects/` 下）的遗留 Chrome → 关闭后下发；其余未登记程序与「有监听但不是 DevTools 端点」的未知程序 → `CDP_PORT_IN_USE`（409），提示在设置中更换端口或关闭占用进程，**不附加到未知实例**。登记只在监听者仍是登记 pid 时有效（端口被别的进程接管即视为未登记）。关闭顺序：① CDP `Browser.close` ≤ 2 s → ② `taskkill /pid`（WM_CLOSE）≤ 3 s → ③ `taskkill /pid /t /f`；关闭失败或关闭后端口仍被占用同样返回 `CDP_PORT_IN_USE` 并保留登记。
5. **启动对账**：应用启动时在孤儿任务对账之后枚举命令行归属本应用的 `chrome.exe` 主进程并关闭（PowerShell `Get-CimInstance`，约 1 s；仅 `chrome.exe`、无 `--type=`、`--user-data-dir` 在 `<HOME>/projects/` 下），逐条审计 `chrome.cleanup`。
6. **ChromeDriver 启动归属**（ADR-022；M4 落地在 `browser::driver::DriverManager`）：按「设置项 `chromedriver.path` → `<HOME>/driver/chromedriver.exe` → `PATH`」定位，以 `--port=<chromedriver.port | 9515> --allowed-ips=127.0.0.1` 启动（子进程环境为白名单，不含运行时令牌），`GET /status` 就绪 ≤ 10 s，日志在 `<HOME>/logs/chromedriver.log`，pid 记在 `<HOME>/chromedriver.pid`。端口上已有 chromedriver 在监听则直接复用（不算自有、不结束），被别的程序占用则报错；启动对账只结束镜像为 `chromedriver.exe` 的遗留进程（审计 `chromedriver.cleanup`），应用退出时结束自有进程。**大版本匹配不在启动时强制**：只在环境检测里报告「未找到 / 读不到版本 / 与 Chrome 大版本不一致」并给出指引，由用户安装 Chrome for Testing 版本（Selenium Manager 为 P1）。`excludeSwitches` / `useAutomationExtension` 等 ChromeDriver 能力只在**新建会话**时生效，附加模式下不起作用——因此减少自动化特征（`enable-automation` 等）的启动参数必须由 sidecar 启动 Chrome 时施加，这也是"页面动作不另起 Chrome"的原因之一。
7. **应用内登录的临时实例**（ADR-025）：扫码等待阶段不启动 Chrome。候选 Cookie 核验通过后，sidecar 收到 `login{cookies, headless:true}` 才附着当前方向已登记实例，或以同一 `.chrome_profile` 新起无窗口临时实例，注入 Cookie、探针并重新导出；不打开登录页。Rust 只关闭本次新起且已登记的同方向临时实例，复用实例保留；关闭失败保留登记供健康检查与退出清理。扫码窗口自己的非持久化 Electron session 由主进程 `clearData()`，与 Chrome profile 是两套独立存储。

---

## 5. 组件视图

C4 L3。

### 5.1 Rust 后端模块树

单 crate `bossagent-backend`：`src/lib.rs` 导出全部模块（可被集成测试直接引用），`src/main.rs` 只做 env 解析 → 迁移 → 构造 `AppState` → 监听，并把监听器交给 `shutdown::run` 有序退出（ADR-001；M6 阶段 C 起，ADR-032）。

| 模块 | 职责 | 关键类型 | 服务的 PRD 功能 |
|---|---|---|---|
| `main` | 装配（关闭序列在 `shutdown`） | — | PRD §6.8 |
| `shutdown`（M6 阶段 C） | 运行 HTTP 服务器直到关闭信号（`POST /api/system/shutdown` 或 Ctrl+C）；`finish` 按固定次序收尾：触发关闭信号（HTTP 停止接收新连接并开始排空）→ 停止活动任务 → 补做岗位重评 → 停 Pi → 停 sidecar → 关闭已登记的 Chrome → 结束自有的 chromedriver → 释放 PID 文件 → 等 HTTP 服务器排空（≤ `HTTP_DRAIN_TIMEOUT` 2 s）→ 审计 `app.stop`。Pi 必须先于「等排空」（ADR-032） | `HTTP_DRAIN_TIMEOUT`、`run` | PRD §6.8、ADR-023、ADR-032 |
| `config` | 环境变量、`Paths{home, db, projects_dir, logs, resource_dir}`、`Settings` 门面 | `EnvConfig`、`Paths` | F-09-05 |
| `error` | 统一错误：`code` + HTTP 状态 + 中文消息 + `details`；REST / MCP / WS 三种渲染 | `AppError`、`ErrorCode` | PRD §4.5 |
| `state` | `AppState`：db、bus、queue、lock、pi、confirm、cookies、browser 实例、`rescore`（M2：每方向去抖的岗位重评调度器）；M4 加 `executor`（全局平台写执行器）、`breaker`（两路熔断的内存镜像）、`driver`（ChromeDriver 进程管理；测试注入假进程操作）；M5 加 `interview_lock`（创建 / 完成 / 中止 / 快捷动作 / 转入简历建议串行；捕获写入不占它，ADR-030） | `AppState` | — |
| `bus` | Agent 事件按方向广播，滞后要求快照（全局任务事件总线独立为 `tasks::events`） | `EventBus`、`Envelope` | F-04-01 |
| `api::auth` | 运行时令牌中间件（REST / WS）、`Origin` / `Host` 校验（含 `BOSSAGENT_DEV=1` 的 Vite Origin 白名单）、`McpScope` 提取器 | `AuthLayer`、`McpScope` | PRD §4.5 |
| `api::rest::*` | 按资源分文件。M0 + M1 已有：`health`、`env`、`system`、`projects`（含 `PUT /projects/{id}/config`）、`settings`、`sessions`、`agent`、`confirmations`、`audit`、`tasks`、`jobs`；M2 加 `resumes`（multipart 上传、版本列表、读取文本）、`profile`（档案项增改查 / 批量确认 / 拒绝 / 合并 / 拆分、画像摘要）、`candidates`（候选列表）；M3 加 `suggestions`（建议草案列表 / 详情 / 审阅决定 / 重新绑定、按岗位取当前草案）、`tailored`（定制简历列表 / 详情 / 编辑保存；对话来源档案项仍走既有 `profile` 的新增 / 确认接口）；M4 加 `conversations`（会话列表 / 详情 / 按岗位读取 / 同步）、`messaging`（招呼 / 消息 / 换微信的预览与执行）、`attempts`（待核对列表 / 补录）、`browser`（「在浏览器中查看」）、`dev`（仅开发期注册的只读页面探针；`settings` 加熔断解除）；M5 加 `interviews`（列表 / 详情 / 放弃 / 快捷动作 / 转入简历建议——没有创建与完成端点，二者只走 MCP 两段确认）；M6 阶段 A 加 `diagnostics`（诊断包导出 + 数据目录路径），`audit` 扩为筛选 + 键集翻页，`agent` 加配置导入；方向作用域由 `rest::scope_project` 统一解析。`JobFilter` 与 MCP 共用 | `JobFilter`、DTO | F-01 ~ F-10 的 REST 面 |
| `api::ws` | `/ws/agent`：方向 Agent 事件；`/ws/tasks`：全局任务事件；背压与快照补偿 | `WsProject`、`agent_stream`、`tasks_stream` | F-02-04、F-04-01 / 02 / 03 |
| `mcp` | rmcp `ServerHandler` + `#[tool_router]`；`context`（scope 注入）、`confirm`（`ConfirmationStore`）、`envelope`（`ToolOk` / `ToolErr` → `CallToolResult`）、`tools::preview_action`（两阶段写工具共用；出票前先经 `preview_contract` 核对预览形状，§8.5 M6 卡片规则） | `BossAgentMcp`、`ConfirmationStore`、`Ticket` | PRD §4.2、§4.5 |
| `mcp::tools::{projects,collection,jobs,resumes,profile,candidates,messaging,interviews}` | 规划 32 个工具，按组分文件，八个 `#[tool_router]` 合成一个 `ServerHandler`；**M1 已实现 11 个**——`projects`：`list_projects` `get_project` `create_project`；`collection`：`update_project_config` `request_login` `get_login_state` `start_collection` `get_task_status` `stop_collection`；`jobs`：`search_jobs` `get_job`；**M2 加 7 个（共 18）**——`resumes`：`get_resume`；`profile`：`get_profile` `upsert_profile_items` `confirm_profile_items`；`candidates`：`list_candidates` `set_candidate_status` `save_job_assessments`；**M3 加 5 个（共 23 = 12 读 + 11 写）**——`resumes`：读 `get_resume_suggestions` `list_tailored_resumes` `get_tailored_resume`，写 `save_resume_suggestions` `save_tailored_resume`；**M4 加 5 个（共 28 = 14 读 + 14 写）**——`messaging`：读 `get_conversation` `list_conversations`，平台写 `send_greeting` `send_message` `exchange_wechat`；**M5 加 4 个（共 32 = 16 读 + 16 写，规划全量已注册）**——`interviews`：读 `list_interviews` `get_interview`，写（需确认）`create_interview` `finish_interview`。读工具 `readOnlyHint`，平台写工具 `destructiveHint` | `ToolRegistry` | PRD §4.2 |
| `agent::pi_proc` | 定位 Pi 入口、拼装参数、spawn、stderr 尾部环形、退出监听、关闭序列 | `PiProcess`、`PiArgs` | PRD §4.1、F-04-11 |
| `agent::rpc_client` | LF 分帧、`id` 关联、类型化命令、超时 | `PiRpcClient`、`PiCommand` | PRD §6.4 |
| `agent::events` | 原始事件路由：总线 / 面试捕获 / 会话索引 / 进程状态。M5：`entry_appended`（`customType = bossagent.interview_turn`）经 `interviews::capture::parse_turn` 校验后「上膛」，下一条 assistant `message_end` 取走上膛的条目（未上膛且文本非空 → 整条按 `summary`）；用户消息（非系统类提示）→ 回答；`agent_settled` 与 `reset_session` 丢弃上膛条目。路由器仍是纯函数，只产出 `Effects.interview: Option<Captured>`，落库在 `manager::apply_effects`（ADR-030） | `PiEventRouter`、`Effects` | PRD §4.6 |
| `agent::extension_ui`（规划，未实现） | `extension_ui_request` → UI → `extension_ui_response` | `ExtensionUiBridge` | PRD §4.6。原排在 M5，因随包扩展没有发起 `extension_ui_request` 的场景而顺延（ADR-030） |
| `agent::commands` | 用户消息组装（固定岗位行、快捷动作文案、确认同意文案）、`prompt` / `steer` / `follow_up` 选择 | `PromptBuilder` | F-04-08、F-04-10 |
| `agent::session_store` | **递归**扫描 `agent/sessions/**/*.jsonl`（显式 `--session-dir` 下 Pi 直接写入该目录，§6.7；递归以兼容 Pi 默认的 `--<cwd>--/` 布局），只索引 header `cwd` 等于本方向工作区的文件，解析 header 与 `session_info`，同步 `agent_sessions`，解析最近会话 | `SessionIndex` | F-04-05、PRD §4.7、ADR-005 |
| `agent::models` | 自管 Pi 目录的模型配置：设置页表单 → `agent/pi/models.json` 读写（`providers` 对象；整文件原子替换；API Key 不进 DB / 日志 / 响应，GET 只回 `api_key_set` + 掩码）、内置 provider 清单；导入入口在 `agent::config_import`（M6，ADR-031） | `ProviderInput` · `ProviderView` · `upsert_provider` · `list_providers` · `remove_provider` | F-09-02、ADR-021 |
| `tasks::{queue,service,events,logs}` | 串行单槽队列：`reserve` 占槽（占用即 409 `TASK_RUNNING`）、`TaskStatus` 状态机、进度；`service`：`enqueue` / `launch`（§8.2 时序）、共享事件循环 `dispatch_sidecar`、`stop`、`reconcile_orphans`、`TaskLimits`；`events`：全局任务事件总线（ring 2048，`task.update` / `task.log` / `task.snapshot` / `browser_lock.released`）；`logs`：2000 行环形缓冲 + `logs/tasks/<task_id>.log` | `TaskQueue`、`TaskSlot`、`RunningTask`、`Progress`、`TaskView`、`TaskRunCtx`、`Outcome`、`TaskEventBus`、`TaskEnvelope`、`TaskLogs`、`LogLine` | PRD §3.0、F-02-03 / 04 |
| `storage::repos::tasks` | `tasks` 表：插入、`ACTIVE_STATUSES` 查询、`finish`（终态 + `error_code` / `stats_json`）、`fail_orphans`（启动对账） | `TaskRow`、`TaskRepo` | PRD §3.0 |
| `tasks::sidecar` | sidecar 进程管理（`WorkerTarget::locate` 定位 → `spawn` / `start_for` / `shutdown`，env 白名单；定位次序不变——先资源目录 `crawler/` 下的 `worker.exe`，再 `worker.py` 源码；M6 阶段 C 起安装包真的带有随包 `worker.exe`，直接运行、不经本机 Python）+ JSONL 客户端（`subscribe` / `request` / `send` / `ping`）；命令与事件的协议类型、行长度上限、`STOP_REPLY_DEADLINE`；sidecar 错误码 → 任务错误码映射 | `SidecarClient`、`SidecarCommand`、`SidecarEvent`、`SidecarErrorCode`、`JobItem`、`DoneOutcome`、`task_error_code`、`WorkerTarget` | PRD §6.3、§9.6 |
| `tasks::collection` | 采集任务体：`start_collection`（配置非空 + 登录态门控 + §8.2 时序）→ 持锁下发 `collect` → `ingest`（校验 `boss_job_id` / `encrypt_job_id` → 规范化 → 粗评分 → upsert；M2 起在同一连接闭包内读取已确认画像，入库即按档案评分）→ `done`（含 partial 快照入库）/ `stop`；`start_process_partial`（断点续采）；终态前复核账号并刷新 Cookie 桶 | `IngestStats`、`Rejection`、`Prepared` | F-02-* |
| `tasks::login` | 登录任务体：`start_login`（外部 Chrome）/ `start_in_app_login`（默认桌面路径）→ 同一 ADR-023 占槽 / 锁 / CDP 预检时序；应用内模式以按 task_id 注册的内存一次性 channel 等待主进程提交 Cookie，期间续租、可取消、10 分钟总超时；候选 Cookie 经白名单 / 域 / `getUserInfo` 校验后下发 headless 播种。两种模式最终共用 `login` sidecar 事件 → `bind_exported_cookies` → `bind_account`；另含 `login_snapshot` / `login_state_view`、`invalidate_login` | `BindOutcome`、`BrowserView`、`LoginStateView`、`InAppLoginRegistry` | F-02-01、ADR-025 |
| `tasks::ocr` | P1：PDF 渲染 → OCR → 文本回传 | `OcrJob` | F-03-02 |
| `browser_lock` | 全局互斥锁：全部 `try_acquire`、忙即 409 `BROWSER_BUSY`（`details.holder` 带持有者用途与方向）；登录租约续期（`renew`）；RAII `LockGuard`，释放时经任务事件总线广播。用途（M4 起齐全）：`Login` / `Collection` / `PageWrite` / `PageWritePreview` / `Focus` / `ProjectDelete` | `BrowserLock`、`LockKind`、`Owner`、`LockGuard` | PRD §3.0、F-10-06 / 11 |
| `browser::instance` | 登记由本应用启动的 Chrome（端口、pid、归属方向、profile 目录） | `BrowserInstance`、`BrowserInstances` | §4.4 |
| `browser::cdp` | CDP 端口：`probe_cdp`（先试绑定再 `/json/version`，2 s 探测缓存）、`preflight`（§4.4 规则 4）、`close_instance`（三步关闭，只对登记 pid 且镜像为 `chrome.exe`）、`shutdown_all` / `shutdown_project`、`reconcile_startup`（遗留 Chrome 对账）、`port_pid`（`netstat` 解析监听 pid） | `CdpProbe`、`Preflight`、`LegacyChrome`、`ProbeCache` | §4.4、ADR-024 |
| `browser::driver` | ChromeDriver 进程管理（M4）：定位（设置 → `<HOME>/driver` → PATH）、`ensure_started`（`--port` / `--allowed-ips=127.0.0.1`，`/status` 就绪 ≤ 10 s；端口上已有 chromedriver 则复用且不接管）、`reconcile_startup`（只结束镜像为 `chromedriver.exe` 的遗留进程）、`shutdown`（只结束自有进程）、`health`；不做版本匹配校验；进程操作经 `DriverOps` 抽象，测试用假实现 | `DriverManager`、`DriverHealth`、`DriverOps`、`DriverCommand` | ADR-022、F-09-01 |
| `browser::webdriver` | 最小 W3C WebDriver 客户端（reqwest 直连）：仅回环地址、新会话 `goog:chromeOptions` 只带 `debuggerAddress`、窗口 1440×900 设一次、导航 / `execute`（同步与 async）/ W3C Actions 点击（被驱动拒绝时回退 DOM `click()` 并记 `fallback_click`）、会话 `Drop` 发 `DELETE /session` | `WebDriver`、`Session`、`DriverError`、`DriverStatus`、`ClickOutcome` | F-10-11、ADR-022 |
| `browser::scripts` | 注入脚本常量（附录 D，17 个；每个首行带 `/*bossagent:<name>*/` 标记，测试 mock 据此路由）：页面状态 / 身份探针 / 卡片与详情面板 / 沟通按钮 / 聊天页与输入框 / 交换卡片 / 最后一条外发 / 招呼弹层 / 输入并发送（唯一写脚本）/ 换微信确认弹层 / 薪资解码；`is_write_script` 限定只有 `type_and_send_chat` 可带文本参数 | — | F-10-02 / 07 / 11 |
| `browser::page` | 页面通道共用步骤（M4）：`attach`（无已登记实例 → `LOGIN_REQUIRED`）、`page_guard`（登录页 → `COOKIE_EXPIRED`，不熔断；验证页 → `VERIFY_PAGE`，按矩阵熔断）、`read_identity` + `identity_error`（与绑定账号不一致 → `BOSS_ACCOUNT_MISMATCH`；探针没有结果 → 本地错误）、`has_click_point`（点击目标须有坐标）、`click_then_confirm`（点击后读弹层）、`Clicked` / `Dialog` 结果 | `PageSnapshot`、`Identity`、`Clicked`、`Dialog` | F-10-02 / 07 / 11 |
| `browser::greet` | 页面原生打招呼（PRD §6.5）：`open`（按岗位标题 + 城市导航到职位列表）→ `before`（定位卡片 → 点卡片开详情 → 等详情面板对齐）→ `button`（读「立即沟通」文案 / 可用性 / 选择器）→ `send`（Actions 点击） | `ChatButton` | F-10-02 |
| `browser::message` | 页面输入框发消息（M4，ADR-029）：`open`（打开聊天页）→ `before`（打开该岗位会话、等输入框）→ `send`（输入文本并点发送；文本只作脚本参数） | `ChatInput` | F-10-03 |
| `browser::wechat` | 换微信（复用 BossKit `zhipin_browser.rs` 步骤）：`open` → `before`（读「换微信」按钮与已有交换卡片）→ `send`（只点一次）→ `wait_cards`（≤ 15 s 等交换卡片数增加） | `Exchange`、`CardWait` | F-10-07 |
| `browser::probe` | 开发期只读页面探针（M4，ADR-029）：按流程（招呼 / 消息 / 换微信）走一遍点前步骤，逐步报告候选选择器的命中数 / URL / 页面长度；**不点「立即沟通 / 发送 / 换微信」**，唯一会点的页面元素是岗位卡片；报告不含 Cookie 与消息正文 | `ProbeReport` | — |
| `browser::focus` | 「在浏览器中查看」（M4）：对已登记实例发浏览器级 CDP 命令 `Target.getTargets` → `Target.activateTarget`（没有聊天标签则 `Target.createTarget` 新开）；不点页面、不改已有标签；只返回 / 记录 URL，不返回页面标题 | `Focused` | PRD §3.9 |
| `zhipin::http` | BOSS HTTPS 读客户端（M1）：固定 UA、不跟随重定向、10 s 超时、响应体有界读、`code` 必填、风控码 9 / 36 / 37 → `PlatformRejected`；`with_read_retry`（仅读请求重试，ADR-023）；`loopback_client`（CDP 探测）与 ring CryptoProvider 安装 | `ZhipinClient`、`RetryPolicy`、`check_api_code` | PRD §4.5、§12.1 |
| `zhipin::user` | `getUserInfo` 调用与解析（`zpData.userId`） | `UserInfo`、`parse_user_info` | F-02-01 |
| `zhipin::cities` | BOSS 城市码表（BossFlow `CITY_CODE_MAP`）与中文名 ↔ 码互查 | `CITIES`、`city_code`、`city_name` | F-02-02 |
| `zhipin::cookies` | `project_id → CookieBucket` 内存分桶（仅 `wt2` / `__zp_stoken__` / `bst` 三个 Cookie）；`derive_status` 由桶与持久化到期时间推出登录态；提供 Cookie 头；不跨方向取值、不落盘 | `CookieJar`、`CookieBucket`、`LoginStatus`、`LoginSnapshot` | PRD §4.5、ADR-016 |
| `zhipin::protocol` | MQTT 3.1.1 报文与聊天 Protobuf 的手写 varint 编解码（移植 BossKit）：`connect_packet` / `publish_packet`（QoS1）/ PINGRESP / DISCONNECT、`decode_packet`（CONNACK / PUBACK / PINGRESP）、`encode_chat_message` / `decode_chat_message_text` / `decode_downstream`、`message_id` | `Packet`、`Downstream` | F-10-03 |
| `zhipin::ws` | 手写 WebSocket 客户端（M4，ADR-029）：`ws://`（明文，测试）与 `wss://`（`tokio-rustls` ring + webpki 根证书，ALPN `http/1.1`）握手，带 Cookie / Origin / UA / 可选子协议，**不依赖服务端回显子协议**；帧的收发；握手摘要与错误文本只含阶段与状态码，绝不含请求头的值 | `WsClient`、`WsEndpoint`、`WsFrame`、`Handshake`、`WsError` | F-10-03 |
| `zhipin::mqtt` | MQTT 通道传输（M4）：`MqttTransport::connect`（握手形态按 BossKit 线上形态从高到低逐个尝试，首个拿到 CONNACK 0 的形态进程内缓存；口令 `wt2` 取 `get/wt` 否则 Cookie）→ `MqttSession::publish_text` → `PublishOutcome`（`Acked` / `Rejected{code}` / `Unknown`——无法识别的下行按 `Unknown`，绝不判拒绝）；`DEFAULT_GREETING_TEXT`（MQTT 招呼文本常量） | `MqttClient`、`MqttTransport`、`MqttSession`、`MqttCredentials`、`MqttTarget`、`PublishOutcome`、`MqttError` | F-10-03 |
| `zhipin::history` | BOSS 会话读接口（M4）：`fetch_friend_list`（好友列表 ≤ 5 页，按 `encrypt_job_id` 定位 HR 与 `encryptBossId`，读满仍有更多即 `truncated`）、`fetch_history`（`historyMsg`）、`verify_outgoing`（精确核验「我 → 目标」的同文消息，按 `VerifyPlan` 重试） | `FriendList`、`Friend`、`VerifyPlan`、`VerifyOutcome` | F-10-01 / 05 |
| `zhipin::mask` | 脱敏（M4，不引入正则 crate、按字节扫描）：≥7 位数字、邮箱、URL / 裸域名、Markdown 链接、微信号样式 → `[redacted]`；交换卡片按类型整体替换为 `[交换微信卡片]`，非文本为 `[非文本消息]`；`validate_outgoing`（1–200 字、单行、无控制字符，本地拒绝 URL / 裸域名 / Markdown 链接 / 邮箱 / 手机号样例 / 微信号样式） | `mask_text`、`mask_message`、`validate_outgoing`、`OutgoingError` | F-10-03、PRD §3.9 |
| `zhipin::throttle` | 账号级节流（M4）：`check` 只读判定（招呼 = 最小间隔 + 每日上限，消息 = 最小间隔，换微信不占）；`commit_attempt` 在尝试点写 `throttle.last_send_ts` 与当日 `throttle.greeting_count.<yyyy-mm-dd>`；`release_reserved` 只在人工补录「未发送」时回退；键按账号跨方向共享 | `Limits`、`Quota`、`Reservation`、`ThrottleDecision` | F-10-06 |
| `zhipin::breaker` | 持久化熔断（M4）：scope `send` / `page_write`，键 `breaker.<scope>.{open,reason,tripped_at}`；`trip` 幂等（保留首个原因，新打开才发 `breaker.tripped`）、`reset`（只经 REST，发 `breaker.reset`）、`snapshot`；启动时读回，重启不自动解除 | `CircuitBreaker`、`Scope`、`BreakerState` | F-10-10 |
| `zhipin::filters` | 筛选项元数据：3 个公共接口 → `normalize`，12h 缓存（`filters.meta.cache_json` / `fetched_at`）+ 内置回退表；结果永不由 5xx | `FilterMeta`、`builtin_fields`、`normalize`、`filter_meta` | F-02-10 |
| `jobs::config` | 方向采集配置：`keywords` / `cities` / `filters` / `limits` / `min_salary` / `blacklist` 六键的校验、`merge_patch`（未知顶层键保留）、`validate_for_start`（启动采集前的非空校验）、AGENTS.md「采集方向」段 | `CollectionConfig`、`Filters`、`Limits`、`Blacklist`、`FieldError`、`Merged` | F-02-02 |
| `jobs::{normalize,query}` | 规范化：薪资解析、城市归一、私有区数字还原、JD 清洗（< 100 字拒收）、`similarity_key`（sha256）、粗评分；查询：`JobFilter` → SQL（筛选 / 排序 / cursor），REST 与 MCP 共用；`get` 清零 `is_new`；`JobDetail` 带出候选与 `agent_assessment`（M2） | `parse_salary`、`normalize`、`NewJob`、`RejectReason`、`JobFilter`、`JobSort`、`Cursor`、`JobCard`、`JobDetail`、`Related` | F-02-06 / 07、F-06-* |
| `jobs::candidates` | 候选状态机（`CANDIDATE_TRANSITIONS` / `reachable` / `transition`，非法迁移 400）、备注（≤ 500 字，单行）、候选列表（最近更新在前，带 `total`）；`plan_put` 供 MCP 预览、`put` / `remove` 供重放与 REST；审计 `candidate.set` / `candidate.remove`，发布 `jobs.updated{reason:"candidate"}` | `CandidateCard`、`CandidatePage`、`CandidateFilter`、`PlannedPut` | F-05-03、F-06-02 |
| `jobs::assessment` | Agent 评估：结构校验（结论三选一、`covered` 只认已确认档案的 `[P-n]`、缺口 / 风险 ≤ 3、理由 1–2、待确认 ≤ 10）、按批 ≤ 20 部分接受、写入 `jobs.agent_assessment_json`；`plan` 供预览、`save` 供重放；审计 `agent.assessment.save`，发布 `jobs.updated{reason:"assessment"}` | `AgentAssessment`、`NewAssessment`、`AssessmentPlan`、`SavedAssessments` | F-05-02 / 04 / 05 |
| `storage::repos::jobs` | 按 `(project_id, boss_job_id)` upsert（刷新可变字段与 `last_seen_at`，不动 `first_seen_at` / `is_new`；新行 `is_new=1`）、`existing_boss_ids`、列表 / 详情查询、`clear_is_new`；M2 加 `list_for_rescore`（按 id 分块取粗评分输入列）、`update_scores`、`update_assessments`、`list_by_ids` | `JobRepo`、`RescoreRow`、`CoarseScore` | F-02-06、F-05-04 |
| `scoring::coarse` | 规则粗评分 v2（技能覆盖 / 经验 / 学历 / 薪资；1–5 分 + 理由 + 置信度 + 等级），`ProfileSummary` 只取 confirmed 项（`profile::summary::confirmed_summary`）；入库时与档案变更后的重评共用同一评分器与同一套输入构造 | `CoarseScorer`、`CoarseInput`、`CoarseResult`、`ProfileSummary` | F-02-08、ADR-013 |
| `profile::{items,summary,rescore}` | 档案项（M2）：手动新增 / 编辑 / 批量确认 / 拒绝 / 恢复 / 合并 / 拆分、简历来源项的批量写入与部分接受、来源定位规则（简历项 `source_ref` 由服务端在原文定位；手动项记录入人与时间）、联系方式服务端拦截；每次写入经 `mutate_hook` 审计 `profile.item.<via>` 并发布 `profile.updated`。`summary`：已确认档案的画像摘要（技能 / 年限 / 学历）。`rescore`：`RescoreScheduler`（每方向 500 ms 去抖、500 行 / 块）在档案变更后重评全库岗位 | `ProfileItemView`、`NewItem`、`ResumeUpsert`、`UpsertOutcome`、`ProfileFilter`、`Via`、`SummaryView`、`RescoreScheduler`、`RescoreOutcome` | F-03-03 ~ 07、F-05-01 |
| `resumes::service` | 上传（扩展名 / 大小校验 → 取文本 → 版本号 `max+1` → 先入库再落盘、失败回滚）→ 审计 `resume.upload`；版本列表（降序）、详情、读取提取文本（路径必须仍在该方向 `resume/` 内，下发 ≤ 200 KB） | `ResumeView`、`ResumeText` | F-03-01 / 05 |
| `resumes::parser` | md / txt / pdf / docx → 纯文本（`extract_text`）：去 BOM、非 UTF-8 回退 GB18030、统一换行；PDF 先识别加密再取文本层并收起汉字间空格；DOCX 按文档顺序取段落与表格；扫描件判定（`chars < 20`）；`locate_quote` 空白不敏感定位原文引用 | `ResumeFormat`、`ParsedText`、`ParseError` | F-03-02 / 03、PRD §6.6、ADR-026 |
| `storage::repos::{resumes,profile,candidates}` | `resumes`：版本号分配（唯一索引兜底）、列表 / 详情 / 按版本取；`profile_items`：插入 / 更新 / 状态批量流转 / 删除 / 三态计数 / 已确认项；`candidates`：读取 / 写入状态与备注 / 删除 / 游标列表。所有查询强制 `project_id` | `ResumeRepo`、`ProfileItemRepo`、`CandidateRepo` | F-03-*、F-05-03 |
| `storage::repos::{suggestions,tailored}` | M3。`suggestions`：`by_job` / `get` / `exists` / `list` / `insert` / `regenerate`（`revision+1`、`decisions_json` 置空、`draft`）/ `apply_review`（只写 `decisions_json` + `status`）；`tailored`：`get` / `by_job` / `list` / `count_by_suggestion` / `insert` / `update` / `set_file_path` / `delete`。两表没有唯一约束，「查找 + 写入」在同一个 `Db::with_conn` 临界区内完成 | `SuggestionRepo`、`TailoredRepo` | F-07-* |
| `resumes::suggestions` | 建议草案（M3）：每个岗位一行（单连接临界区内「查找 + 写入」）；保存 = 条目与 JD 引用校验 → 首次插入 `revision=1`、再次保存 `revision+1` 且清空审阅层；审阅决定整单原子写入 `decisions_json`（存在任一 approved / rejected 即 `reviewed`）；rebind 重置该条决定并刷新 `evaluated_text_hash`；`get` / `by_job` / `list` 带生效值（审阅层 ?? Agent 原值）；`parse_save_input` 供 MCP 预览与重放共用，`preview_save` 只校验并统计将被丢弃的决定与旧版定制简历数 | `JdRequirements`、`SuggestionView`、`ItemView`、`SaveInput` | F-07-01 / 02 / 03 |
| `resumes::tailored` | 定制简历（M3）：每个岗位一行；保存前置检查顺序——岗位属于方向 → 建议属于方向且同岗位 → `suggestion_revision` 一致 → 建议已 `reviewed` → `expected_revision` 规则 → 证据校验；渲染 Markdown 并写入 `<工作区>/tailored/`（`.tmp` + rename，`file_path` 相对 HOME，首次写失败删行）；`update`（界面编辑）对未变块豁免校验；`job_summaries` 供岗位详情带出 | `TailoredView`、`TailoredSummary`、`BlockView`、`SaveInput` | F-07-04 / 05 |
| `storage::repos::interviews` | M5。`interview_sessions`：`insert`（恒以 `active` 入库；撞部分唯一索引 `interview_sessions_active_pi` 时 SQLite 只报列名，`is_active_unique_violation` 按这段文本辨认，由 `interviews` 领域模块映射为 `INTERVIEW_ACTIVE`）、`get` / `active_for_session` / `active_in_project` / `list`（最新开始在前、带上限）；`set_finished`（`active → completed \| aborted`，`UPDATE … WHERE status='active'` 并返回影响行数）；`interview_messages`：`insert_message` / `messages`（经会话表按方向过滤、按写入顺序）/ `delete_message`（快捷动作的提示没发出去时回滚）/ `counts` 与 `counts_many`（已问 / 已答 / 提示 / 跳过 / 最后题号）。所有查询强制 `project_id` | `InterviewRepo`、`InterviewRow`、`MessageRow`、`InterviewCounts` | F-08-* |
| `interviews` | M5。`mod`：领域函数——`create` / `finish`（只由 MCP consume 调用；`finish` 先写 Markdown 再置 `completed`，文件写失败面试仍 `active`）、`preview_create` / `preview_finish`（出票前校验，与 consume 同一规则）、`abort`、`abort_for_session` / `abort_active_in_project`（自动中止）、`action`（快捷动作：校验 → 写系统行 → `pi.prompt`，发不出去就删行）、`to_suggestions`（只下发提示词）、`list` / `get` / `get_for_agent`（后者才带 `outline`）、`job_id_of`（票据的岗位作用域）、`pinned_line`；`total_score` 读取时由 `report::total_score` 重算、从不入库。`plan`：`plan_json` 与 `CreateInput` 的解析 / 规范化（维度 5–12 个、`key` 小写标识且唯一、权重合计 100、`outline` 长度 = 题量且维度已声明）。`report`：报告解析与校验（`validate` 对照 JD、已问集合、回答原文、方案维度与已确认档案项；预览与 consume 各一次）、`total_score`（Σ 权重 × 评分 / 100 × 20）、文件名、Markdown 渲染。`capture`：`parse_turn`（条目形状校验）与 `record`（回合 / 普通发言 / 回答 → 消息行，只认当前 Pi 会话的 `active` 面试，失败只记日志）。`input`（私有）：参数取值与形状检查，错误统一带 `details.field` / `details.reason`。提示词常量 `PROMPT_{HINT,NEXT,SKIP,FINISH}`（快捷动作的系统提示，均以 `[BossAgent 面试：…]` 开头，不会被记为回答）与 `PROMPT_TO_SUGGESTIONS`（「转入简历建议」的指令正文，不带面试前缀）以及 `Action::parse` 也在这里 | `InterviewSummary`、`InterviewDetail`、`Plan`、`CreateInput`、`Report`、`Captured`、`Action` | F-08-* |
| `evidence` | 证据校验的唯一入口（MCP 与 REST 共用，ADR-028）：`EvidenceLookup` trait（`DbLookup` 基于 `ProfileItemRepo::get_many`）；`validate_suggestion_items`（条数 / 长度 / 枚举 / `safe` 必须绑定已确认同方向档案项）、`review_decisions`（批准 = 生效 `safe` 且文本自评估以来未变；`avoid` 不可批准）、`rebind`、`check_suggestion_target`（建议的方向 / 岗位 / revision）、`validate_content_blocks`（`block_id` / 类型 / 长度 / 绑定上限；事实型块与建议来源块的规则——后者须条目 approved + safe 且文本哈希一致；`prev` 中的相同块豁免）、`build_evidence_snapshot`。原排在 M2，因只服务定制简历而顺延（ADR-027） | `EvidenceItem`、`EvidenceLookup`、`SuggestionContext`、`ContentBlock`、`Decision`、`DecisionInput` | PRD §4.5、AC-07-* |
| `conversations` | 会话读取与同步的唯一入口（M4）：`list`（每页 50）/ `get` / `get_by_job`（默认只读本地，`refresh` 先同步）/ `list_by_jobs`（MCP：显式 1–5 个岗位或缺省最近 3 个）、`sync_job` / `sync_all`（好友列表 → upsert 会话行 → 历史去重落库，内容先脱敏；全量同步只给前 20 个会话拉历史，好友列表超 5 页或会话更多即 `truncated`）、`ensure_local_from_platform`（平台写前置同步：平台与本地都没有 → `CONVERSATION_NOT_FOUND`）、`job_summary`（岗位详情 `related.conversation`）；平台写留下的外发行由同步按 `text_sha256` + 120 s 时间容差认领（`claim_rank`），不重复插行 | `ConversationSummary`、`ConversationDetail`、`ChatMessageView`、`ConversationPage`、`SyncReport` | F-10-01 / 05 / 08 / 09 |
| `messaging` | REST / MCP 共用的平台写入口（M4）：`args`（`WriteAction` / `Channel` / `AttemptPoint` / `Caller` 与进入指纹的规范化参数）、`preview`（L1–L5 只读预检并起票；`already_sent` 5 分钟窗口）、`execute`（L6–L8，在 `PlatformWriteExecutor` 串行锁内：消费票据 → 终检 → 点前同步 → T1 只读预占 → 通道准备 → T2 尝试点 → 平台 I/O → 权威核验 → T3 终态）、`reconcile`（启动对账）、`resolve`（待核对补录）、`events`（`attempt.update` / `conversation.update` / 审计 `platform.write`） | `PlatformWriteExecutor`、`WriteOutcome`、`OutcomeStatus`、`WriteAttemptView`、`WriteLimits`、`PreviewOutcome` | F-10-02 ~ 07、ADR-017 |
| `storage::db` | 打开 / PRAGMA / 迁移；`Db{Mutex<Connection>}` 单写者 | `Db` | PRD §5.1 |
| `storage::repos::*` | 每个聚合一个 repo 文件；所有查询强制 `project_id` | — | PRD §5.1 |
| `audit` | `audit_log` 表 + `logs/agent-audit.log` JSONL；脱敏；M6：`AuditQuery`（方向 / 动作前缀 / 结果）筛选 + 按 id 倒序的键集翻页 `list_page`（`LIKE … ESCAPE`，`%` / `_` / 转义符按字面匹配） | `AuditService`、`AuditQuery` | PRD §4.5、F-09-06 |
| `env_detect` | Node / Pi / Python（M0）、Chrome（M1，候选路径 + 注册表 `App Paths` + 版本）、ChromeDriver（M4：定位规则同 `DriverManager`，`--version` 读不到或大版本与 Chrome 不一致只在报告里给指引）、采集 sidecar（M6 阶段 C：按 `WorkerTarget::locate` 的次序报告随包 `worker.exe` / 脚本 `worker.py`，都没有时给出重新安装的指引；随包时 `all_ok` 不看 Python）检测 | `EnvReport`、`ToolReport`、`WorkerReport` | F-09-01、§17 |
| `process` / `pid_file` | 隐藏窗口的子进程调用、按镜像名查询进程、`taskkill`；单实例 pid 文件 | — | PRD §6.8 |
| `workspace` | 创建方向目录、渲染 `AGENTS.md`（M1 起含「采集方向」段）/ `.pi/mcp.json`、删除时的规范化路径校验（删除前先关闭该方向已登记的 Chrome）、`safe_name`（文件名里的可读部分，M2 起用于简历文件，M5 起也用于面试报告文件名）；方向工作区的 `interviews/` 目录（M5，面试报告 Markdown） | `Workspace` | F-01-01 / 03、F-03-01 |
| `diagnostics`（M6） | 白名单诊断包：`manifest.json`（版本、时间、文件清单与字节数、被截断的文件名、未收录的任务日志数）、`health.json` · `env.json` · `settings.json`（剔除 `mcp.external_token_hash` 与 `boss.account_id`）· `projects.json`、`audit-tail.jsonl`（最近 500 条）、`logs/app.*.log` · `logs/agent-audit.log` · `logs/chromedriver.log`、各方向 `logs/tasks/*.log`（最新 50 个）；每个文件逐行打码（JSON 行走 `audit::sanitize` 再 `mask_text`，`Bearer …` 与 apikey / token / cookie / password / secret / authorization 之后的值打码）；单文件上限 1 MiB、任务日志 256 KiB（保留尾部，加截断标记）。绝不打包 `agent/pi/`、数据库、简历 / 定制简历 / 面试文件与 Pi 会话 | `Inputs`、`Bundle` | F-09-05 |
| `zip_store`（M6） | 仅存储（不压缩）的 ZIP 写入器：本地文件头 + CRC32 查表 + 中央目录，条目名与时间戳确定；`zip` crate 只作为 dev-dependency 做回读往返测试 | `ZipWriter` | F-09-05 |
| `agent::config_import`（M6） | 「从我的 Pi 配置导入」（ADR-031）：校验源目录（缺省 `~/.pi/agent`，忽略 `PI_CODING_AGENT_DIR`；可指定其它已存在且不是自管目录的目录）、只读其 `models.json` 与 `auth.json`、按 Pi 的解析次序分类凭据并给出不可导入原因；`apply` 在 `models.json` 写锁内把所选 provider 节点复制进自管 `models.json`（`apiKey` 取 `auth.json` 的 Key 或解析后的字面量，`!command` 原样复制、从不执行），已存在的按 `overwrite` 覆盖或跳过；从不写自管 `auth.json` 与源目录 | `Preview`、`ImportCandidate`、`Pick`、`Outcome` | F-09-02 |

唯一具备拆 crate 条件的是 `zhipin::{protocol,ws,mqtt,history,mask}`（零业务依赖，BossKit 单测可移植）；v1 不拆，待需要独立跑 BossKit 对照测试时再评估（ADR-001）。

### 5.2 分层与依赖方向

```text
api::{rest,ws}  ──┐
mcp::tools       ─┼──▶  services 层（jobs · profile · resumes · interviews · conversations · messaging · scoring · evidence）
tasks::{collection,login,ocr} ─┘        │
                                        ▼
       browser::{page,greet,message,wechat,probe,focus,driver} · zhipin::{ws,mqtt,history,throttle,breaker}
       （只接收参数、只读设置 / 实例登记 / 岗位行；业务落库与审计由 services 层完成）
                                        │
                                        ▼
                              storage::repos ──▶ SQLite
agent::*  ──▶ bus（只路由事件与转发命令，不依赖业务 services）
```

规则（代码评审清单）：
1. `api` 与 `mcp` 是仅有的两个入口层；只能调用 services，不得直接写 SQL。
2. `evidence` 被 `mcp::tools::resumes` 与 `api::rest::{suggestions,tailored}` 共同依赖；禁止在任一侧复制校验逻辑（AC-07-1 ~ 8 的单一实现点）。
3. `zhipin::{protocol,ws,mqtt,history,mask}` 是纯逻辑，不依赖 `storage` / `state`，只接收 Cookie / 参数并返回结果；`zhipin::{throttle,breaker}` 与 `browser::{page,driver,probe,focus}` 只读写各自的 settings 键与实例登记，`browser::{greet,message,wechat}` 只读传入的岗位行。**`platform_write_attempts` / `chat_messages` / `conversations` 的写入与平台写审计只在 `messaging` / `conversations` 里**——`zhipin::*` 与 `browser::*` 不落业务表、不审计平台写。
4. `browser_lock` 是 `AppState` 中的全局单例；`tasks::*`、`browser::*` 与 `messaging` 全部使用 `try_acquire`，忙即 409，不等待。
5. `agent::*` 不依赖业务 services；它只做事件路由与命令转发。`PiEventRouter` 是纯函数（不碰数据库），面试捕获只经它产出 `Effects.interview`；落库是 `agent::manager::apply_effects` 调 `interviews::capture::record`——与同一处的会话索引同步 `session_store::sync` 属于同一个豁免，路由器不得再做 I/O（ADR-030）。
6. REST 与 MCP 的平台写只能调用 `messaging::preview` / `messaging::execute`（全局 `PlatformWriteExecutor`）；禁止分别实现预检、节流、预占或发送流程。
7. 所有 repos 方法的第一个上下文参数携带 `project_id`；跨方向引用一律返回 `EvidenceError::CrossProject` / `NotFound`。
8. （M2）档案项、候选、评估的校验只有一份实现：REST 与 MCP 都调用 `profile::items` / `jobs::candidates` / `jobs::assessment`。MCP 预览走 `plan_*` / `preview_*`，重放与 REST 走 `apply_*` / `put` / `save`；预览与重放都按**当前库**判定（`plan_*` 只读不写），票据参数即规范化后的参数，因此同参重放的结果与用户在卡片上看到的一致（除非期间用户改过数据，此时以当前库为准）。`upsert_profile_items` 省略 `resume_id` 时，服务端在预览签发与重放消费前都把“最新版本”解析为具体 id 纳入票据参数；期间最新版本变化会使原始省略参数的重放指纹不符并返回 409，不得静默改写用户批准的简历版本。
9. （M5）面试的创建与完成只有 `mcp::tools::interviews` → `confirm.consume` → `interviews::create` / `interviews::finish` 一条路；REST 不得新增创建 / 完成端点，也不得代写报告或简历建议草案。报告事实校验只有 `interviews::report::validate` 一个实现点，预览与 consume 都调用它；`total_score` 只由 Rust 计算。`outline` 只经 `interviews::get_for_agent`（MCP `get_interview`）出 Agent，REST 视图不得带出。
10. （M6）设置、审计查看、数据目录路径、诊断导出与 Pi 配置导入只走 REST，Agent 没有对应的 MCP 工具；`agent::config_import` 是唯一读取用户 Pi 目录的模块，只读 `models.json` 与 `auth.json` 两个文件，且只写自管 `models.json`（与设置页表单共用同一把写锁和同一种原子替换），永不写自管 `auth.json`、永不写用户目录；`diagnostics` 只按白名单取文件并逐行打码，REST 层不得自行往包里加文件。

### 5.3 Electron 主进程

| 组件 | 职责 |
|---|---|
| `main.mjs` | 单实例锁 → `randomBytes(32)` 运行时令牌 → `net.listen(0)` 取空闲端口 → spawn Rust（env：`BOSSAGENT_HOME` · `BOSSAGENT_PORT` · `BOSSAGENT_RUNTIME_TOKEN` · `BOSSAGENT_RESOURCE_DIR` · `BOSSAGENT_WEB_DIR`（打包）；dev 另加 `BOSSAGENT_DEV=1` 与 `BOSSAGENT_VITE_PORT`）→ 健康轮询（250 ms × 80 = 20 s，主进程自行带令牌头）→ `session.defaultSession.webRequest.onBeforeSendHeaders` 注入 `X-BossAgent-Token` → 加载渲染进程 → CSP → 托盘 → 退出序列；窗口图标取 `appIcon()`（打包版为 `<资源根>/app-icon.ico`，dev 为 `build/icon.png`；图标由 `scripts/make-icon.mjs` 生成，M6 阶段 C）。**打包版渲染进程由 Rust 同源托管**（v0.4，ADR-009）：`loadURL("http://127.0.0.1:<port>/")`，页面导航、`/assets/*`、REST 与 `ws://127.0.0.1:<port>/ws/agent` 升级请求同源，注入过滤 `${backendUrl}/*` + `ws://127.0.0.1:<port>/*` 一个前缀全覆盖（M0 实测导航与静态资源请求均带头，Rust 侧静态资源也在令牌层之下）；dev 加载 Vite `http://localhost:<vitePort>`，注入**只对** `${viteUrl}/api/*` 与 `ws://<vite host>/ws/*` 路径生效（Vite HMR 的 WebSocket 与任何第三方请求不带令牌）。令牌只在主进程内存：主进程自身对后端的 `fetch`（健康轮询、退出序列）不经过 `webRequest`，必须自行带头；渲染进程任何脚本都拿不到令牌——`BOSSAGENT_DEV_VERIFY=1\|flow\|settings\|chat` 验证钩子在主进程扫描渲染进程全局对象 / 存储 / 页面与同源资源源码确认无令牌字面量，报告写 `<HOME>/logs/dev-verify.json`（dev 与打包版均可运行；`BOSSAGENT_DEV_VERIFY_QUIT=1` 写完即退出）；`settings` 与 `chat` 两种模式是 M6 的脚本走查（`chat` 用页面内 `window.fetch` 替身喂合成数据，§14.1）；`settings` 模式自 M6 阶段 C 起同时记录环境检测表的文字与 health 的工具数，两种模式都已在打包版上运行过（§14.1）。M6：`will-download` 处理器——非本应用来源的下载一律取消；本应用来源的下载（当前只有诊断包）不预设保存路径，只经 `setSaveDialogOptions` 给出默认目录（系统「下载」）与取自 `Content-Disposition` 的文件名，因此始终弹出「另存为」；来源判定与文件名清洗在 `download-policy.mjs` |
| `boss-login.mjs` | 应用内扫码登录（ADR-025）：主进程先启动 `/api/tasks/login/in-app`，再创建父窗口为 `mainWindow` 的模态 `BrowserWindow`。每次任务使用不带 `persist:` 的独立 session，创建后立即注册 `will-download` 并对所有下载 `preventDefault()`（default session 的诊断包白名单不覆盖它），不加载应用 preload，`nodeIntegration:false` · `contextIsolation:true` · `sandbox:true` · `webSecurity:true`；只允许 HTTPS 的 `zhipin.com` / `*.zhipin.com` 导航，拒绝弹窗与权限，不注册令牌注入。主进程每秒读取该 session 的白名单 Cookie，发现 `wt2` 后直接 POST 给 Rust，失败只退避重试且不记录秘密；Cookie / 任务轮询在 `loadURL` 前启动，导航有 30 s 上限，页面 stalled 也能发现任务终态或退出。启动请求不套用普通 10 s abort（中止 fetch 不会撤销 Rust，且会丢失任务 ID）；应用退出不等待未决启动，整体清理有 15 s 上限。轮询任务终态后关窗，用户关窗或应用退出时停止任务，清理定时器并 `clearData()`。React 仅收到原 `TaskView`，收不到 Cookie 或令牌 |
| `download-policy.mjs`（M6） | 下载策略纯函数：`isOwnDownload(url, origins)`——只认 `blob:<本应用源>/…` 或本应用源上精确的 `/api/diagnostics`，其余一律视为外部下载由主进程取消；`safeDownloadName(name)` 清洗 `Content-Disposition` 给出的文件名。主进程 `will-download` 处理器据此决定「取消」或「弹另存为对话框（不预设保存路径）」。当前唯一的下载是设置页的诊断包；`node --test desktop/download-policy.test.mjs` |
| CSP | 经 `onHeadersReceived` 只对 HTML 响应加 `Content-Security-Policy`（不在 `index.html` 写 meta）：打包版 `default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self' ws://127.0.0.1:*; object-src 'none'; base-uri 'self'; frame-ancestors 'none'`——因此 `web/index.html` 不得含内联脚本，主题在 `main.tsx` 里按 `localStorage['bossagent.theme']` 先于首帧应用；dev 放宽（Vite HMR 需内联脚本与到 dev server 的 WS） |
| `preload.cjs` | 仅暴露 `window.bossagentDesktop = {platform, getSettings, setSettings, openPath, setTheme, startBossLogin}`；`startBossLogin` 只接收 `projectId` 并返回 `TaskView`，没有 Cookie / 令牌 / 任意导航桥接；`contextIsolation: true`、`sandbox: true`、`nodeIntegration: false`、`webSecurity: true`、`titleBarStyle: 'hidden'` + `titleBarOverlay`；CSP 禁止远程脚本 |
| IPC | `bossagent:settings:get/set`、`bossagent:theme-changed`、`bossagent:open-path`（主进程校验相对路径位于 `BOSSAGENT_HOME` 内：`openPath('logs')` · `openPath('agent/pi')`）、`bossagent:boss-login:start`（先以 `trustedUrl(event.senderFrame?.url)` 验证调用者；第三方 BOSS 窗口无此 preload，不能调用） |
| `scripts/run-desktop-dev.mjs` | 开发启动（不引入 electron-vite）：`cargo build`（debug）→ 取空闲端口 → Vite `createServer({ root: web, server: { proxy: { '/api': {target, changeOrigin}, '/ws': {target, ws: true, changeOrigin} } } })` → `electron .`（env `BOSSAGENT_BACKEND_PORT` / `BOSSAGENT_BACKEND_BIN` / `BOSSAGENT_DEV=1` / `BOSSAGENT_VITE_PORT`）。dev 下 Electron 同样 spawn Rust（与打包版同一条链路，只是渲染进程来源不同）；Ctrl+C 时 `taskkill /t /f` 结束 Electron 进程树，避免 Rust 成为孤儿 |
| `scripts/build-backend.mjs` | `cargo build --release` → `target/release/bossagent-backend.exe`（v0.17 实测 30.65 MB）。`npm run dist:dir` = build:sidecar → build:web → build:backend → `electron-builder --win --dir`（免安装目录 `release/win-unpacked/`，v0.17 实测 343.26 MB / 197 个文件，其中 Electron 运行时 `BossAgent.exe` 约 195 MB）；`dist:win` 同样三步后 `electron-builder --win nsis --x64`（NSIS 安装包，v0.17 实测约 112 MiB） |
| `scripts/build-sidecar.mjs`（M6 阶段 C） | 在仓库根的 `.venv-sidecar/`（已存在则复用；`BOSSAGENT_SIDECAR_PYTHON` 指定基础解释器，缺省 PATH 上的 `python`）里 `pip install -r crawler/requirements-build.txt`，再以 PyInstaller 按 `crawler/bossagent-worker.spec` 冻结成 one-dir（`crawler/dist/worker/` = `worker.exe` + `_internal/`）。随后对 `worker.exe` 强制执行三项检查，任一失败即构建失败：`--self-test` 输出 `self-test ok`；`--import-check` 输出 `import-check ok`（只真实导入 DrissionPage 并打印版本）；协议冒烟——以白名单环境启动（环境键名在 Windows 上不区分大小写地读取并规范化；缺 `SystemRoot` 或值为空即构建失败，`PATH` 精确设为 `%SystemRoot%\System32`，即没有本机 Python），发 `ping`，要求首条回复是 `done` 且带 `pong` / `worker_version`，关闭 stdin 后 10 s 内以 0 退出，stderr 含 `ready (python` 且不含 `preload failed`。v0.17 实测环境：Python 3.14.3 · PyInstaller 6.22.3 · DrissionPage 4.1.1.4（开发态 site-packages 为 4.1.1.2） |
| `scripts/make-icon.mjs` + `make-icon.test.mjs`（M6 阶段 C） | 零依赖生成应用图标：1536 px 画布上按归一化几何逐点采样（圆角渐变底 + 白色公文包；48 及以上用带锁扣的细节版，16 / 32 用对齐像素网格的紧凑版），盒式滤波降采样到 16 / 32 / 48 / 64 / 128 / 256；手写 PNG 编码与 ICO 封装（16–128 为 32 位 BMP 条目，256 为 PNG 条目），同样的输入总是产出同样的字节。生成物 `build/icon.ico` / `build/icon.png` 提交入库（`npm --prefix desktop run icon` 重新生成）；`node --test desktop/scripts/make-icon.test.mjs` |
| `package.json` 的 `build`（M6 阶段 C） | `appId com.bossagent.desktop`、`productName BossAgent`、asar、`electronLanguages` 只带 zh-CN / en-US、输出目录 `release/`。`files` 用通配符 `*.mjs` · `*.cjs` · `package.json`（排除 `*.test.mjs`）——`asar-files.test.mjs` 断言顶层的非测试模块全部在匹配范围内、且主进程模块的相对引用都落在随包文件里（`node --test desktop/asar-files.test.mjs`）。`extraResources` 六项：`web/dist → web`、后端 exe → `backend/bossagent-backend.exe`、`resources → resources`（不含 `*.test.mjs`）、`crawler/dist/worker → resources/crawler`（随包 sidecar；`to` 相对于 `<安装目录>/resources/`，所以它落在 `<资源目录>/crawler/`）、`crawler → crawler`（源码回退，不含 `__pycache__` / `dist` / `build`）、`build/icon.ico → app-icon.ico`。`win.icon = build/icon.ico`（写进 exe 与安装包）；NSIS：非一键安装、可改安装目录、按当前用户安装；**不配置代码签名** |

关闭序列（PRD §6.8、ADR-023、ADR-032）：先 `bossLogin.shutdown()` 关闭扫码窗口并停止对应任务，再 `POST /api/system/shutdown`（2.5 s 超时，主进程自带令牌头；审计 `app.stop.request` → 触发与 Ctrl+C 共用的关闭信号）→ Rust 自行有序退出（`shutdown::run` 的 `finish`，§5.1：停活动任务 → 补做岗位重评 → 停 Pi ≤ 5 s → 停 sidecar ≤ 3 s → 关闭已登记的 Chrome → 结束自有的 chromedriver（≤ 3 s，接管的外部进程不动，M4）→ 释放 PID 文件 → **然后**等 HTTP 服务器排空 ≤ 2 s → 审计 `app.stop` → 刷日志）→ 后端仍存活超过 12 s 才 `taskkill /pid <rust> /t /f`（兜底；M6 阶段 C 起由 8 s 改为 12 s——空闲时 Rust 的有序退出最长约 11 s：停 Pi ≤ 6 s · 停 sidecar ≤ 3 s · 等排空 ≤ 2 s）。**先停 Pi 再等排空**是 M6 阶段 C 修正的次序：Pi 连上 `/mcp` 后一直持有一条不结束的 SSE 流，旧次序「先等服务器、再停 Pi」在 Pi 在线时互相等待，后端从不自行退出，只能被 8 s 兜底 `taskkill`（§7.1、ADR-032）；修正后打包版后端在 Pi 挂着 `/mcp` 且两条 WebSocket 在线时 0.37 s 自行退出。**`POST /api/tasks/current/stop` 只停止当前任务（空闲时幂等 `200 {stopping:false, task:null}`），任何情况下不关闭应用**，不能用于退出——M0 曾把关闭挂在该端点，v0.6 起拆分。

M6 阶段 C 已落地组件：设置页「环境检测」表由 `components/settings/envRows.ts` 的 `envRows(report, t)` 生成，行序为 Node · Pi · 采集 sidecar · Python · Chrome · ChromeDriver（新增「采集 sidecar」行；`worker.kind === "exe"` 即随包时 Python 行显示「不需要（采集 sidecar 已随包）」并跳过检查，后端的 `all_ok` 同样在随包时不看 Python；脚本方式下仍显示本机 Python 的检测结果；找不到 sidecar 时该行标红并原样显示后端的安装指引）。i18n 新增 `settings.{envWorker, envWorkerBundled, envWorkerScript, envPythonNotNeeded}`（zh-CN / en 同步）。对话页与面试页本阶段没有界面改动；打包版的窗口与 exe 图标见 §5.3。

### 5.4 React 渲染进程

| 层 | 内容 |
|---|---|
| 页面 | `Chat`（默认）、`Jobs`、`Resume`、`Interviews`、`Settings`；`App.tsx` 切换，不引入路由库 |
| hooks | `useAgentStream`（WS 连接、`last_seq` 补偿、快照；连接按 `project_id` 重建，重建时重置流状态但保留 `connection` / `lastSeq`）、`useProjects`（列表 / 新建 / 切换 / 重命名 / 两步删除；快照 `project_id` 与本地不一致时自动重载——例如 Agent 经 MCP 创建了方向）、`useSettings`（附录 F 键、主题、语言）、`useTaskStream`（M1：`/ws/tasks` 全局任务流——快照优先、`latest_seq` 补偿、`events_complete=false` 时改读 `/api/tasks/current`、lagged → 重发快照去重）。岗位页与采集配置不用 hook：`jobs/jobsQuery.ts`（查询参数 ↔ 筛选表单）、`jobs/display.ts`（展示格式化）、`collection/configForm.ts`（表单 ↔ 配置补丁）是纯函数模块；M2 加入 `useProfile`（档案列表 + 三态计数，`stream.profileUpdated` 变化即重拉）；M4：`useAgentStream` 增加 `conversationUpdated`（按岗位记录 `conversation.update` 的流序号，驱动岗位抽屉重拉本地会话），`useTaskStream` 的状态增加 `breaker`（快照 + `breaker.tripped` / `breaker.reset` 合并出的熔断镜像）与 `activeAttempt`（快照 + `attempt.update`，在途时驱动监督横幅，终态保留为「最近一次」直到下次尝试或新连接的快照把它置空）。M5：`useAgentStream` 的状态增加 `interview`（每场面试记住最新流序号的 `interview.update`）；`useInterview`（挂载 / 切方向 / 切会话 / 补偿重载后以 `GET /api/interviews?status=active` 水合，之后吃流事件；只暴露绑定在**当前 Pi 会话**上的那场——晚于水合基线的事件以事件为准，不晚于基线的只保留「报告已生成」，`aborted` 不显示；`pickCurrentInterview` 是纯函数；M6：同一次水合还得出方向里全部 `active` 面试，把绑定在**别的 Pi 会话**上的那场（多场时取最近开始的一场）作为 `stale` 交给恢复横幅——`interviews/resume.ts` 的 `applyInterviewEvents` / `staleInterview` 是纯函数，没有当前 Pi 会话时不提示）；`useAgentStream` 另存单个 `dismissedInterviewId`，让已完成横幅的关闭状态跨页面重挂保留，方向重置时清空，新面试 id 不受旧关闭状态影响。M6（首启引导清单）：`useOnboarding`——挂载 / 切方向 / 补偿重载 / Pi 回到稳定态（保存 provider 后重启）/ 换模型时并行重取已选模型（`GET /api/agent/models`）、当前方向简历（`GET /api/resumes`）与环境检测缓存里的 ChromeDriver（`GET /api/env`），登录态直接用 `useTaskStream` 的实时视图；判定是纯函数 `onboarding/steps.ts`（资料未到的步骤为 `unknown`，只有明确未完成的必做步骤才让清单显示，「不再提示」按方向记在 `localStorage`）；确认票据的逻辑一直在 `Chat` 页内（经 `api.confirmations`） |
| API | `api.ts` 的 `request<T>()`，`API_BASE = ''`（**同源**：打包版页面由 Rust 托管，dev 经 Vite 代理，二者对渲染进程等价）；无令牌逻辑（主进程注入）；WebSocket 为 `ws://${location.host}/ws/agent`（打包同源，dev 由 Vite 代理）；Rust 以 `BOSSAGENT_DEV=1` 把 Vite 的 `http://localhost:<vitePort>` 加入 Origin 白名单；**不使用查询参数 ticket**（令牌不进 URL） |
| 富内容 | `react-markdown` + `remark-gfm`；工具卡片 / 确认卡片 / 平台写卡片为独立组件（后两者共用 `confirmationUi.tsx` 的票据状态徽标与倒计时）；M4 加入平台写横幅（熔断 + 在途尝试）与设置页的待核对列表；M5 加入对话页的面试横幅、模拟面试配置弹窗与面试页的报告视图（总分 + 内联 SVG 雷达图）；M6 确认卡片的内容由纯函数 `chat/confirmationPreview.ts` 整理（§8.5 M6 卡片规则），`MessageList` 渲染时折叠自动重试的错误消息（`chat/retryFolding.ts`，§9.3），对话页另有连接 / 模型失败横幅、面试恢复横幅（`interviews/ResumeBanner.tsx`，F-08-07）与首启引导清单（`onboarding/OnboardingChecklist.tsx`，PRD §2.4 场景 0） |
| i18n | `i18next` + `react-i18next`，`zh-CN.json` / `en.json`（复数键 `_one` / `_other`）；中文为主 |

M0 已落地组件：`PageHeader`（`app-drag` 可拖拽标题栏）、`StatusBadge`、`ProjectSwitcher`（侧栏方向下拉：切换 / 行内重命名 / 两步删除 / 行内新建）、`SessionList`、`MessageList` / `MarkdownView` / `ToolCard` / `ConfirmationCard` / `ChatInput`、`ModelForm`（provider 表单 → `PUT /api/agent/providers/:id` → 轮询 `GET /api/agent/state` 直至非 `spawning / switching / stopping` → 刷新模型列表 → `PUT /api/agent/model`）；页面 `Chat`（默认）· `Settings`（模型 · Pi 与环境 · 外观 · 桌面 · 诊断 · 审计）· `Jobs` / `Resume` / `Interviews` 占位。类型约束：`PiAgentEvent` 保持**严格联合**（不加 `{type: string; …}` 兜底成员，否则 TS 无法按 `type` 收窄）；Pi 事件字段一律容错读取。

M1 已落地组件：`TaskPanel`（任务面板：当前任务状态、进度、日志滚动、停止；经 `useTaskStream`）、`LoginDialog`（桌面端默认经窄桥接启动应用内扫码，保留原 REST 外部 Chrome 备用按钮；浏览器开发环境只显示外部 Chrome 路径）、`CollectionConfigForm`（采集配置：关键词 / 城市 / 筛选 / 上限 / 最低薪资 / 黑名单 → `PUT /api/projects/:id/config`）、`Modal`、`JobDrawer`（岗位详情抽屉：JD、粗评分与理由、门槛）；`Jobs` 页由占位改为岗位库（筛选条 + 列表 + 抽屉）；`Settings` 新增「BOSS」段（登录状态、账号、Cookie 到期时间与是否在内存、浏览器实例、重新登录、`cdp.port`），「Pi 与环境」段新增 Chrome 行。

M2 已落地组件：`Resume` 页由占位改为简历与档案页——`ResumeUploader`（拖拽 / 点选，扩展名与 10 MB 前置校验，multipart 上传）、版本历史（F-03-05：版本 · 格式 · 字符数 · 时间 · 查看原文 · 需 OCR 标记）、「开始解析」「生成求职画像」「手动新增」入口、画像摘要卡（`GET /api/profile/summary`）、`ProfileItemList`（待确认 / 已确认 / 已拒绝三个 Tab + 类型筛选 + 多选合并 +「全部确认」二次确认）、`ProfileItemCard`、`ProfileItemModal`（新增 / 编辑 / 合并 / 拆分表单）、`ResumeTextDrawer`（简历原文，按 `source_ref.start/end` 高亮来源片段）；`jobs/candidates.ts`（与 Rust 一致的可达状态表与文案 key）、`profile/{autoParse,batch,display,upload}.ts`（纯函数：自动发送判定、批量操作、展示格式、上传校验）；`JobDrawer` 新增候选区（「加入候选」/ 可达状态下拉 / 备注 /「移出候选」）与「Agent 评估」区（结论 / 理由 / 已覆盖 `[P-n]` / 待确认 / 缺口 / 风险 / 时间 · 模型）；`agent/{ready,profileRefs,toolSummary}.ts`（Pi 就绪判定从 `Chat` 抽出、`[P-n]` → `bossagent:profile/<id>` 改写、新工具的卡片摘要）；`Jobs` 页「分析新增」预填入口与「岗位已重新评分」提示；`MarkdownView` 只对 `bossagent:profile/` 放行应用内链接（其余 scheme 仍由 react-markdown 默认规则过滤），`MessageList` / `JobDrawer` 里的 `[P-n]` 可点击并切到档案页（目标项置顶显示；若该项已被合并 / 拆分或删除则提示）；点击简历来源档案卡片上的原文引用才打开原文抽屉并高亮 `source_ref` 对应片段。自动解析：上传成功且 Pi `ready`、WS 已连接、仍在上传时的方向时，`App` 自动发送 `/skill:resume-match`（每次上传只尝试一次）；未就绪、已切方向、连接断开或服务端 `disposition` 非 `started` / `queued` 时保留待解析状态并显示「开始解析」按钮（`profile/autoParse.ts`）。

M3 已落地组件：`Resume` 页改为「档案 / 建议审阅 / 定制简历」三个标签，标签与选中目标提升到 `App` 级（`resumeTab`、`reviewJobId`、`tailoredResumeId`、`focusItemId`），抽屉、聊天、工具卡片都能深链——`ReviewPanel`（左栏有草案的岗位列表 `GET /api/suggestions`，右栏 JD 拆解 + 建议卡片；接受 / 拒绝 / 编辑先记在本地，「保存审阅决定」整单 `PUT`，409 即重读并作废本地改动；「重新绑定」与「我确认这段经历属实」先把本地改动保存掉再即时写入；「继续：让 Agent 生成定制简历」直接发送 `tailor-resume` 流程 B 的提示，不经固定条）、`SuggestionCard`（`S<n>` · 类型 · 风险 · 决定 · 对应 JD 原文 · 绑定 `[P-n]`，能否接受由 `resumes/suggestions.ts` 的 `approveBlocker` 判断，与服务端规则一致）、`TailoredPanel` + `TailoredEditor` + `EvidenceBadge`（左栏内容块增删 / 排序 / 选类型 / 改文本 / 绑定已确认档案项，右栏与服务端渲染规则一致的 Markdown 预览；修改建议来源块的文本会自动转成档案绑定块；保存 = `PUT /api/tailored/:id`，409 重读并作废本地改动，422 按 `details.block_id` 高亮；「打开文件位置」走桌面桥接 `openPath`，非桌面环境不显示；「回到岗位」「查看建议」深链到岗位抽屉 / 建议审阅）；纯逻辑 `resumes/{suggestions,tailored}.ts`（请求体、可接受性、客户端预检、预览渲染）与 `chat/pinned.ts`（岗位行 `[岗位 #id] 公司 · 职位 · 城市 · 薪资` 的拼装 / 拆分、404 判定）。`Chat` 页在输入框上方显示固定条（可移除），发送时在消息末尾追加岗位引用行并传 `pinned_job_id`，404 时提示并取消固定；`MessageList` 把引用行拆成气泡下方的小标签，并支持 `focusToolCallId` 滚动高亮工具卡片。`JobDrawer` 新增 Agent 入口（「与 Agent 讨论」/「生成定制简历」固定岗位并切到对话页，后者预填 `tailor-resume` 命令；「建议审阅」）与「定制简历」小节（`related.resumes`）；岗位页选中的岗位提升到 `App`（`selectedJobId`），供编辑器「回到岗位」。`ToolCard` 新增 `data-tool-call-id` 锚点与「去审阅」「打开定制简历」按钮，`agent/toolSummary.ts` 覆盖 5 个新工具；`ToolEnvelope` 的两阶段预览字段改按 §9.4 读顶层（修复 M2 遗留的从 `details` 读取）。对话来源档案项：「我确认这段经历属实」经 `ProfileItemModal` 带预填的 create 模式建档（`source=conversation` + `source_ref{pi_session_id, message_id}`）→ 确认 → 用新档案项 rebind → 可接受；`ProfileItemCard` 对对话来源的项显示「查看来源消息」（`App` 按 `pi_session_id` 切换会话，8 秒内定位不到工具卡片即撤回并提示）。Agent 保存草案 / 定制简历成功（只跟踪实时看到的运行）：在聊天页自动切到对应标签，其他页只提示。新增 `i18n/locales.test.ts` 保证 zh-CN / en 键集合与占位符一致。

M4 已落地组件：`JobDrawer` 新增「与 HR 沟通」小节 `ConversationSection`——该岗位的本地脱敏会话（HR 姓名 · 职位、是否已打招呼、换微信状态、消息列表带时间 / 方向 / 外发消息的送达状态、「刷新对话」= `POST /api/jobs/:id/conversation/sync`）、通道下拉（默认 = 不传 `channel`，由服务端按动作取缺省：招呼 / 换微信 page、消息 mqtt；也可指定 page / mqtt）、「发送默认招呼」（已打过招呼时禁用）、「换微信」（已交换时禁用；该动作只有页面通道）与「让 Agent 起草」（固定岗位并切到对话页，预填「起草一条只问一个具体问题的消息」）。界面发起的平台写一律经 REST 预览出票并登记为**界面票据**（`App` 级 `uiWriteTickets`：票据 id → `{action, jobId, channel, text?}`），随即切到对话页；预览阶段就判定「已打招呼 / 已交换 / 已发送」时不出票，只提示并重拉本地会话。`ConfirmationCard` 对三个平台写动作（`send_greeting` / `send_message` / `exchange_wechat`）改为渲染 `PlatformWriteCard`：目标（公司 · 职位）· 通道 · `boss_job_id` 对齐徽标 ·「这将真实发送到 BOSS」· 完整原文（只有 `send_message` 可编辑，「编辑并重新预览」= 用新文本 REST 再预览，服务端把旧票据置为 `rejected(superseded)`，新票据按界面路径执行；重新预览直接得出结论时作废旧票并只报结论）· 批准 / 拒绝 / 重试 · 页面通道的「在浏览器中查看」（`POST /api/browser/focus`，切换期间其余按钮禁用）。界面票据批准后由 `Chat` 直接调 REST `execute`（重传与预览一致的参数，ADR-015），结论交给顶部横幅；Agent 起票的仍 `notifyApproved` 让 Agent 重放；拒绝界面票据后不通知 Agent。`PlatformWriteBanners`（`App` 级，所有页面可见）依次显示：① 熔断横幅（scope · 原因 · 时间 +「去设置」）② 在途尝试「正在执行：公司 · 职位」（页面通道带「在浏览器中查看」）③ 最近一次界面执行的结论（`unverified` 附「请在 BOSS App 中确认，系统不会自动重发」与「去待核对」）。`Settings` 页新增 `BreakerPanel`（两个 scope 的状态与「解除熔断」= `POST /api/settings/breaker/reset`）、`AttemptReviewList`（`GET /api/attempts?status=needs_manual_review` → 每条补录「已发送」/「未发送」）与 `PageProbePanel`（仅 `import.meta.env.DEV` 渲染的只读页面探针：选岗位与流程 → `POST /api/dev/page-probe` → 可复制的诊断 JSON）。纯逻辑 `messaging/write.ts`（动作 / 通道判定、缺省通道、票据 → 执行参数、与后端规则一致的 `validateOutgoing`（只用于即时反馈）、`writeErrorText`）与 `dev/probe.ts`（探针请求体与报告摘要）；`agent/toolSummary.ts` 覆盖 5 个新工具；i18n 新增键组 `conversation.*` / `write.*` / `breaker.*` / `attempts.*` / `probe.*` / `env.chromedriver.*`（zh-CN / en 同步，`locales.test.ts` 保证一致）。

M5 已落地组件：`Interviews` 页由占位改为面试页（历史列表 + 状态筛选 → 详情：岗位 · 模式 · 难度 · 题量 · 状态 · 进度 · 用时、评估维度、按题号分组的问答记录——题号 0 的开场与总评单独成组、`InterviewReport`（总分、维度表、`RadarChart`（内联 SVG，五圈网格，不引入图表库）、逐题点评（亮点 / 不足 / 参考要点，证据按来源显示为回答原文 `[P-n]` 待确认，`[P-n]` 可点击切到档案页定位）、JD 缺口表、改进建议、简历建议）；`aborted` 显示「已中止」且没有报告区；操作有「放弃」（仅 `active`）、「重新面试」（配置弹窗 → 对话页）、「转入简历建议」（已完成且报告含建议 → 对话页并固定岗位）、「回到岗位」「报告位置」（桌面桥接 `openPath`））。对话页 `InterviewBanner`（`interviews/` 目录下）：当前 Pi 会话有 `active` 面试时显示岗位 · 模式 · 第 n/N 题 · 已用时，给出提示 / 下一题 / 跳过 / 结束面试（REST `/action`）与放弃（REST `/abort`）；Pi 未就绪 / 正在回复、还没出题、或「提交面试报告」票据待批准时按钮禁用（`interviews/progress.ts` 的 `actionDisabledReason`，与服务端 409 规则一致）；面试完成后变成「报告已生成 → 查看报告」（切到面试页并定位），可关闭。`InterviewConfigModal`（模式 / 难度 / 题量 / 是否基于简历追问，默认技术面 · 自适应 · 8 题 · 基于简历）由 `JobDrawer` 的「模拟面试」与面试页的「重新面试」打开：只把 `/skill:mock-interview …` 提示词**预填**到对话输入框并固定岗位，由用户发送。`JobDrawer` 另加「模拟面试记录」（`related.interviews`，至多 20 条）。纯逻辑 `interviews/{config,progress,report}.ts`（配置选项与提示词、进度与按钮可用性、报告分组 / 维度行 / 标签）；`App` 级 `interviewsFocusId` + `openInterview(id)` 供横幅与抽屉深链；`PlaceholderPage.tsx` 与「即将上线」文案随之删除；`agent/toolSummary.ts` 覆盖 4 个新工具；i18n 新增键组 `interviews.*`。

M6 阶段 A 已落地组件：`Settings` 页新增「沟通与浏览器」分区——`NumberSettingField`（受控数字输入 + 保存，范围与后端一致：最小发送间隔 30–3600 秒、每日新招呼上限 1–50、Chrome 调试端口与 ChromeDriver 调试端口 1024–65535）与 ChromeDriver 路径输入，注明「按 BOSS 账号共享，对所有求职方向生效」，保存经 `settings.tryUpdate(patch)` 原地显示后端错误，改了 `chromedriver.*` 就 `env.recheck()`；「登录状态」改为分方向表格 `LoginStateTable`（表上方说明各方向共用同一个 BOSS 账号并列出绑定账号；每个方向一行：状态 · Cookie 到期 · 建议刷新时间 · Chrome 实例 + 该方向的「登录」，复用 `LoginDialog`；当前方向用 `/ws/tasks` 快照里的实时登录态，其余方向并行经 `GET /api/login-state` 查询）；「审计日志」由 `AuditLogViewer` 取代原 `AuditTable`（方向 / 动作前缀 / 结果三个筛选，「加载更早」键集翻页，每条 `<details>` 展开 detail；自动刷新信号是排序后的票据 `id:status` 版本而非 map 大小，请求代际保证只有最新响应可提交 items / error / loading，筛选变化与卸载使旧请求失效）；`BreakerPanel` 并列 `send` 与 `page_write` 两个 scope 的开 / 闭状态、触发时间、按原因词汇本地化的说明与影响，「解除」先经 `window.confirm` 二次确认；「数据与备份」区新增数据目录路径展示（`GET /api/workspace/paths`）、「打开数据目录」（桌面桥接 `openPath`，非桌面环境不显示）、备份提示与「导出诊断包」（`fetch` → Blob → `<a download>`，文件名取自 `Content-Disposition`，桌面端由主进程弹「另存为」）；「模型」表单加「从我的 Pi 配置导入」入口，`PiImportDialog` 两步完成（预览勾选 → 确认导入）：列出候选 provider 的凭据类型、打码后的 Key、模型数、是否已存在与不可导入原因，只显示打码值。纯逻辑 `components/settings/{settingInputs, loginRows, auditView, piImport}.ts`（数字设置草稿与补丁、登录态合并、审计行的分组 / 文案键 / 色调 / 摘要、导入的默认勾选与计数）、`messaging/write.ts` 的熔断原因词汇（`verify_page` · `page_identity_mismatch` · `account_mismatch` · `publish_rejected:<code>`，未知原因回退显示原文）与 `util.ts` 的 `attachmentFilename` / `localFileStamp`；`api.ts` 新增 `workspace.paths` · `diagnostics.download` · `agent.importPreview` / `importApply` 与读 `Content-Disposition` 的 `downloadAttachment`；i18n 新增 `settings.{sectionMessaging, messagingScopeNote, minIntervalS, dailyGreetings, chromedriverPath, chromedriverPort, …}` · `settings.login.*` · `settings.{sectionData, exportDiagnostics, dataLocations, path*, backupHint}` · `settings.import.*` · 顶层 `audit.*`（`action.*` / `group.*` 文案表）与 `breaker.{trippedAt, reasonKind.*, effect.*, resetConfirm}`（zh-CN / en 同步，`locales.test.ts` 保证一致）。

M6 阶段 B 已落地组件：**确认卡片**——通用 `ConfirmationCard` 改为渲染纯函数 `chat/confirmationPreview.ts` 的整理结果（`summarizeTicket`：本地化摘要 · 目标行 · 关键字段 · 逐项列表 · 其余原始参数，规则见 §8.5 M6 卡片规则；`ticketPhase` 由 `expires_at` 派生票据阶段）：岗位行可点击（`onOpenJob` → `App` 的 `backToJob`，切到岗位页并打开抽屉），`approved` 显示「已批准，等待 Agent 执行…」，过期显示「已过期…」，用户拒绝的显示一句说明而不是原因码，其余拒绝原因原样显示；`PlatformWriteCard` 共用同一阶段判定并加「查看岗位」；`App` 侧栏「对话」在不在对话页时显示待确认数量徽标（`pendingConfirmationCount`，有待确认票据时每 30 秒重算）。**自动重试与失败横幅**——`useAgentStream` 的状态增加 `retry`（`auto_retry_start` 置，`auto_retry_end` / `agent_settled` 清），`PiAgentEvent` 补 `agent_end.willRetry` / `auto_retry_start` / `auto_retry_end`（仍是严格联合）；`MessageList` 渲染 `foldRetries(stream.messages)` 的结果（§9.3），`retry` 非空时在末尾显示「自动重试中（第 n/max 次）」与错误原文；`Chat` 在 `no_model` 横幅下方渲染连接 / 模型失败横幅（`deriveFailure` 成立时：分类标题与建议、错误原文、「重新发送上一条」「检查模型配置」与关闭）；重发使用 `resendablePrompt` 保存的原完整文本与原 `pinned_job_id`，直接调 `api.agent.prompt`，不经过会套用当前固定岗位的普通 `send()`，原岗位 404 只如实提示、不解除另一个当前固定岗位。纯逻辑 `chat/{confirmationPreview,retryFolding,connectionBanner}.ts`；i18n 新增 `chat.card.*` · `common.{yes,no,listSep}` · `write.card.openJob` · `message.{retried,retryFailed,autoRetrying}` · `chat.{resendLast,checkModel,failure*Title,failure*Hint}`（zh-CN / en 同步）。**面试中断恢复**（F-08-07 / AC-08-6）——`Chat` 用 `useInterview` 的 `stale`（绑定在别的 Pi 会话上的 `active` 面试）在 `InterviewBanner` 之上渲染 `ResumeBanner`：岗位 · 第 n/N 题 · 已答 · 开始时间；`ResumeBanner` 自己读一次 `GET /api/sessions`，区分「会话还在」（「回到面试」+「放弃这场面试」）与「会话已不存在」（只能放弃，说明问答保留、不出报告）。「回到面试」调用 `App` 级 `resumeInterview`：按 `pi_session_id` 在会话索引里找到目标（`sessionForInterview`）→ 不是当前会话才 `POST /api/sessions/:id/switch` → 切到对话页；会话不存在或切换失败只提示、返回 `false`。`Interviews` 页在面试绑定别的会话时给列表条目和详情头加「在别的会话中」标签，进行中的详情头多一个「回到面试」。Agent 正在回复 / 切换会话（切会话会先打断正在生成的回复）或 Pi 未运行时按钮禁用并以 title 说明原因（`resumeDisabledReason`；`no_model` 允许）。两处入口都**只切会话**：不重新绑定面试、不向 Agent 发指令，放弃走现有的 REST `/abort`。纯逻辑 `interviews/resume.ts`（`applyInterviewEvents` · `staleInterview` · `sessionForInterview` · `resumeDisabledReason`）；i18n 新增 `interviews.resume.*` 与 `interviews.page.{inOtherSession,resumeHint}`，`interviews.page.activeNote` 改为指向「回到面试」（zh-CN / en 同步）。**会话未读数**（PRD F-06 · F-10-01）——`useConversationUnread`（挂载 / 切方向 / 任一 `conversation.update` / 补偿重载 / 会话相关工具调用结束后 `GET /api/conversations/unread`）给出岗位 id → 未读条数：岗位列表行显示「HR 新消息 ×N」徽标，抽屉「与 HR 沟通」标题旁同样显示；小节经 REST 读到详情（含「刷新对话」）即清零并通知列表（`markRead`：乐观清掉该岗位并立刻重取，防止更早发出的快照把未读带回来；同一快照里其它岗位的变化由重取补回）。纯逻辑 `conversations/unread.ts`（`applyUnreadSnapshot` · `clearUnread` · `unreadCount` · `conversationRunsKey`）；i18n 新增 `jobs.{unreadBadge,unreadHint}`（zh-CN / en 同步）。**首启 / 安装引导清单**（PRD §2.4 场景 0 · F-09-01）——`Chat` 在 `Header` 之下、所有横幅之上渲染 `OnboardingChecklist`（`onboarding/` 目录下）：有方向、该方向没点过「不再提示」、且有明确未完成的必做步骤时显示「开始使用 · 还差 N 步」，固定顺序列出 创建求职方向 · 选择模型 · 登录 BOSS 直聘 · 上传简历 · 安装 ChromeDriver（带「可选」标签）；已完成的打勾并划线，资料未到的显示「检查中…」，下一步（第一个未完成的必做步骤）用强调色并带一句说明与主按钮，其余未完成步骤给次级按钮——模型 / ChromeDriver → 设置页（模型表单在最上方），登录 → `LoginDialog`（`tasks.loginState`），简历 → 简历页「档案」标签（`App` 级 `openProfile`）。判定全部在纯函数 `onboarding/steps.ts`（`deriveSteps` · `onboardingDone` · `hasPendingWork` · `nextStep` · `remainingCount` · `onboardingDismissKey` / `isOnboardingDismissed` / `dismissOnboarding`）：已选模型以 `GET /api/agent/models` 的 `current` 为准，登录态以 `/ws/tasks` 快照的 `can_collect` 为准（别的方向的登录态视为未到达），简历以当前方向简历列表是否非空为准，ChromeDriver 与环境检测的 `all_ok` 同一规则（找到且没有指引才算完成，指引原文作为该步说明带回）；资料未到 = `unknown`，既不算完成也不提示。取数在 `useOnboarding`（见 hooks 行）。清单可见且「选择模型」未完成时 `Chat` 不再显示 `no_model` 横幅（清单已说明同一件事），其余情况横幅照常。清单不写任何业务数据。i18n 新增顶层 `onboarding.*`（zh-CN / en 同步）。

### 5.5 Pi 扩展 `bossagent.ts`

随包以 `-e` 加载，职责严格限定（见 §9.8）：

| 钩子 / API | 用途 |
|---|---|
| `resources_discover` | 返回 `{skillPaths:[<资源目录>/skills/*]}`，无需复制到工作区 |
| `before_agent_start`（M1） | 把随包 `<资源目录>/skills/*/SKILL.md` 原文内联进系统提示的自定义段 `bossagent_skills`（目录为空则删除该段）。原因见 §5.7：Pi 1.6 只在启用 `read` / `bash` 时才自己把技能放进系统提示，而 BossAgent 只给模型 MCP 工具；`resources_discover` 仍照常贡献 `skillPaths`。内联的是磁盘上的当前内容，每次会话开始时读取 |
| `pi.registerCommand("bossagent:health", {description, handler})` | handler **返回 void**（Pi 1.6 扩展 API），以 `pi.appendEntry("bossagent.health", {tools: pi.getActiveTools(), model, piVersion})` 写入自定义条目；`prompt "/bossagent:health"` 的响应 `disposition:"handled"` 由 **Pi 自身判定**（扩展命令不启动模型回合），不是 handler 的返回值（附录 A）。`getActiveTools()` 返回当前激活工具名（`getAllTools()` 含未激活工具，不可用）；Rust 从 `entry_appended` 读取并在快照 / 设置页显示工具数 `health_tools`（Pi `get_state` 不返回工具列表） |
| `message_end`（M5） | 只看 assistant 消息，且跳过 `stopReason` 为 `aborted` / `error` 的；取消息文本交给同目录的 `interview-turn.mjs`（纯 ESM、零依赖，Node 测试与 mock Pi 直接导入同一个文件）解析可见标记（ADR-006 / ADR-030），有标记才 `pi.appendEntry("bossagent.interview_turn", {version: 1, text, segments: [{kind, text, question_no?}]})`。扩展不知道当前有没有 `active` 面试——那由 Rust 落库时判定 |
| 不处理 `project_trust` | 见 ADR-004 |

### 5.6 Python sidecar `worker.py`

| 组件 | 职责 |
|---|---|
| 主循环 | 从 stdin 逐行读 JSON；按 `type` 分发；所有输出为 stdout 单行 JSON；自身日志走 stderr 与 `log` 事件。不是合法 JSON 或缺 `type` → `error(PARSE_ERROR)` |
| 线程模型（M1） | `login` / `collect` / `process_partial` 都在**单个 daemon 工作线程**执行（`_start_job` → `_run_job`），主线程始终可读命令；同一时间只允许一个浏览器任务，重复下发 → `error(INTERNAL, "busy：…")`。`emit()` 在同一把锁内递增 `seq` 并写出，跨线程 `seq` 严格递增。工作线程先释放名额再发终态，Rust 收到 `done` / `error` 后可立即下发下一任务。真实模式由主线程在进入 stdin 循环前预导入 DrissionPage，避免 Windows 下工作线程首次导入 NumPy/OpenBLAS 等原生依赖时卡死；导入失败只写 stderr，`ping` 与 `--self-test` 不依赖它 |
| `handle_login` | `boss_crawler.py`：无 Cookie 的外部模式附着 / 拉起可见 Chrome，发 `login_state{state:"pending", pid}`，打开官方登录页，每 3 s 探针一次，直到成功 / 停止 / 10 分钟；应用内模式收到可选 `cookies[] + headless:true` 时，严格复核名称 / 域 / 值，附着现有实例或新起临时 headless Chrome，注入后只探针一次并重新导出，不打开登录页、不进入扫码轮询。两种模式成功均为 `login_state{ok, cookie_expires_at}` → `cookies{items}`（仅 `wt2` / `__zp_stoken__` / `bst`，可带 `path` / `secure` / `http_only`）→ `done`；失败仍报 `COOKIE_EXPIRED` / `VERIFY_PAGE`，不绕过验证 |
| `handle_collect` | `boss_crawler.py`（BossFlow `BossCrawler` 移植）：先探针登录态（失败 → `COOKIE_EXPIRED`）并导出 `cookies`；关键词 × 城市随机顺序；每组合开始发 `log{keyword, city}` + `progress`，每屏结束发 `progress`；详情每 25 条一批，补全后以 ≤ 20 条的 `jobs_batch` 发出（组合结束或达到 `max_jobs` 后补完已发现岗位即结束）；已入库岗位（`existing_job_ids`）不取详情、只回传列表字段；清洗后 JD 不足 100 字的新岗位不发出，记入快照 `pending_details`；任务结束时仍有未发出或待补的岗位 → 写 `crawl_partial.json` 并在 `done` 带 `partial_file`（正常完成与被停止同理，是否停止由 `stats.stopped` 表达）；失败前也先把已补全的岗位发出，Rust 照常入库 |
| `handle_stop` | 主线程内联处理，永不等工作线程：`id` 省略或等于活动任务 id → 置停止标志 + `backend.request_stop()`，由任务自己的 `done{stopped:true}` 应答；带其他 `id` → 直接回 `done{id, data:{stopped:true}}`。停止检查点：关键词 / 城市组合之间、滚动屏之间、详情批次之间与详情页之间；正在等待的 `page.get` / `listen.wait` 结束后才到下一个检查点（§16） |
| `handle_process_partial`（M1，P1） | 在工作线程执行（与 `collect` 同一互斥）：读取 Rust 指定的快照（读不出 / 结构不对 → `PARSE_ERROR`），先把其中详情完整的岗位回传（后面的登录态检查失败也不影响它们入库）；没有待补 → `done`（不带 `partial_file`）；有待补但命令未带 `chrome_profile` / `port` → `PARSE_ERROR`；否则复用 / 附着 Chrome、探针登录态（失败 → `COOKIE_EXPIRED` / `VERIFY_PAGE`）后逐条打开详情页补 `pending_details`。全部处理完 → `done` 不带 `partial_file`（Rust 删除快照），被停止或仍有待补 → 重写快照并带 `partial_file`（Rust 保留）。sidecar 从不删除快照 |
| `handle_ocr`（P1） | PyMuPDF 渲染 200 DPI → RapidOCR → `ocr_result` 事件（M3+；当前回 `error(INTERNAL)`） |
| `--self-test` | 用 `FakeBackend` + `FakePage` 跑真实的主循环 / `collect` 循环 / 停止剧本，并回放 `golden/`；不导入 DrissionPage、不碰浏览器（`sidecar_contract.rs` 在 CI 调用） |
| `--import-check`（M6 阶段 C） | 只真实导入 DrissionPage 并打印 `import-check ok: DrissionPage <版本>` 后退出（失败打印 `import-check failed: …` 并以 1 退出），不读 stdin、不碰浏览器。自检刻意不导入 DrissionPage，覆盖不到冻结产物里的这条路径，所以 `build-sidecar.mjs` 对 `worker.exe` 强制执行 |
| 相对 BossFlow 的改造 | 输出项显式包含 `boss_job_id` 与 `encrypt_job_id`；`_build_options` 去掉随机 UA 与窗口随机化，固定 1440×900、`--lang=zh-CN`，保留 `--disable-blink-features=AutomationControlled` 与 `excludeSwitches=["enable-automation"]`（ADR-012）；登录由 8 次 × 3 s 预检改为长轮询至 10 分钟租约（§7.5、§9.6）；sidecar 不自行探测 CDP 端口归属——DrissionPage 对已监听端口自动接管，端口由 Rust 预检后下发（§4.4 规则 4）；sidecar 不关闭 Chrome |

### 5.7 Skills 与资源目录

```text
<资源目录>/                       # 开发期 = 仓库 resources/；打包后 = extraResources；随包 sidecar 也在这里（M6 阶段 C：先找 crawler/worker.exe，再回退 ../crawler/worker.py）
  skills/
    job-search/SKILL.md
    resume-match/SKILL.md
    tailor-resume/SKILL.md
    mock-interview/SKILL.md
    hr-communication/SKILL.md
  pi-extensions/bossagent.ts    # 加载时相对导入同目录的 interview-turn.mjs（M5）
  web/                            # 渲染进程构建产物
  crawler/                        # M6 阶段 C 起为 PyInstaller one-dir（worker.exe + _internal/（含 golden/），ADR-032）；源码 worker.py + 本机 Python 是开发期与回退方式（ADR-023）
```

M1 随包只有 `job-search`；M2 起随包 `job-search` 与 `resume-match`（流程 A 解析简历档案 / B 生成求职画像 / C 岗位匹配分析）；M3 起加 `tailor-resume`（流程 A 生成建议草案 / B 生成定制简历，两条流程之间必须停下等用户审阅）；M4 起加 `hr-communication`（流程前的准备：读岗位与对话；流程 A 发送默认招呼 / B 起草并发送单条消息 / C 交换微信——每一步平台写单独预览确认、展示全文、如实回报核验结果，`unverified` 不说成已送达，不自行换通道）；M5 起加 `mock-interview`（读 JD 与已确认档案 → 给出方案并 `create_interview` → 逐题问答，每条消息以可见标记开头、一条只问一题 → 用户同意结束后 `get_interview` 重读、生成报告并 `finish_interview`；对 `[BossAgent 面试：…]` 系统提示按标记回话），五个技能齐全。`resume-match` 末尾指向 `tailor-resume`。Skill 内容见 PRD §4.3；Skill ↔ 工具 ↔ 确认的对应关系见附录 E。

**技能如何进入模型上下文**（M1 实测 Pi 1.6 行为）：Pi 自己只在启用了 `read` 或 `bash` 工具时才把发现的技能写入系统提示（它假定模型能自行读取 SKILL.md），而 BossAgent 以 `--tools "mcp__bossagent__*"` 只给模型 MCP 工具——此时 `resources_discover` 注入的 `skillPaths` 被发现却不展示。因此扩展在 `before_agent_start` 把随包 `<资源目录>/skills/*/SKILL.md` 原文内联进系统提示的自定义段 `bossagent_skills`（§5.5、§9.8），对模型等价于 Pi 原生展示。加载规则沿用 Pi：front-matter 的 `name` 等于目录名且匹配 `^[a-z0-9-]+$`、`description` 单行非空。`tests/skills.rs` 校验每个技能「使用的工具」段里的工具都在真实 `/mcp` 目录中、确认口径与工具注解 / schema 一致，且扩展仍含内联钩子。

**加载范围与残余**：Pi 以 `PI_CODING_AGENT_DIR` 指向自管目录后，用户 `~/.pi/agent/` 下的 `extensions` / `skills` / `AGENTS.md` / `settings.json` 不再被加载（ADR-021 的隔离收益）。`AGENTS.md` 由 Pi 从 agent 目录、cwd 及其父目录加载且**不受项目信任影响**，因此方向工作区根的 `AGENTS.md` 即模板，其父目录（`projects/`、`<HOME>`）不得放置 `AGENTS.md`（`workspace` 模块创建方向时校验）。残余：Pi 默认仍会发现用户全局 `~/.agents/skills/`（Agent Skills 规范的用户目录），BossAgent 无法在不改 Pi 行为的前提下屏蔽，列为已知残余风险（§11.1、§16）。

### 5.8 代码仓库结构

```text
BossAgent/
  docs/                 PRD.md · ARCHITECTURE.md · spikes/MQTT-SPIKE.md
  backend/              Rust 单 crate bossagent-backend：Cargo.toml · src/{main.rs, lib.rs, config.rs, error.rs, state.rs, bus.rs, audit.rs, workspace.rs, env_detect.rs, pid_file.rs, process.rs, util.rs, test_support.rs} · src/conversations.rs（M4）· src/{diagnostics, shutdown, zip_store}.rs（M6；`shutdown` 为阶段 C）
                        src/api/{mod, auth, ws}.rs · src/api/rest/{mod, health, env, projects, confirmations, agent, sessions, settings, audit, system, tasks, jobs, resumes, profile, candidates, suggestions, tailored}.rs · src/api/rest/{conversations, messaging, attempts, browser, dev}.rs（M4）· src/api/rest/interviews.rs（M5）· src/api/rest/diagnostics.rs（M6）
                        src/mcp/{mod, context, confirm, envelope}.rs · src/mcp/tools/{mod, projects, collection, jobs, resumes, profile, candidates, messaging}.rs · src/mcp/tools/interviews.rs（M5）· src/mcp/preview_contract.rs（M6 阶段 B：通用写工具预览形状的契约表）
                        src/agent/{locate, pi_proc, rpc_client, events, session_store, models, manager, config_import}.rs（`config_import` 为 M6）
                        src/jobs/{mod, config, normalize, query, candidates, assessment}.rs · src/scoring/{mod, coarse}.rs · src/zhipin/{mod, http, user, cookies, cities, filters}.rs · src/zhipin/{protocol, ws, mqtt, history, mask, throttle, breaker}.rs（M4）
                        src/profile/{mod, items, summary, rescore}.rs · src/resumes/{mod, parser, service, suggestions, tailored}.rs · src/evidence/mod.rs（M3）
                        src/tasks/{sidecar, queue, events, logs, service, login, collection}.rs · src/browser_lock.rs · src/browser/{mod, instance, cdp}.rs · src/browser/{webdriver, driver, scripts, page, greet, message, wechat, probe, focus}.rs + src/browser/scripts/*.js（M4：17 个页面脚本，附录 D）
                        src/messaging/{mod, args, preview, execute, reconcile, resolve, events}.rs（M4：平台写的唯一实现）
                        src/interviews/{mod, plan, report, capture, input}.rs（M5：领域函数、方案与报告校验、捕获落库）
                        src/storage/{db, migrations}.rs · src/storage/repos/{projects, sessions, settings, audit, tasks, jobs, resumes, profile, candidates, suggestions, tailored}.rs · src/storage/repos/{conversations, attempts}.rs（M4）· src/storage/repos/interviews.rs（M5）
                        migrations/V1__baseline.sql · V2__jobs_encrypt_job_id.sql · V3__interview_report_path.sql（M5：`interview_sessions.report_path`；M2–M4 均无新迁移——M2 的三张表与 `agent_assessment_json`、M3 的 `resume_suggestions` 与 `tailored_resumes`、M4 的 `conversations` / `chat_messages` / `platform_write_attempts` 都已在基线，ADR-014、ADR-028） · V4__conversation_last_read.sql（M6：`conversations.last_read_at` 已读水位，§10.2）
                        examples/resume_probe.rs（开发期探针：对单个简历文件打印解析统计，不写文件）
                        tests/（61 个集成测试文件）{rpc_framing, pi_lifecycle, pi_smoke, new_session, agent_rest, ws_agent, rest_api, shutdown, workspace, mcp_tools, mcp_collection, mcp_jobs, projects_config, tasks_rest, tasks_ws, sidecar_contract, skills, browser_lock, cdp_preflight, zhipin_http, task_login, task_collection, process_partial, jobs_repo, jobs_query, jobs_perf, filters_meta, mqtt_spike, resumes, profile, profile_rescore, candidates, mcp_profile, mcp_candidates, suggestions, tailored, mcp_resumes}.rs · M4：{conversations, messaging_preview, mcp_messaging, greeting_mqtt, greeting_page, message_mqtt, message_page, wechat_page, mqtt_transport, ticket_rules, throttle_rules, executor_contention, identity_mismatch, fault_matrix, messaging_reconcile, attempts_rest, breaker_reset, browser_focus, page_probe, health}.rs · M5：interviews.rs · M6：{audit, diagnostics, pi_import}.rs
                        tests/common/{mod, mcp, ws, fake_sidecar, boss_mock, jobs}.rs（测试服务器、假 sidecar、BOSS mock、共享岗位数据集）· M4：{mqtt_mock, webdriver_mock, cdp_mock, writes}.rs（进程内 MQTT broker、WebDriver / CDP mock、平台写夹具）· tests/mock/{pi-mock.mjs, fake_chrome.py} · tests/fixtures/interview-turn.json（M5：回合解析器在 Node 与 Rust 两侧共用的用例）
  desktop/              Electron（独立 npm 项目）：main.mjs · boss-login.mjs · preload.cjs · package.json（scripts 与 electron-builder `build` 配置）· scripts/{run-desktop-dev.mjs, build-backend.mjs, build-sidecar.mjs, sidecar-env.mjs + sidecar-env.test.mjs, make-icon.mjs + make-icon.test.mjs} · download-policy.mjs + download-policy.test.mjs（M6：下载策略纯函数及其 Node 测试）· asar-files.test.mjs（M6 阶段 C：主进程随包文件清单）· build/{icon.ico, icon.png}（M6 阶段 C：脚本生成的图标，入库）
  web/                  React + Vite 6 + Tailwind 4（独立 npm 项目）：src/{pages, components, hooks} · components/profile/{ResumeUploader, ProfileItemList, ProfileItemCard, ProfileItemModal, ResumeTextDrawer}.tsx · components/resumes/{ReviewPanel, SuggestionCard, TailoredPanel, TailoredEditor, EvidenceBadge}.tsx · components/settings/{BreakerPanel, AttemptReviewList, PageProbePanel}.tsx（M4）· components/PiImportDialog.tsx · components/settings/{AuditLogViewer, LoginStateTable, NumberSettingField}.tsx · components/settings/{settingInputs, loginRows, auditView, auditRefresh, piImport, envRows}.ts（M6；`envRows` 为阶段 C）· src/jobs/{jobsQuery, display, candidates}.ts · src/profile/{autoParse, batch, display, upload, styles}.ts · src/resumes/{suggestions, tailored}.ts · src/chat/pinned.ts · src/chat/{confirmationPreview, retryFolding, connectionBanner}.ts（M6）· src/agent/{ready, profileRefs, toolSummary}.ts · src/collection/configForm.ts · src/messaging/write.ts · src/dev/probe.ts（M4）· src/interviews/{InterviewBanner, ResumeBanner, InterviewConfigModal, InterviewReport, RadarChart}.tsx · src/interviews/{config, progress, report}.ts · src/interviews/resume.ts · src/conversations/unread.ts（M6）· src/onboarding/{OnboardingChecklist.tsx, steps.ts, useOnboarding.ts}（M6 阶段 B）· src/hooks/useInterview.ts（M5）· src/hooks/useConversationUnread.ts（M6）· api.ts · agentGuard.ts · types.ts · desktop.d.ts · vite-env.d.ts · theme.ts · util.ts · i18n/ · styles/ · vite.config.ts；Vitest（35 个文件）：api.test.ts · hooks/{useAgentStream, useTaskStream, useInterview}.test.ts · jobs/{jobsQuery, candidates}.test.ts · collection/configForm.test.ts · profile/{autoParse, batch, display, upload}.test.ts · resumes/{suggestions, tailored}.test.ts · chat/pinned.test.ts · agent/{ready, profileRefs, toolSummary}.test.ts · i18n/locales.test.ts · messaging/write.test.ts · dev/probe.test.ts（M4）· interviews/{config, progress, report}.test.ts（M5）· settings/{settingInputs, loginRows, auditView, auditRefresh, piImport, envRows}.test.ts · util.test.ts（M6；`envRows.test.ts` 为阶段 C）· chat/{confirmationPreview, retryFolding, connectionBanner}.test.ts · interviews/resume.test.ts · conversations/unread.test.ts · onboarding/steps.test.ts（M6 阶段 B）
  crawler/              Python：worker.py（命令分发 + 线程模型 + 自检）· protocol.py（Backend 协议与数据类）· boss_crawler.py（DrissionPage 登录 / 采集 / 断点续采）· golden/（命令与事件样例）· requirements.txt（只有 DrissionPage，OCR 依赖是 P1）· requirements-build.txt · bossagent-worker.spec（M6 阶段 C：PyInstaller one-dir 的构建依赖与说明）
  resources/            pi-extensions/bossagent.ts · pi-extensions/interview-turn.mjs + interview-turn.test.mjs（M5：面试回合解析器及其 Node 测试；测试文件不随安装包发布）· skills/{job-search, resume-match, tailor-resume, hr-communication, mock-interview}/SKILL.md
  scripts/              check-pi.mjs（读全局 Pi package.json，版本 ≠ 1.6.x 退出码 1）
  package.json          根：engines.node ≥ 22.19；scripts dev / check:pi / build
  .gitignore            target/ · node_modules/ · dist/ · release/ · *.db* · logs/ · __pycache__/ · /resume/（仓库根的真实简历样本，只在本机用于解析验证，永不入库）· .venv-sidecar/ · crawler/build/ · crawler/dist/（M6 阶段 C：sidecar 的构建环境与产物，不入库）
```

`desktop/` 与 `web/` 是两个独立 npm 项目（BossFlow 模式），不引入 electron-vite；开发入口 `npm run dev`（仓库根或 `desktop/`）。格式化基线整理与功能修复分开进行，避免无关重排；当前格式门禁结果见 §14.1。

---

## 6. Pi 集成设计

本章是 PRD §4.1 / §4.6 / §4.7 / §6.4 的技术落地。所有事实以 Pi 1.6.0 随包文档为准。

### 6.1 启动

Rust 以 `tokio::process::Command` 启动 Pi（`kill_on_drop(true)` + `CREATE_NO_WINDOW`），完整命令行：

```text
node "<Pi 包目录>/dist/bundle/cli.js"
  --mode rpc
  --session-dir "<工作区>/agent/sessions"
  --session "<最近会话文件路径>"          # 有最近会话则加；无则省略，启动后 new_session（文件在首条消息时才创建，§6.7）
  -e "<资源目录>/pi-extensions/bossagent.ts"
  --tools "mcp__bossagent__*"
  --approve
  --model "<provider>/<modelId>"          # 方向默认模型（settings project.<id>.model）；未配置时省略——此时若清单非空，Pi 会自行默认选中首个可用模型（§6.9）
```

| 项 | 说明 |
|---|---|
| cwd | `<BOSSAGENT_HOME>/projects/p_<project_id>/`；Pi 以 cwd 决定资源发现、`AGENTS.md` 加载与 `.pi/mcp.json` 归属。Pi 从 agent 目录、cwd 及其父目录加载 `AGENTS.md` 且不受项目信任影响，因此方向工作区的父目录不得放置 `AGENTS.md`（§5.7） |
| 环境变量 | **所有子进程（Pi、sidecar、ChromeDriver、Chrome）统一 `env_clear()` 后按白名单注入**：`PATH`、`SystemRoot`、`TEMP`、`USERPROFILE`、`APPDATA`、`LOCALAPPDATA`（Node / Pi 定位 `%APPDATA%\npm` 与运行所需），再加 Pi 专属的 `BOSSAGENT_PORT`、`BOSSAGENT_AGENT_TOKEN`（方向作用域 token，§6.4）、`BOSSAGENT_PROJECT_ID`、`PI_CODING_AGENT_DIR=<HOME>/agent/pi`（ADR-021）。**`BOSSAGENT_RUNTIME_TOKEN` 永不传给任何子进程**：Pi 扩展是进程内 Node 代码，继承到运行时令牌即可绕过"Agent 无 approve 能力"（§8.5、§11.1） |
| 定位 Pi | 首选 `%APPDATA%\npm\node_modules\@earendil-works\pi-coding-agent`；其次设置项 `pi.package_dir`（附录 F；用户在设置页指定）；`npm root -g` 仅作经 `cmd /c` 调用的兜底（Windows 下 `npm` 同样是 `.cmd` 垫片，`Command::new("npm")` 会失败）→ 读 `package.json` 的 `bin.pi`（= `dist/bundle/cli.js`）与 `version` |
| 为什么不用 `pi` / `pi.cmd` | Windows 下 npm 生成 `pi`、`pi.cmd`、`pi.ps1` 三个垫片，`Command::new("pi")` 无法直接执行；经 `cmd /c` 会引入引号转义与 PATH 解析问题。直接 `node <cli.js>` 确定性最高且能读到确切版本（ADR-003） |
| 版本校验 | `version` 不在 `1.6.x` 时 UI 标红并提示；大版本不符拒绝启动 |
| Windows 备注 | Pi 内置 `bash` 工具依赖 Git Bash——本项目已禁用全部内置工具，不受影响；stdin/stdout 按二进制流读取，不做任何换行转换 |

### 6.2 工具暴露策略

`.pi/mcp.json` 中 `bossagent` 服务设 `exposure: "direct"`，不配置 `toolExposure`；32 个工具全部直接声明（ADR-002；M2 已注册 18 个，工具总数由 31 变为 32 见 ADR-027；M3 已注册 23 个，见 §9.4）。

**为什么不用 `deferred`**：Pi 的 `--tools` 是白名单并**替换**默认工具集；一旦列表含 `mcp__` 前缀条目，MCP 工具也按该列表过滤。`--tools "mcp__bossagent__*"` 的结果是只有 `mcp__bossagent__*` 被声明，`read / bash / edit / write / grep / find / ls` 与内置扩展工具 `tool_search` 全部不声明。而 `deferred` 暴露依赖 `tool_search` 在下一轮模型调用前加载工具——`tool_search` 被注销后，`deferred` 工具永远不可达。若未来需要节省上下文，可改为 `--tools "tool_search,mcp__bossagent__*"` + `deferred`，但需承担"弱模型不主动调用 `tool_search`"的体验风险，并作为设置项而非默认。

**代价**：32 个工具声明约 10–15k token（按每个工具名 + 描述 + Schema 粗估），由供应商前缀缓存摊销；Pi 首个 `prompt` 对 `direct` 服务最多等待 10 s 建立 MCP 连接，Rust 在 `Ready` 前已监听 `/mcp`，因此不触发等待。

**工具命名**：Pi 以 `mcp__<server>__<tool>` 命名；服务名 `bossagent`；本文件与 PRD 中工具名省略前缀。

### 6.3 项目信任

- RPC 模式无法弹出交互式信任询问。Pi 默认 `defaultProjectTrust: "ask"`，未受信任项目的 `.pi/mcp.json`（信任保护资源）会被**跳过**，表现为工具不可用。
- 采用 `--approve`：**进程级**信任（Pi 文档措辞为 "Trusts project-local configuration and resources for this process"），不需要任何扩展写信任记录。Pi 以 `PI_CODING_AGENT_DIR` 指向自管目录启动后，即便 Pi 落盘信任记录，也落在 `<HOME>/agent/pi/` 而非用户 `~/.pi/agent/`；M0 验证 `--approve` 启动前后该目录与用户目录均无 `trust.json` 变化（§14.1）。cwd 由 Rust 控制，因此信任范围严格等于 BossAgent 工作区（ADR-004）。
- 随包扩展**不**处理 `project_trust` 钩子：返回 `{trusted:"yes", remember:true}` 会把工作区路径持久化进 agent 目录的 `trust.json`，属于额外的持久化副作用；PRD v0.5 已同步修正。
- 启动后 Rust 通过 `/bossagent:health` 自定义条目（§5.5）读取实际声明的工具数，为 0 时在设置页标红"项目 MCP 配置未被读取"（PRD §9）。

### 6.4 MCP 配置与方向作用域

`.pi/mcp.json` 由 Rust 在**每次启动 Pi 前**渲染（Pi 运行中绝不改写）：

```json
{
  "mcpServers": {
    "bossagent": {
      "type": "http",
      "url": "http://127.0.0.1:43127/mcp",
      "headers": { "Authorization": "Bearer ${BOSSAGENT_AGENT_TOKEN}" },
      "exposure": "direct",
      "timeout": 120
    }
  }
}
```

`url` 中的端口由 Rust 渲染为本次监听的字面量端口（示例为 `43127`）。Pi 文档只为 `headers` / `env`（及 oauth `clientSecret`）记载 `${ENV_VAR}` 展开，对 `url` 既未说支持也未说不支持，因此**端口必须渲染为字面量，禁止保留端口占位符**。`headers` 中的 `${BOSSAGENT_AGENT_TOKEN}` 由 Pi 从进程 env 展开，因此 token 不落盘到工作区文件。

**方向作用域**（ADR-010）：Rust 在每次启动 Pi 前生成方向作用域 token（`randomBytes(32)`，内存 map `token → McpScope{project_id, issued_at, pi_pid}`），通过 env 注入；跨方向切换时旧 token 立即失效。对 **Pi 方向 token**，MCP 层从 `Authorization: Bearer` 解析出 `McpScope`，所有工具的 `project_id` 来自 scope，**不从工具参数读取**。

外部客户端（Claude Code / Codex，F-09-04 P1）使用设置页提供的稳定 token：无方向作用域，只能调用读工具。除 `list_projects` 外，读工具公共 schema 的可选 `project_id` 仅供外部 token 使用且此时必填；Pi 方向 token 传入该参数即拒绝，外部 token 缺失该参数或调用写工具同样拒绝。鉴权层校验外部 token 的 `project_id` 后构造请求级只读 `McpScope`，服务层仍只读取 scope 中的方向，不直接信任工具参数。

### 6.5 RPC 客户端

| 项 | 规则 |
|---|---|
| 分帧 | 按字节读 stdout，仅以 LF（`\n`）分隔，剥离前导 CR；**禁止按行读取器**（U+2028 / U+2029 可能合法出现在 JSON 字符串中）；stdout 仅承载协议，stderr 进环形缓冲（尾部 200 行） |
| 关联 | 每条命令带字符串 `id`；响应 `{"type":"response","command","success","data","error"}`；按 `id` 关联，不依赖顺序；解析失败得到 `command:"parse"` 的错误响应 |
| `prompt` 响应 | `data.disposition` ∈ `started` / `queued` / `handled`；`handled` 表示被扩展命令处理、不会产生 run，不等待 `agent_settled` |
| 空闲判定 | `agent_end` 只结束一次底层 run；UI 恢复输入框以 `agent_settled` 为准 |
| 命令超时 | `get_*` 10 s；`prompt` 响应 10 s（事件另计）；`abort` 15 s（Pi 在空闲后才响应）；`extension_ui_response` 无响应 |
| 关闭 | 关闭 stdin → 等待 ≤ 5 s → kill（PRD §6.4） |
| 崩溃 | 非零退出 → `Crashed` → 记录 stderr 尾部 → UI 提示重启（§7.4） |
| 事件订阅 | 在发送首个 `prompt` 前已开始读取 stdout，避免漏掉 `agent_start` |

### 6.6 事件路由与面试捕获

```text
Pi stdout ──▶ agent::rpc_client（分帧）──▶ PiEventRouter（纯函数，只产出 Effects）
   ├──▶ bus            附 project_id · seq 递增 ──▶ /ws/agent ──▶ UI
   ├──▶ interviews     面试捕获：Effects.interview → manager::apply_effects 调 interviews::capture::record 落库（见下）
   ├──▶ session_store  session_info_changed / entry_appended → 索引同步
   ├──▶ pi_proc        agent_start / agent_settled → 状态机
   └──▶ extension_ui   （规划，未实现）extension_ui_request → UI → extension_ui_response
```

**Pi 事件 → UI 映射**（扩展 PRD §4.6）：

| Pi 事件 | Rust 处理 | UI 行为 |
|---|---|---|
| `agent_start` | 状态 → Streaming | 输入框禁用、"思考中" |
| `message_update` · `assistantMessageEvent.type = text_delta` | 透传 | 流式追加助手文本 |
| `message_update` · `thinking_start / thinking_delta / thinking_end` | 透传 | 可折叠"思考过程" |
| `message_update` · `toolcall_start / toolcall_delta / toolcall_end` | 透传 | 工具卡片"参数组装中" |
| `tool_execution_start` | 透传 | 插入工具卡片（中文名 + 参数摘要） |
| `tool_execution_update` | 透传 | 更新进度 |
| `tool_execution_end` | 透传；`result` 是 Pi 的 ToolResult 包装 `{"content":[{"type":"text","text":"…"}],"details":{}}` + 顶层 `isError`（Pi 文档未记载 MCP 原始 `structuredContent`），Rust 解析 `result.content[].text` 为 BossAgent JSON 信封，含 `requiresConfirmation` → 发 `confirmation.created` | 卡片显示结果；渲染确认卡片 |
| `message_end` | 透传；面试捕获（见下）；首条**用户**消息后 `set_session_name`（前 20 字；跳过斜杠命令、确认同意等系统类消息） | 用最终消息替换流式内容 |
| `agent_end` / `agent_settled` | `agent_settled` → 状态 Ready；丢弃上膛的回合条目 | 恢复输入框；面试进度随 `interview.update` 总线事件刷新（M5） |
| `queue_update` | 透传 | 显示排队中的 steer / follow-up |
| `extension_ui_request` | （规划，未实现）转 `extension_ui` 桥 | 弹出 confirm / select / input |
| `extension_error` | 透传 + 日志 | 设置页显示扩展错误 |
| `entry_appended` | `customType = bossagent.health / bossagent.interview_turn` 分别处理：前者取工具数；后者校验形状后上膛，等下一条 assistant `message_end` 来取 | 设置页工具数 /（落库后经 `interview.update`）面试进度 |
| `compaction_*`、`auto_retry_*`、`summarization_retry_*` | 透传 | 轻量状态提示 |
| 进程退出 | 状态 Crashed | 提示 + "重启 Pi" |

**面试捕获**（ADR-006，M5 按 ADR-030 落地，F-08-04）：`message_end` 只携带 role 与内容块，"追问"与"下一题"无法从 role 区分，因此：

1. `mock-interview` skill 要求面试官每条消息以可见标记开头：`【第N题】`、`【追问】`、`【提示】`、`【点评】`。解析器容忍标记出现在任意位置：每个标记开启一段、到下一个标记为止，首个标记之前的非空文字是 `summary` 段——同一条消息可以先【点评】再【追问】；完全没有标记的 assistant 消息整条记为 `summary`，不丢内容，只是不计题数。
2. 随包扩展在 `message_end` 钩子里调用 `interview-turn.mjs`（只看 assistant 且 `stopReason` 不是 `aborted` / `error` 的完整消息），有标记才 `pi.appendEntry("bossagent.interview_turn", {version: 1, text, segments: [{kind, text, question_no?}]})`；自定义条目不进模型上下文。**顺序前提**：Pi 1.6.x 先通知扩展、再通知 RPC 订阅者，所以条目先于同一条 assistant 消息的 `message_end` 到达 Rust（`npm run check:pi` 钉住 1.6.x；mock Pi 按同一顺序回放；Pi 若改变顺序，带标记的消息会被记成 `summary`，不会串题）。
3. Rust 的做法是「上膛」：`capture::parse_turn` 校验条目形状（`version == 1`、`text` 与各段正文非空、段落正文必须是 `text` 的一部分、kind 取 `question / followup / hint / summary`、`question_no` 只出现在 `question` 段且为正整数）后暂存，下一条 assistant `message_end` 把它取走；不合法的条目忽略，那条消息按无标记处理。assistant `message_end` 的 `stopReason` 为 `aborted` / `error` 时丢弃上膛条目且不为该消息产生任何捕获，避免半截残文落库；缺失 `stopReason` 保持兼容。多个 `text` 内容块与扩展一致以单个换行连接，非文本块忽略，字符串 content 不变。`agent_settled` 与 `reset_session` 丢弃未取走的条目，陈旧条目不能跨回合泄漏。
4. 路由器只产出 `Effects.interview: Option<Captured>`（`Turn` / `Summary` / `Answer` 三种），落库在 `agent::manager::apply_effects`——与 `session_store::sync` 同一处，是「路由器不做 I/O」的唯一豁免；路由任务逐条 `await` 它，所以问答按事件顺序入库。落库只认 `(project_id, pi_session_id)` 与当前 Pi 进程完全一致且 `status = active` 的面试（会话 id 取自 Pi 快照）；其他方向、旧 Pi 会话、已结束的面试以及 Pi 未运行时产生的文本一律丢弃。捕获写入不占 `interview_lock`，失败只记日志，绝不让事件循环失败；有行写入才发 `interview.update`。
5. 题号只由服务端分配：`question` 段取 `max(库内最后题号 + 1, 标记里的 N)`（模型跳号时以标记为准），同一条目里其后的各段与之后的条目挂在这个题号上；没有 `question` 段的条目与普通发言挂在库内最后题号上，首题之前为 0。入库的正文不含 `【…】` 标记——标记已解析成 `kind` 与题号。面试官给的 `【提示】` 记 `role=interviewer, kind=hint`，不计入「用户请求提示的次数」。
6. 用户消息：去掉末尾的岗位引用行 `[岗位 #id] …`（与 `web/src/chat/pinned.ts` 的 `splitTrailingPinned` 同一规则），剩余正文为空则忽略；**已问过至少一题**才记 `role=candidate, kind=answer`（首题提出之前的「开始吧」类消息不记，第 0 题只有开场与总评）。带 `[BossAgent 面试：…]` 前缀的快捷动作提示、斜杠命令与确认同意消息属于系统类提示，忽略。
7. 由 UI 快捷动作发起的提示 / 跳过各写一行 `role=system`（`kind=hint` / `skip`，题号 = 最后题号，正文即发出的系统提示）再向 Agent 发提示；下一题 / 结束不写行（§7.10）。
8. 每个 Pi 会话最多一个 active 面试，由数据库部分唯一索引强制；重复 `create_interview` 返回 `INTERVIEW_ACTIVE`，不得复用或覆盖旧会话。
9. 自动中止：新建 Pi 会话、切换到别的 Pi 会话、删除会话（当前会话本来就不可删——409；被删的旧会话若残留 active 行则一并中止）与跨方向切换之前，`interviews::abort_for_session` / `abort_active_in_project` 把绑定的 active 面试置 `aborted`、发事件并审计（§6.7、§7.3）。新建 / 切换会话的 RPC 成功后、以及 `current_project` 更新后还会再复核一次旧会话 / 旧方向，切换窗口内创建的面试也不能遗留 active；切到当前同一会话不做第二次中止。创建在 `interview_lock` 内核对 `current_project`，即使旧 Pi 快照尚未切走也不给旧方向创建。`interview_lock` 不跨 `abort` / `new_session` / `switch_session` 等 Pi RPC——真实 Pi 的 `abort` 会等 Agent idle，持锁等待可能与正在等同一把锁的 MCP 创建相互等待。重启 Pi、关闭应用与进程崩溃**不**中止：启动对账不动 `interview_sessions`，Pi 恢复到同一会话后捕获自动继续（P1 中断恢复的基础）；Pi 没有回到原会话时，面试仍是 `active`、只是绑定在别的会话上，对话页的恢复横幅可一键切回（M6，§5.4）。
10. AC-08-1 的"题目数"按不同 `question_no` 且 `kind=question` 计数。

### 6.7 会话存储与索引

Pi RPC **没有** `get_session_list` 命令；`switch_session` 需要 `sessionPath`。因此（ADR-005）：

| 项 | 做法 |
|---|---|
| 存储 | `--session-dir <工作区>/agent/sessions`。**M0 实测（§14.1 #2）**：显式指定 `--session-dir` 时 Pi 把会话文件**直接**写在该目录下 `<timestamp>_<session-id>.jsonl`，**不**按 cwd 分子目录（`--<cwd>--/` 布局只出现在 Pi 默认的 `~/.pi/agent/sessions/`）；文件在**首条消息写入时才创建**（`new_session` 后 `GET /api/sessions` 为空属正常，不算缺陷）；首行 header `{"type":"session","version":3,"id","cwd","timestamp"}`；显示名为最新一条 `session_info` 条目 |
| 索引 | `SessionIndex::scan(dir)` **递归**遍历子目录，解析 header 与 `session_info`，只收录 header `cwd` 等于本方向工作区的文件 → upsert `agent_sessions(project_id, pi_session_id, file_path, title, last_active_at)`；该表是**派生索引**，可随时重建 |
| 恢复 | 启动 Pi 时加 `--session <最近 last_active_at 的文件>`；`--session <path>` 会让 Pi"在其工作目录恢复"，因此只允许恢复 header `cwd` = 本方向工作区的文件；无会话则省略，启动后 `new_session` |
| 新建 | `new_session` 响应成功 → `get_state` 确认新的 `sessionFile` / `sessionId` → 重扫；不等待 `entry_appended` / `session_info_changed`；RPC 前后各复核中止一次旧会话的 active 面试（原因 `session_new`，M5） |
| 同方向切换 | `switch_session {sessionPath}` → 重扫 → `get_messages` 渲染；目标 ≠ 当前会话时，切换前先中止绑定在当前会话上的 active 面试，RPC 成功后再复核一次（原因 `session_switch`，M5）；切到当前同一会话不中止 |
| 重命名 | `set_session_name {name}` → `session_info_changed` → 更新索引 |
| 删除 | 只能删除非当前会话（当前会话 → 409 `ACTION_DISABLED`，不会触发 `new_session`）；Rust 删除文件 + 索引行；被删的会话若残留 active 面试（崩溃遗留）一并中止（原因 `session_delete`，M5） |
| 跨方向 | 禁止 `switch_session`；走 §7.3（重启 Pi） |

### 6.8 上下文注入

| 来源 | 方式 | 时机 |
|---|---|---|
| cwd / env / `--session` | 进程参数 | 每次启动 |
| `AGENTS.md` | Rust 渲染：角色、工具使用规范、确认流程、当前方向名与目标；**不**写入档案摘要（Agent 需调用 `get_profile`）；仅更新模板标记及当前内容哈希均匹配的文件，检测到用户修改则保留并提示可重新生成 | 创建方向 / 配置变更时；Pi 运行中不改，下一次启动生效 |
| `.pi/mcp.json` | Rust 渲染（§6.4） | 每次启动前 |
| 方向默认模型 | `--model` | 每次启动 |
| 固定岗位 | UI 在用户消息末尾追加 `[岗位 #id] 公司 · 职位 · 城市 · 薪资`（空字段跳过），同时以结构化参数 `pinned_job_id` 调用 `POST /api/agent/prompt`；服务端校验该岗位属于 Agent 当前方向，否则 404 且不下发（M3 已实现） | 固定期间每条消息（取消固定即停） |
| Skills | 扩展 `resources_discover` → `skillPaths` | 启动 / reload |

### 6.9 进程生命周期状态机

```mermaid
stateDiagram-v2
  [*] --> Spawning
  Spawning --> Ready: "get_state 成功 + 模型就绪"
  Spawning --> NoModel: "get_state 成功 但未配置模型"
  Spawning --> Crashed: "非零退出 / 启动超时 20s"
  Ready --> Streaming: "agent_start"
  Streaming --> Ready: "agent_settled"
  Ready --> Switching: "切换方向"
  Streaming --> Switching: "abort → agent_settled"
  Switching --> Spawning: "新 cwd · 新 env · 新 --session 启动"
  Ready --> Stopping: "关闭 stdin"
  Streaming --> Stopping: "关闭 stdin"
  Crashed --> Stopping: "restart（设置页保存 provider / 手动重启）"
  NoModel --> Stopping: "restart"
  Stopping --> Spawning: "restart：后台停旧进程 → 新 cwd / 新配置重新拉起"
  Stopping --> [*]: "应用退出或 5s 后 kill"
  Crashed --> Spawning: "用户点击重启"
  NoModel --> Ready: "设置页保存模型 → get_available_models 非空 → set_model 成功"
  Ready --> NoModel: "set_model 失败 / 模型配置被清空"
  NoModel --> Switching: "切换方向"
  NoModel --> Stopping: "关闭 stdin"
```

同一时刻只有一个活动 Pi 进程；后台任务（采集 / OCR）不依赖 Pi。

**`NoModel`（ADR-021）**：模型就绪 = `get_available_models` 非空 **且** 当前方向存在持久化的 `project.<id>.model` 显式选择，并且该模型已成功恢复。未保存选择、保存值非法或 `set_model` 失败均进入 / 保持 `NoModel`；即使 Pi 自动返回 `get_state.model`，也不得据此进入 `Ready`，新建与切换会话同样不回退到 Pi 自动模型。`NoModel` 下 Pi 进程存活并响应 RPC，但对话页阻断、显示“配置模型”入口与数据范围说明（档案 / JD / 对话发送给所选 provider，本地存储不等于本地推理）。用户经 `PUT /api/agent/model` 显式选定后，Rust 调用 `set_model` 并持久化为方向默认（§12.3）。**Pi 行为说明**：未指定 `--model` 且清单非空时 Pi 会自行选中首个可用模型，但该自动选择既不代表用户授权，也不持久化为方向默认。

**重启语义（M0）**：`restart`（设置页保存 / 删除 provider、修改 `pi.package_dir`、手动重启）先**同步**置 `Stopping`，再在后台停进程、重新拉起；期间 `GET /api/agent/models` / `PUT /api/agent/model` / `prompt` 返回 503 `PI_UNAVAILABLE`，前端轮询 `GET /api/agent/state` 直到状态离开 `spawning / switching / stopping`；`POST /api/agent/restart` 立即返回 **202** + 当前快照，进度经 `pi.state` 事件推送。无方向（`Idle`）时 provider 变更不触发重启。方向切换与上述任一重启入口若处于 `Streaming`，前端必须先提示；用户取消则不改变状态，用户同意则先成功 `abort()` 再执行原操作，abort 失败不得继续切换或重启。

**生命周期互斥（v0.5）**：`start_current / restart / switch_to / stop` 共用一个独立 lifecycle `tokio::sync::Mutex`，入口持锁到整个停旧 / 起新流程完成；普通 RPC 与 exit monitor **不获取**该锁，避免持锁等待进程退出与 monitor 反向等锁形成死锁。每次启动递增 generation，exit monitor 只有在“generation 仍当前且 running 槽位仍属于该 generation”的同一临界区内才能接管槽位、撤销方向 token 并发布 `Crashed`；旧 generation 只能报告退出，不能清理新进程或覆盖新状态。

### 6.10 安全边界声明

`--tools` 限制是**产品约束**而非安全边界：Pi 进程以用户 OS 权限运行，扩展拥有全部权限（Pi `security.md`）。真正的边界是：(1) Rust 是唯一数据源，Agent 没有工具就无法改业务数据；(2) 所有写入经确认层；(3) 渲染进程无令牌，且**运行时令牌永不下发给任何子进程**——Pi 扩展即使被注入也只能经 MCP 工具行动，无法调用 approve；(4) 平台写额外受节流 / 熔断 / 锁约束；(5) Pi 以自管目录启动，不加载用户 `~/.pi/agent/` 下的扩展、Skills 与 `AGENTS.md`（残余：用户全局 `~/.agents/skills/` 仍会被发现；`AGENTS.md` 从 cwd 及父目录加载，故工作区父目录不得放置）。文档与 UI 不得声称"Agent 无法访问文件系统"。

---

## 7. 关键流程

### 7.1 启动与关闭

```mermaid
sequenceDiagram
  participant M as "Electron 主进程"
  participant B as "Rust 后端"
  participant D as "SQLite"
  participant E as "env_detect"
  participant P as "Pi"
  participant U as "渲染进程"
  M->>B: spawn（env：HOME · PORT · RUNTIME_TOKEN · RESOURCE_DIR · WEB_DIR（打包）· DEV + VITE_PORT（dev））
  B->>D: refinery 迁移 · PRAGMA（WAL · foreign_keys · busy_timeout）
  B->>D: 孤儿任务 → failed(TASK_ORPHANED) · reserved 释放 · attempted → needs_manual_review
  B->>B: 遗留 Chrome 对账：命令行归属本应用的 chrome.exe → 关闭 · 审计 chrome.cleanup（M1）
  B->>B: 监听 127.0.0.1:PORT · 挂载 /api · /ws/agent · /ws/tasks · /mcp
  B->>E: env_detect：Node · Pi · Python（M0）· Chrome（M1）· ChromeDriver（M4）· 采集 sidecar（M6 阶段 C）
  alt 已有当前方向
    B->>P: node cli.js --mode rpc … --session 最近会话（env 白名单 + PI_CODING_AGENT_DIR）
    P-->>B: get_state
    alt 存在方向默认模型且 set_model 恢复成功
      P-->>B: Ready
    else 未显式选择 / 恢复失败（不采用 Pi 自动模型）
      P-->>B: NoModel（进程存活，对话阻断）
    end
  else 无方向
    B->>B: 首次引导模式（仅环境检测 / 设置含模型配置 / 创建方向）
  end
  B-->>M: GET /api/health 200
  M->>U: loadURL（打包：Rust 同源托管；dev：Vite）· webRequest 注入令牌头（导航 + 静态资源 + REST + WS 升级）
  M->>U: 健康就绪 → 开放对话（无方向或 NoModel 时等待创建 / 配置）
  Note over M,B: 关闭
  U->>M: 退出
  M->>B: POST /api/system/shutdown（2.5s 超时 · ADR-023；tasks/current/stop 只停任务）
  B->>B: 触发关闭信号（HTTP 停止接收新连接并开始排空）→ 停止活动任务并等待队列空闲（含 reservation；超时后有界继续）
  B->>P: 关闭 stdin → 等待 ≤5s → kill（必须先于等排空：Pi 在 /mcp 上的 SSE 流是 in-flight 请求 · ADR-032）
  B->>B: 结束 sidecar（≤3s）· 关闭已登记的 Chrome · chromedriver（M4）· 释放 PID 文件
  B->>B: 等 HTTP 服务器排空（≤2s）· 审计 app.stop · flush 日志
  M->>B: 等待 ≤12s 仍存活 → taskkill /pid rust /t /f（兜底）
```

**关闭前置（v0.8）**：HTTP 停止接收后先调用任务收尾 helper：`stop(None)` 通知活动任务，并等待任务队列（含启动中的 reservation）变为空闲；等待上限覆盖 `STOP_REPLY_DEADLINE` 与 sidecar 停止宽限。这样已入库岗位、flush 后的 partial 和任务终态先落盘。超时只记录错误并进入既有有界强杀，不无限阻塞退出；Electron 的强杀只是兜底（v0.17 起为 12 s，原 8 s），且短于 Rust 各段停止期限之和，因此不能理解为桌面端一定等待完整 Rust 停止期限。

**退出次序（v0.17，M6 阶段 C，ADR-032）**：HTTP 服务器自 M6 阶段 C 起在独立任务里运行（`shutdown::run`），关闭信号到来后它立即停止接收新连接并开始排空，同一时间 `finish` 按上图收尾。**停 Pi 必须排在等排空之前**：Pi 的 MCP 客户端在 `GET /mcp` 上一直持有一条不结束的 standalone SSE 流（Streamable HTTP），对 `axum::serve` 的优雅关闭来说它是在途请求——Pi 不停，服务器排不空；旧次序先等服务器再停 Pi，于是只要 Pi 连着 `/mcp`，两者就互相等待，后端从不自行退出，只能被 Electron 超时后的 `taskkill` 结束。「先等服务器」的次序与 Pi 连接 `/mcp` 的行为都是 M0 起就有的，历次验收没有测过退出耗时，所以直到本次打包验收才暴露。修正后 Pi 先停，它在 `/mcp` 上的流随连接断开，服务器随即排空；排空另设上限 `HTTP_DRAIN_TIMEOUT` = 2 s，到点仍有客户端连着也照常退出。WebSocket 是升级后的连接，不阻塞排空（实测两条 WebSocket 在线时后端照常自行退出；它们的关闭帧没有观测，不作断言）。`tests/shutdown.rs` 两项回归测试固化次序——有一条「Pi 停下来才断开」的连接时，退出流程仍先走到停 Pi 并自行结束；有请求始终不结束时等满排空上限就照常结束——恢复旧次序则前者失败。Electron 的宽限随之由 8 s 改为 12 s：空闲时 Rust 的有序退出最长约 11 s（停 Pi ≤ 6 s · 停 sidecar ≤ 3 s · 等排空 ≤ 2 s）。实测打包版后端在 Pi 挂着 `/mcp` 且两条 WebSocket 在线时，收到关闭请求后 0.37 s 自行退出。

**服务器提前结束（v0.18）**：`shutdown::run` 通过内部 `supervise` 同时等待 server 任务与关闭信号。server 在信号前正常结束、返回 Err 或 JoinError 时，不直接提前返回：先保存结果并执行同一 `finish`，触发 shutdown、停任务与补做重评、停 Pi / sidecar / 已登记浏览器、释放 PID、有界等待 drain、写 `app.stop`，随后返回原 Err / JoinError；已经完成或已 await 的 server 不重复 await。这样监听运行期错误与任务 panic 不会留下子进程或 PID 文件。`server_error_still_runs_cleanup_and_returns_the_original_error` 与 `server_task_panic_still_runs_cleanup_and_returns_join_error` 分别断言收尾、PID 释放、恰好一条 `app.stop` 与原错误传播。

### 7.2 对话往返与服务端批准确认

```mermaid
sequenceDiagram
  participant U as "用户"
  participant UI as "渲染进程"
  participant B as "Rust 后端"
  participant P as "Pi"
  participant L as "LLM"
  participant M as "MCP 工具层"
  participant C as "ConfirmationStore"
  U->>UI: 输入消息（含固定岗位行）
  UI->>B: POST /api/agent/prompt
  B->>P: prompt {message, id}
  P-->>B: response {disposition:"started"}
  P-->>B: agent_start · message_update(text_delta) …
  B-->>UI: WS agent.event（seq 递增）
  P->>L: 模型请求
  L-->>P: toolcall set_candidate_status
  P->>M: tools/call（无 confirmation_id）
  M->>C: issue pending（SHA-256 指纹 · TTL 10min）
  M-->>P: ok:false · requiresConfirmation · confirmationId · preview
  P-->>B: tool_execution_end · message_end（预览文本）· agent_settled
  B-->>UI: WS confirmation.created
  UI->>U: 确认卡片（动作 · 目标 · 参数 · 影响 · 同意 / 拒绝）
  U->>UI: 同意
  UI->>B: POST /api/confirmations/:id/approve（运行时令牌）
  B->>C: pending → approved
  UI->>B: POST /api/agent/prompt（"用户已批准" + confirmationId）
  B->>P: prompt
  P->>M: tools/call（完全相同参数 + confirmation_id）
  M->>C: 必须为 approved · 指纹校验 · consume 一次性
  M->>M: 执行写入 · audit_log
  M-->>P: ok:true · data
  P-->>B: tool_execution_end · message_end · agent_settled
  B-->>UI: WS（结果卡片 · 岗位状态更新）
```

**用户批准是服务端状态，不是一条模型可伪造的自然语言。**Agent 在 `pending` 状态即使拿到 `confirmationId` 并立即重放，也会得到 `CONFIRMATION_NOT_APPROVED`，不得写入。用户点"拒绝"→ UI 调 `POST /api/confirmations/:id/reject` → 票据立即 `rejected`；此后重放返回 410，UI 可另发提示消息告知 Agent 已拒绝。过期、已消费与跨方向重放同样不得执行。

### 7.3 方向切换

```mermaid
sequenceDiagram
  participant U as "用户"
  participant UI as "渲染进程"
  participant B as "Rust 后端"
  participant PA as "Pi（方向 A）"
  participant PB as "Pi（方向 B）"
  U->>UI: 切换器选择方向 B
  UI->>B: POST /api/projects/:idB/switch
  B->>B: settings.current_project = B
  alt Pi 正在生成
    UI->>U: 提示"正在生成，切换将停止"
    U->>UI: 同意（取消则不切换）
    UI->>B: POST /api/agent/abort（成功后才继续）
    PA-->>B: agent_settled
  end
  B->>PA: 关闭 stdin
  PA-->>B: 退出
  B->>B: 轮换方向 B 的 MCP token · 失效 A 的 token · 渲染 B 的 .pi/mcp.json
  B->>PB: node cli.js …（cwd = B 工作区 · --session-dir B · env PROJECT_ID=B · --model B 默认 · --session B 最近会话）
  PB-->>B: get_state → Ready
  B->>B: SessionIndex 扫描 B 的 agent/sessions
  B-->>UI: WS pi.state{project_id:B, session}
  UI->>UI: 切换到 B 的会话 · /ws/tasks 持续显示"任务属于：A"（若有后台任务）
```

切换本身不因 Pi 失败而失败。M5：目标 ≠ 当前方向时，服务端在改 `current_project` 之前先把离开的方向里全部 `active` 面试置 `aborted`（原因 `project_switch`，发 `interview.update` 并审计），只在更新 `current_project` 的临界区持有 `interview_lock`，更新后再复核中止一次旧方向的 active 面试；创建若在更新前插队会被复核捕获，更新后则因当前方向检查返回 `PI_UNAVAILABLE`。Pi 重启后不再运行在那个方向的会话上，面试不能继续，也不能被别的方向串写（AC-08-8）。

### 7.4 Pi 崩溃与恢复

```mermaid
sequenceDiagram
  participant P as "Pi"
  participant B as "Rust 后端"
  participant UI as "渲染进程"
  participant U as "用户"
  P-->>B: 进程退出（非零）· stderr 尾部
  B->>B: PiState → Crashed · 保留 SessionIndex
  B-->>UI: WS pi.state{status:"crashed", stderr_tail}（≤5s）
  UI->>U: 提示 + "重启 Pi"
  U->>UI: 点击重启
  UI->>B: POST /api/agent/restart
  B->>P: 重新 spawn（--session 最近会话）
  P-->>B: get_state → Ready
  B->>P: get_messages
  B-->>UI: WS snapshot（历史消息 · 模型 · 会话名）
```

重启 Pi、关闭应用与进程崩溃都**不**中止 `active` 面试（M5）：启动对账不碰 `interview_sessions`，面试仍绑定在原来的 Pi 会话 id 上；重启后 Pi 恢复到同一会话，捕获与快捷动作自动继续（测试 `pi_crash_keeps_the_interview_active_and_capture_resumes_after_restart`）。Pi 没有回到原会话（或用户自己切走了）时面试同样是 `active`，只是绑定在别的会话上：对话页显示恢复横幅，「回到面试」切回那个会话即可继续（M6，`interviews/ResumeBanner.tsx`）；只有新建 / 切换到别的会话、删除会话与切换方向才自动中止（§7.10）。

### 7.5 登录任务

外部 Chrome 是 UI 备用入口，也是 MCP `request_login` 确认后的路径；原有协议与账号绑定不变：

```mermaid
sequenceDiagram
  participant UI as "渲染进程"
  participant B as "Rust 后端"
  participant Q as "TaskQueue"
  participant L as "BrowserLock"
  participant S as "Python sidecar"
  participant CH as "Chrome"
  UI->>B: POST /api/tasks/login（或 MCP request_login 确认后）
  B->>Q: reserve 槽位（ADR-023 时序：已占用 → 409 TASK_RUNNING）
  Q->>L: try_acquire(Login, lease=10min · 随任务续租)
  alt 锁被持有
    Q-->>B: 409 BROWSER_BUSY（释放槽位）
  end
  B->>B: CDP 预检（先试绑定端口 · 再 /json/version · §4.4 规则 4）
  alt 端口被未登记的外部程序占用（或已登记实例关闭失败）
    B-->>UI: 409 CDP_PORT_IN_USE · 提示在设置中更换 CDP 端口（释放锁与槽位）
  else 他方向的已登记实例 / 遗留 Chrome
    B->>B: 关闭该实例 · 等端口释放后继续
  end
  B->>Q: 插入 tasks 行(queued) · 发 task.update · spawn 任务体（LockGuard 移入任务体）
  Q->>S: {"type":"login","chrome_profile":"…/.chrome_profile","port":9333}
  S->>CH: 启动 / 附着 Chrome（user-data-dir）
  S-->>B: login_state{state:"pending", pid} · log
  B->>B: 登记 BrowserInstance{port, pid, project_id} · 锁续租
  B-->>UI: 通知"请在 Chrome 中完成扫码 / 安全校验，检测到登录后自动继续"
  Note over CH: 用户扫码 / 安全校验
  loop 长轮询（间隔 3s · 上限 = 10min 租约 · stop 可取消）
    S->>S: 探针 wapi geekGetJob code==0
  end
  alt 登录成功（探针 code==0）
    S-->>B: login_state{state:"ok", cookie_expires_at} · cookies{items:[wt2, __zp_stoken__, bst]}
    B->>B: 暂存当前方向 Cookie 桶 · wapi getUserInfo 读取稳定账号 ID
    alt 首次登录或账号与 boss.account_id 一致
      B->>B: 绑定 / 复核统一账号 · CookieJar[project_id] 更新 · 登录状态=可用
    else 账号不匹配
      B->>B: BOSS_ACCOUNT_MISMATCH · 丢弃该桶 · 拒绝换绑 / 平台写
    end
  else 超时（sidecar 10 分钟 · Rust 兜底同上限）
    S-->>B: error{code:"LOGIN_TIMEOUT"}
  else 命中安全验证页
    S-->>B: error{code:"VERIFY_PAGE"}（浏览器保持打开 · 不绕过）
  else 用户 stop
    B->>S: {"type":"stop"}
    S-->>B: done{stopped:true}
  end
  Q->>L: 释放
  B-->>UI: /ws/tasks task.update{status: done | failed(LOGIN_TIMEOUT) | stopped} · 成功时 login_state{state:"ok"} 自动关闭；失败时显示原因
```

桌面端默认路径如下（ADR-025）。启动阶段与上图相同，先确保 sidecar，再依次 reserve、`try_acquire`、CDP 预检、落库和 spawn；扫码等待期间锁与任务槽始终保留：

```mermaid
sequenceDiagram
  participant UI as "React 渲染进程"
  participant M as "Electron 主进程"
  participant W as "隔离 BOSS 扫码窗口"
  participant B as "Rust 后端"
  participant S as "Python sidecar"
  participant CH as "临时 / 复用 Chrome"
  UI->>M: startBossLogin(projectId)（无 Cookie / 令牌）
  M->>B: POST /api/tasks/login/in-app（X-BossAgent-Token）
  B-->>M: TaskView{running, params:{mode:"in_app"}}
  M->>W: 非持久化隔离 session · 无应用 preload · 加载 BOSS 官方登录页
  Note over W: 用户扫码 / 官方安全校验
  loop 主进程轮询（Cookie 与任务各 1s · 提交失败有界退避）
    M->>M: session.cookies.get → 仅 wt2 / __zp_stoken__ / bst
    M->>B: POST /api/tasks/login/:id/cookies{project_id, cookies}
    B->>B: 校验任务 / 方向 / 域 / 值 · getUserInfo 验证候选账号
  end
  B->>S: login{id, chrome_profile, port, cookies, headless:true}
  S->>CH: 附着同方向实例或新起 headless · 注入 Cookie · 探针
  S-->>B: login_state{pending,pid} → ok → cookies → done
  B->>B: 复用 bind_exported_cookies → bind_account · 持久化非敏感到期时间
  B->>B: 仅关闭本次新起的已登记临时实例 · finish 释放锁与槽位
  B-->>M: 任务终态（轮询 GET /api/tasks/:id）
  M->>W: destroy + session.clearData()
  B-->>UI: /ws/tasks task.update · login_state 刷新
```

Cookie 提交失败（未就绪、失效或网络失败）不会替用户结束扫码任务；主进程可继续等待 / 退避重试。通道取下后重复提交拒绝；最终账号一致性仍由再导出后的统一绑定链路判定，不匹配则任务失败且不换绑。用户关闭扫码窗口会调用现有任务停止端点；等待阶段取消不发送 sidecar 浏览器命令。扫码等待、sidecar 播种与最终 `getUserInfo` 网络复核共用同一绝对截止，网络复核响应停止；取得账号后，本地账号 / 审计 / 到期时间与 CookieJar 提交必须完整结束，不被取消或超时切成半提交。临时 Chrome 清理到点后不再启动，已启动的关闭必须完成后才释放锁，避免后台关闭与下一任务竞争；清理结果只记日志，不把 `done / stopped / failed` 改写成另一种终态。10 分钟网络与任务等待上限到点返回 `LOGIN_TIMEOUT`，所有出口均注销一次性 channel 并经 `service::finish` 释放资源。Cookie 永不进入 `tasks.params_json`、React、日志、审计或 API 响应。

统一账号绑定是 **fail-closed**：读取 `boss.account_id` 的 DB 错误或持久化值不是合法整数都使任务失败并保留原值，不得折叠成“尚未绑定”后覆盖。只有键不存在才允许首次绑定；账号不一致仍走 `BOSS_ACCOUNT_MISMATCH`，禁止静默换绑。

### 7.6 采集任务

```mermaid
sequenceDiagram
  participant B as "Rust 后端"
  participant Q as "TaskQueue"
  participant L as "BrowserLock"
  participant S as "Python sidecar"
  participant J as "JobService"
  participant SC as "scoring"
  participant D as "SQLite"
  Note over B,Q: start_collection（UI 或 MCP 两阶段确认后）
  B->>Q: reserve 槽位（已占用 → 409 TASK_RUNNING）
  Q->>L: try_acquire(Collection)（忙 → 409 BROWSER_BUSY · 释放槽位）
  Q->>Q: CDP 预检（§4.4 规则 4；外部占用 → 409 CDP_PORT_IN_USE · 逆序释放锁与槽位）
  B->>Q: 插入 tasks 行(queued · params=已保存配置) · 发 task.update · spawn 任务体
  Q->>S: {"type":"collect","keywords","cities","filters","limits","existing_job_ids","chrome_profile","port":9333}
  loop 每关键词 × 城市（随机顺序 · 随机延迟）
    S-->>B: progress{keyword_index, city_index, collected, added}
    S-->>B: log{level, message}
    S-->>B: jobs_batch{items[]（含 boss_job_id）}
    B->>J: upsert_batch（校验 boss_job_id · similarity_key · 薪资解析）
    J->>SC: score(job, ProfileSummary)
    J->>D: ON CONFLICT(project_id, boss_job_id) 刷新可变字段 · 保留 first_seen · 新岗位 is_new=1
    B-->>UI: /ws/tasks task.update · task.log
  end
  alt 用户停止
    B->>S: {"type":"stop"}（stopping）
    S-->>B: done{stats, stopped:true, partial_file?}（已入库不丢失）
  else 完成
    S-->>B: done{stats, partial_file?}
  else 失败
    S-->>B: error{code:"COOKIE_EXPIRED" | "VERIFY_PAGE" | …, detail.partial_file?}
  end
  B->>B: 入库快照中未发出的岗位 · getUserInfo 复核账号并刷新 Cookie 桶
  Q->>L: 释放
  B-->>UI: /ws/tasks task.update{status: done | stopped | failed}
```

`existing_job_ids` 是该方向已入库的 `boss_job_id`（上限 5000）：命中的岗位不再取详情，只回传列表字段，由 Rust 刷新 `last_seen_at` 等可变字段；`max_jobs` 是整次任务的新增上限，`new_job_target` 是单个「关键词 × 城市」组合的目标；`combo_new` 只计本次运行尚未由其他组合发现的新岗位（ADR-024）。`done.partial_file` 与 `WorkerError` 的 `error.detail.partial_file` 都指向方向工作区内的 `crawl_partial.json`：sidecar 在正常、停止和异常收尾时统一 flush，并保存未发出岗位、待补详情与 cards；Rust 始终通过 `load_partial` 校验工作区边界、普通文件、64 MB 上限与 JSON 结构后入库。校验或入库失败只追加日志，不覆盖原始失败原因；已验证的快照路径保留供续采。失败任务即使部分岗位已入库仍为 `failed`，`stats` 可含 `ingest / partial_file / pending_details`，不得改成 `done`。被停止时 sidecar 以 `done{stopped:true}` 应答；超过 `STOP_REPLY_DEADLINE`（15 s）仍未应答 → `failed(STOP_TIMEOUT)` 并结束 sidecar，下次任务重新拉起（已登记的 Chrome 保留供接管）。

**断点续采（M1，P1）**：`POST /api/tasks/collection/process-partial {file?, project_id?}`（PRD F-02-05）。Rust 解析 `file`（用户输入不可信）：缺省即方向工作区的 `crawl_partial.json`；给了则须是相对 HOME 的路径且落在方向工作区内——绝对路径 / 越界 / 结构或大小不合法 → 400 `VALIDATION`，文件不存在 → 404。随后沿用采集的登录态门控（补详情要打开详情页）与 §8.2 时序，下发 `{"type":"process_partial","id":"process-partial-<task_id>","file","chrome_profile","port"}`（不要求配置里有关键词 / 城市，入库仍按配置的黑名单与评分口径）。sidecar 先回传快照里详情完整的岗位（Rust 即时入库），再补 `pending_details`；整单处理完 → `done` 不带 `partial_file` → Rust 删除快照；被停止或仍有待补 → sidecar 重写快照并带 `partial_file` → Rust 保留，可再次续采。任务 `kind` 仍为 `collection`，`params.mode = "process_partial"`，审计 `collection.process_partial`。

粗评分在入库时执行一次（输入含该方向**已确认档案**的画像——M2 起在同一连接闭包内读取，没有已确认项即按无档案评分）；档案项发生任何变更后，由 `RescoreScheduler` 去抖 500 ms 对该方向全部岗位重评一次（ADR-013，§7.8）。

### 7.7 浏览器锁冲突

```mermaid
sequenceDiagram
  participant X as "页面写工具（打招呼 / 换微信）"
  participant L as "BrowserLock"
  participant Y as "采集任务"
  X->>L: try_acquire(PageWrite)
  alt 采集 / 登录持锁
    L-->>X: Err(BUSY)
    X-->>X: 返回 409 BROWSER_BUSY · 不点击 · 不排队 · 不创建预览票据
  else 空闲
    L-->>X: Guard
  end
  Y->>L: try_acquire(Collection)
  alt 页面写持锁
    L-->>Y: Err(BUSY)
    Y-->>Y: 409 · 提示"页面动作执行中，请稍后"
  end
```

### 7.8 简历上传到档案确认

```mermaid
sequenceDiagram
  participant U as "用户"
  participant UI as "渲染进程"
  participant B as "Rust 后端"
  participant P as "Pi（resume-match）"
  participant M as "MCP 工具层"
  U->>UI: 上传 resume.pdf（拖拽 / 点选）
  UI->>UI: 前置校验（扩展名 · 不超过 10 MB）
  UI->>B: POST /api/resumes（multipart，字段 file）
  B->>B: 取文本 → 定版本号 → 先入库再落盘 → 审计 resume.upload
  B-->>UI: ResumeView（version · text_chars · needs_ocr）
  alt Pi 就绪 · WS 已连接 · 仍在上传时的方向
    UI->>B: POST /api/agent/prompt "/skill:resume-match"（每次上传只自动尝试一次）
  else 未就绪 / 已切方向 / 服务端未受理
    UI-->>U: 档案页显示「开始解析」按钮
  end
  B->>P: prompt
  P->>M: get_resume(content_mode=text)
  M-->>P: 简历文本（不超过 200 KB）
  P->>M: upsert_profile_items(items[]：kind · label · detail · source_quote)
  M->>M: 在原文定位 source_quote → source_ref · 签发 pending 票据
  M-->>UI: 确认卡片「解析简历档案 → 新增 N 项」
  U->>B: POST /api/confirmations/:id/approve
  P->>M: upsert_profile_items（同参 + confirmation_id）
  M->>M: 按当前库重规划 → 写入 status=pending · 审计 · profile.updated
  U->>UI: 档案页审阅（编辑 / 合并 / 拆分 / 拒绝 / 全部确认）
  UI->>B: POST /api/profile/items/confirm {ids[]}（运行时令牌，无票据）
  B->>B: status=confirmed · 审计 · profile.updated · 安排去抖重评
  B->>B: 500 ms 后全库重评（500 行一块，只写回有变化的行）
  B-->>UI: WS profile.updated{reason:rescore} · jobs.updated{reason:rescore}
```

```mermaid
sequenceDiagram
  participant U as "用户"
  participant UI as "渲染进程"
  participant P as "Pi（resume-match 流程 C）"
  participant M as "MCP 工具层"
  participant B as "Rust 后端"
  U->>UI: 岗位页「分析新增」或对话里点名岗位
  UI->>P: 预填消息发送 / 直接对话
  P->>M: search_jobs（每批不超过 20）· get_profile（只含已确认项，带 ref）
  P->>M: get_job × N
  P->>M: save_job_assessments(assessments[]：verdict · covered[] · gaps · risks · reasons)
  M->>M: 逐条校验（岗位属于本方向 · covered 只认已确认档案）· 签发一张 pending 票据
  M-->>UI: 确认卡片「保存岗位评估 × N」（未通过的条目列为警告）
  U->>B: POST /api/confirmations/:id/approve
  P->>M: save_job_assessments（同参 + confirmation_id）
  M->>B: jobs.agent_assessment_json · 审计 agent.assessment.save
  B-->>UI: WS jobs.updated{reason:assessment}（抽屉显示「Agent 评估」）
  P->>M: set_candidate_status(job_id · status · note?)
  M-->>UI: 确认卡片「加入候选」/「更新候选状态」（非法迁移直接 400，不出卡片）
  U->>B: approve
  P->>M: set_candidate_status（同参 + confirmation_id）
  M->>B: candidates 表 · 审计 candidate.set
  B-->>UI: WS jobs.updated{reason:candidate}
```

**实现说明（M2）**：

- **触发**：Web 在上传成功、Pi `ready`、`/ws/agent` 已连接且仍在上传时的方向时自动发送 `/skill:resume-match`（每次上传只自动尝试一次）；服务端 `disposition` 为 `started` / `queued` 才算受理。其余情况（未就绪、已切方向、连接断开、未受理）保留待解析状态并在档案页显示「开始解析」按钮。技能正文已由扩展内联进系统提示（§5.7），即使 `/skill:` 在 RPC 模式下不展开，模型也能按同一技能执行——这一点尚待真实 Pi 验证（§16）。
- **`get_resume`**：`version` 缺省取最新版本；`content_mode=text` 返回 `{resume, text, chars, truncated}`（≤ 200 KB），`meta` 只返回 `ResumeView`。
- **`upsert_profile_items`**：只接受简历来源。每项的 `source_quote`（10–2000 字）由服务端在该版本提取文本里做空白不敏感定位，生成 `source_ref {resume_id, version, start, end}`（UTF-8 字节偏移），不信任 Agent 自报的定位。定位不到、批内同类型同标题重复、含联系方式或字段不合法的项**逐条拒绝**并在预览警告与结果的 `rejected[{index, reason}]` 中报告，其余项照常写入（部分接受）；全部被拒 → 400 且不签发票据。同一 `resume_id + kind + label` 的待确认项被重写（计入 `updated`），已确认 / 已拒绝的项不动并计入 `skipped`——因此重新解析不会悄悄改动用户已审过的内容。预览标题「解析简历档案 → 新增 N 项」中的 N = 新建 + 重写。重放时按**当前库**重新规划：预览之后用户若已审过同键项，以重放时的判定为准。
- **`confirm_profile_items`**：只在用户于对话中明确点名要确认的项时调用；档案页的确认是用户自己的 REST 操作（运行时令牌），不需要票据。两条路径最终都调用 `items::set_status`。
- **档案写入的收尾**（`mutate_hook`）：每次写入审计一条 `profile.item.<via>`（`create / update / confirm / reject / merge / split`），发布 `profile.updated{reason: <via>, counts}` 让档案页刷新，并安排一次去抖重评。简历批量写入按「新建」「重写」各审计一条、各发一次事件。
- **重评**（`RescoreScheduler`）：每方向一个代号计数，500 ms 窗口内的多次变更合并为一次；到期后按「采集配置 + 已确认画像」对全库岗位重新打分，500 行 / `with_conn`，只写回评分四列（分数 / 理由 / 置信度 / 等级）有变化的行，因此可与采集入库交错、可中断重入。`changed > 0` 才审计 `profile.rescore` 并发布 `profile.updated{reason:"rescore"}` 与 `jobs.updated{reason:"rescore", inserted:0, updated:<changed>, rejected:0}`。调度器记住每个方向上次完成时的输入，输入未变（例如画像没有实际变化）则跳过；同一方向的重评串行；应用关闭前 `flush` 把待处理的方向立即执行完。重评是派生工作：失败只记日志，不影响档案写入的结果。
- **画像摘要**（`GET /api/profile/summary`、粗评分的 `ProfileSummary`）：技能 = 已确认的 `skill` 标签（录入顺序，忽略大小写去重）；年限 = `basic_info.detail.years`（多条取最大），没有则按已确认工作经历的起止月数求和 / 12（`YYYY-MM` / `YYYY-MM-DD`，「至今」按当前月；无法识别或结束早于起始的区间不计）；学历 = 已确认教育项 `detail.degree`（缺省用标签）里的最高级别。接口在没有已确认项时返回 `null`；粗评分侧技能 / 年限 / 学历三者全空即按无档案口径。年限推导是启发式，摘要卡对用户可见，可通过补录 `basic_info.years` 修正。
- **评估持久化**（`save_job_assessments`）：每批 1–20 条、一张票据；每条 `verdict ∈ recommend | review | skip`，`covered` 必须是 `get_profile` 返回的 `[P-<id>]` 且仍为已确认，`reasons` 1–2 条，`gaps` / `risks` 各 ≤ 3 条，`to_confirm` ≤ 10 条，单条文本 ≤ 500 字；`model` 取当前 Pi 模型、`assessed_at` 由服务端填写。未通过的条目只拒该条（`rejected[{index, reason}]`），全部被拒 → 400 且不签发票据。评估只作参考：不改变粗评分、排序与采集（PRD §10-5）。
- **候选**（`set_candidate_status` 与 `PUT /api/jobs/:id/candidate` 共用 `candidates::put`）：一次一个岗位；迁移必须沿 §10.7 的状态机，非法迁移 400 `VALIDATION`（带 `from / to / reachable`），MCP 预览阶段就校验、不出卡片。备注 ≤ 500 字、单行：省略保持不变，空白表示清空。

### 7.9 定制简历证据链

```mermaid
sequenceDiagram
  participant P as "Pi（tailor-resume）"
  participant M as "MCP 工具层"
  participant E as "evidence"
  participant B as "REST"
  participant U as "用户（UI）"
  P->>M: get_job · get_profile（仅 confirmed）
  P->>M: save_resume_suggestions(job_id, jd_requirements?, items[])（确认）
  M->>E: validate_suggestion_items · 服务端生成稳定 suggestion_item_id
  M->>M: JD 引用逐字核对 · resume_suggestions status=draft · revision（重新保存 +1 并清空审阅层）
  U->>B: GET /api/jobs/:id/suggestions
  U->>B: PUT /api/suggestions/:id/decisions {revision, decisions:[{item_id, decision, edited_text?}]}
  B->>E: review_decisions（approved 逐条复核：safe · 文本自评估以来未变 · 绑定仍已确认）
  B->>B: decisions_json · status=reviewed（整单原子）
  alt 某条 risk=needs_confirmation，或用户编辑过文本
    U->>B: "我确认这段经历属实" → POST /api/profile/items（source=conversation · source_ref=会话消息）
    U->>B: POST /api/profile/items/confirm
    U->>B: POST /api/suggestions/:id/items/:item_id/rebind {revision, profile_item_ids}
    B->>E: 重评 → risk=safe · 决定回到 pending（须重新接受）
  end
  P->>M: get_resume_suggestions(suggestion_id 或 job_id)
  M-->>P: 最新 revision + items + decisions + risk + status（服务端审阅结果）
  P->>M: save_tailored_resume(job_id, suggestion_id, suggestion_revision, content_blocks[] · suggestion_item_id?, expected_revision?)（确认）
  M->>M: 建议须已 reviewed · 同版本 · 同岗位 · expected_revision 规则
  M->>E: validate_content_blocks（prev=None，全部严格：事实型块绑定 confirmed · 建议来源块 approved + safe · 文本等于批准文本）
  M->>E: build_evidence_snapshot（证据 + 建议来源 + 文本哈希）
  M->>M: 渲染 Markdown → tailored/<resume_id>-<公司>-<职位>-resume.md · tailored_resumes(revision, snapshot)
  U->>B: PUT /api/tailored/:id {revision, content_blocks}
  B->>E: validate_content_blocks（prev=上一版：未变块豁免、其余严格）· revision 不匹配 → 409 REV_CONFLICT
```

M3 已实现（`backend/src/evidence`、`resumes::{suggestions,tailored}`、`mcp::tools::resumes`、`api::rest::{suggestions,tailored}`；测试见 §14.2 M3 验收表）。与上图早期设想的差异：审阅决定不再调用 `validate_suggestion_items`，而是 `review_decisions` 只复核被 `approved` 的条目；编辑文本或 rebind 后该条回到 `pending`，必须重新明确接受；「我确认这段经历属实」建档后要先确认档案项再 rebind。

### 7.10 模拟面试

```mermaid
sequenceDiagram
  participant U as "用户"
  participant UI as "渲染进程"
  participant B as "Rust 后端"
  participant X as "扩展 bossagent.ts"
  participant P as "Pi（mock-interview）"
  participant M as "MCP"
  U->>UI: 岗位抽屉「模拟面试」→ 配置弹窗（技术面 · auto · 8 题 · 基于简历）
  UI->>UI: 固定岗位并预填 /skill:mock-interview 提示词，由用户发送
  UI->>B: POST /api/agent/prompt（消息末尾带岗位引用行 + pinned_job_id）
  B->>P: prompt
  P->>M: get_job · get_profile
  P->>M: create_interview(job_id, mode, difficulty, question_target, plan_json)
  M->>B: 预览：岗位属当前方向 · 方案合法 · 当前 Pi 会话已知且无 active 面试
  M-->>UI: 确认卡片（模式 · 难度 · 题量 · 维度与权重，不含题纲）
  U->>UI: 批准
  P->>M: create_interview（同参 + confirmation_id 重放）
  M->>B: consume 票据 → interviews::create（再查一次，部分唯一索引兜底）
  B-->>UI: interview.update（active，绑定当前 Pi 会话）→ 对话页面试横幅
  P->>X: message_end(assistant「【第1题】…」)
  X->>X: interview-turn.mjs 拆段 → pi.appendEntry
  Note over P,B: Pi 先通知扩展、再通知 RPC 订阅者：条目先于 message_end 到达
  P-->>B: entry_appended customType=bossagent.interview_turn（version 1 · text · segments）
  P-->>B: message_end(assistant，同一条消息) → 路由器取走条目
  B->>B: apply_effects → capture::record：只认当前方向 + 当前 Pi 会话的 active 面试
  B->>B: interview_messages(interviewer · question · 1)
  B-->>UI: interview.update → 横幅「技术面 · 第 1/8 题」
  U->>UI: 作答
  UI->>B: POST /api/agent/prompt
  B->>B: message_end(user) → 去掉岗位引用行 → candidate · answer · 1
  P-->>B: assistant「【点评】…【追问】…」→ 一条目两段（summary · followup）
  U->>UI: 提示 / 下一题 / 跳过
  UI->>B: POST /api/interviews/:id/action（kind = hint / next / skip / finish）
  B->>B: 校验（active · 绑定在当前 Pi 会话 · 已出题）→ 提示 / 跳过写 system 行
  B->>P: prompt（系统提示，固定前缀，不会被记为回答）
  U->>UI: 结束面试
  B->>P: prompt（系统提示：面试到此结束）
  P->>M: get_interview(interview_id)（重读问答，含题纲）
  P->>M: finish_interview(interview_id, report_json)
  M->>B: 预览：面试 active · 绑定当前 Pi 会话 · 报告对照库内事实校验 · Rust 计算总分
  M-->>UI: 确认卡片（各维度评分 · 总分）
  U->>UI: 批准
  P->>M: finish_interview（同参 + confirmation_id 重放）
  M->>B: consume → interviews::finish（重校验，预览后又问了题则 409）
  B->>B: 写 interviews/<id>-<safe公司>-<safe职位>-report.md → completed · report_json · report_path
  B-->>UI: interview.update（completed，带总分）→ 横幅「报告已生成」→ 面试页
```

**创建与完成只走 MCP 两段确认**（M5；§8.5 的票据规则不变，`announce_resolved(consumed)` 先于领域调用——其后的领域失败只留一行 consume 审计，没有 `interview.create` / `interview.finish` 审计行）：

| 步骤 | 做法 |
|---|---|
| `create_interview` 预览 | 参数规范化（结果即票据参数，指纹取完整的规范参数；预览里的 `params` 是不含题纲的精简展示）→ Agent 当前 Pi 会话已知（未知 → 503 `PI_UNAVAILABLE`，先于岗位查找）→ 岗位属于当前方向（404）→ `plan_json` 合法 → 当前 Pi 会话没有 `active` 面试（409 `INTERVIEW_ACTIVE`）。只读，不出库，非法输入不出票 |
| `create_interview` 重放 | `confirm.consume`（方向 / 岗位作用域 / 指纹 / 时效）→ `interviews::create`：在 `interview_lock` 内先核对 `current_project` 与当前 Pi 会话，按当前库再查一遍 → 以 `active` 入库并绑定**此刻**的 Pi 会话 id（不是预览时的）→ 发 `interview.update`、审计 `interview.create`。「先查后插」之间的并发创建由部分唯一索引兜底；会话 / 方向切换后的复核保证切换窗口内的旧绑定行最终中止（§6.6、§6.7、§7.3） |
| `finish_interview` 预览 | 面试属于当前方向且仍 `active`、绑定的 Pi 会话仍是当前会话（否则 409 `ACTION_DISABLED`）→ `validate_report(Preview)` → 出票并给出各维度评分与总分 |
| `finish_interview` 重放 | 先取面试所属岗位作为票据作用域（`job_id_of`）→ `confirm.consume` → `interviews::finish`：在 `interview_lock` 内再次核对 active 与绑定会话，然后 `validate_report(Consume)` → 渲染 Markdown → 写文件 `<工作区>/interviews/<id>-<safe公司>-<safe职位>-report.md`（`.tmp` + rename）→ 置 `completed` 并写 `report_json` / `report_path` / `ended_at`（`UPDATE … WHERE status='active'`）。文件写失败时面试仍是 `active`，Agent 可以重试；只有 `completed` 的面试带报告与路径 |

**方案 `plan_json`**（Agent 拥有内容，`interviews::plan` 只管形状与约束；`mode ∈ comprehensive | technical | behavioral | hr | project_deep_dive`、`difficulty ∈ auto | basic | advanced | pressure`、`question_target ∈ {6, 8, 10}`）：

- `dimensions` 5–12 个（AC-08-2）：`key` 匹配 `^[a-z][a-z0-9_]{0,39}$` 且唯一，`name` 非空单行 ≤ 40 字，`weight` 为 1–100 的整数且合计必须等于 100。
- `outline` 恰好 `question_target` 条：`dimension` 必须是上面出现过的 `key`，`topic` 非空 ≤ 200 字；`based_on_resume` 缺省 `true`。`outline` 是给 Agent 续问用的题纲，**只经 MCP `get_interview` 回给 Agent**（上下文被压缩后靠它继续出题），REST / 界面拿不到。
- 规范化后的 JSON 入库为 `plan_json`，同时是票据指纹的来源；出票前与重放时各解析一次。

**报告 `report_json`**（Agent 拥有内容，`interviews::report` 在预览与 consume 两处拿库内事实核对；字段错误的 `details.field` 是完整路径，如 `report_json.questions[2].weaknesses[0].evidence[1].quote`）：

- `dimensions`（必填）与方案维度的 `key` 集合相同：`score` 为 1–5 的整数，`comment` 非空 ≤ 500 字。
- `questions`（必填）与库内**已问题号集合**相同（多、少都拒绝；≤ 30 条，题号不重复）：`highlights` / `reference_points` 为可省略的字符串数组（各 ≤ 20 条、每条 ≤ 500 字）；`weaknesses[].point` 非空 ≤ 300 字（每题 ≤ 10 条不足），其 `evidence[]`（每条不足 ≤ 5 个）取 `source ∈ answer | profile | to_confirm`——`answer` 必须带 `quote`，且空白折叠后出现在本场任一回答里（否则 422 `EVIDENCE_MISSING{reason: quote_not_in_answer}`）；`profile` 必须带 `ref`（接受 `12` / `P-12` / `[P-12]`，规范化为 `[P-n]`），且是同方向**已确认**的档案项（否则 422 `EVIDENCE_NOT_CONFIRMED`，`details` 带 `profile_item_ids` 与 `question_no`）；`to_confirm` 不要求引用，界面显示「待确认」。
- `jd_gaps`（必填，可为空数组；≤ 30 条）：`jd_quote` 逐字出自岗位 JD（复用 `resumes::suggestions::check_quote`，空白折叠后比较）；`status ∈ covered | gap | not_applicable`，`not_applicable` 必须带 `reason`（AC-08-3）。
- `improvements` / `resume_suggestions`（必填，可为空数组）为字符串数组（各 ≤ 20 条、每条 ≤ 500 字）。
- 预览与 consume 的唯一差别：逐题点评与已问集合不一致时，预览是 400（报告写错了），consume 是 409 `REV_CONFLICT{reason: asked_changed}`（预览之后又问了题，Agent 须用 `get_interview` 重读后再出票）。
- **总分只由 Rust 计算**：`round(Σ weight_i × score_i / 100 × 20)`，范围 20–100；Agent 传入的 `total_score` 一律忽略。总分**不入库**，列表、详情与 `interview.update` 里的 `total_score` 都由 Rust 用库里的 `report_json` 与 `plan_json` 现算（`aborted` / `active` 为 `null`）。
- Markdown 报告（`render_markdown`）：标题（公司 · 职位 · 模式 · 难度 · 日期）、总分、维度表（维度 / 权重 / 评分 / 评语）、逐题点评（题干取自库内 `question` 行；亮点 / 不足 / 参考要点；证据标注来源）、JD 缺口表、改进建议、简历建议。

**界面侧的动作**（REST，§9.2；都与创建 / 完成 / 自动中止共用 `interview_lock` 串行）：

| 动作 | 前置 | 写行 | 发给 Agent 的提示（`n` = 库内最后题号） |
|---|---|---|---|
| `POST /api/interviews/:id/action` `{kind: "hint"}` | 已出题 | `system / hint`，题号 `n` | `[BossAgent 面试：提示] 请就当前这一题给出提示：以【提示】开头，点一下思路即可，不要直接给出答案。` |
| 同上 `{kind: "next"}` | 已出题 | 无 | `[BossAgent 面试：下一题] 用户请你不要再追问，直接以【第{n+1}题】提出下一题。` |
| 同上 `{kind: "skip"}` | 已出题 | `system / skip`，题号 `n` | `[BossAgent 面试：跳过] 用户跳过了当前这一题，请不要点评它，直接以【第{n+1}题】继续。` |
| 同上 `{kind: "finish"}` | 无 | 无 | `[BossAgent 面试：结束] 面试到此结束：请按 mock-interview 技能用 get_interview 重读本场问答、生成报告并调用 finish_interview（需要用户确认）。` |
| `POST /api/interviews/:id/abort` | `active` | 无（问答保留，不出报告） | 无；`active → aborted`，审计 `interview.abort{reason: user}` |
| `POST /api/interviews/:id/to-suggestions` | `completed` 且报告含简历建议，Agent 运行在当前方向的会话里，当前 Pi 会话没有任何 active 面试 | 无 | `请按 tailor-resume 技能，依据这场面试的报告（get_interview，面试 id {id}）里的简历建议，为该岗位生成简历建议草案：调用 save_resume_suggestions（需要用户确认）。` + 岗位引用行 |

- 快捷动作的校验顺序：404（他方向 / 不存在）→ 409 `ACTION_DISABLED`（面试已不在进行中，或面试绑定的不是当前 Pi 会话）→ 提示 / 下一题 / 跳过还没出过题 → 409 `ACTION_DISABLED` → 写系统行 → `pi.prompt`。Agent 正在输出 → 409 `WRITE_IN_PROGRESS`，此时刚写的系统行被删掉（没有发出去的指令不是用户做过的动作）。`interview_lock` 持有到 Pi 接受提示为止（Pi 只负责收下消息，回话是之后的事）。`kind` 取 `hint | next | skip | finish`（去首尾空白后区分大小写），其余 400。面试保持 `active`，直到 `finish_interview` 的票据被 consume；「结束面试」只是请 Agent 生成报告，报告仍要用户在确认卡片上批准。
- 「转入简历建议」不通过时：他方向 / 不存在 → 404；面试未完成或报告没有简历建议 → 400；Agent 未在当前方向的会话里运行 → 503 `PI_UNAVAILABLE`；当前 Pi 会话存在任何 active 面试 → 409 `ACTION_DISABLED`，不下发提示词也不写审计，须先结束或放弃该面试（这条提示刻意不带 `[BossAgent` 前缀，若直接发送会被普通用户消息捕获规则记成 active 面试的回答）。Agent 正在输出 → 409 `WRITE_IN_PROGRESS`。`interview_lock` 持有到 `pi.prompt` 接受，防止校验与发送之间创建 / 完成 / 放弃插队。通过即把提示词交给 Pi，审计 `interview.to_suggestions{job_id, suggestions, disposition}`（这里的 `disposition` 是 Pi 的受理结果 `started` / `queued`），接口固定返回 `{disposition: "dispatched"}`；草案只能由 Agent 经 `save_resume_suggestions`（两段确认）生成，审阅流程与 M3 相同。
- 面试创建、每次捕获写入、快捷动作、完成、中止之后都向方向广播 `interview.update`（载荷是整份 `InterviewSummary`，§9.3）。

### 7.11 默认招呼

```mermaid
sequenceDiagram
  participant U as "用户"
  participant M as "MCP / REST 入口"
  participant X as "PlatformWriteExecutor"
  participant C as "CookieBucket · 统一账号"
  participant L as "BrowserLock"
  participant W as "WebDriver"
  participant Q as "MqttPublisher"
  participant D as "attempts · throttle · audit"
  participant H as "history"
  Note over M,X: 预览阶段：不持执行器锁或浏览器锁等待用户
  M->>X: preview(send_greeting, job_id, channel=page|mqtt)
  X->>X: 岗位存在且 live_status!=closed · breaker（page：send+page_write；mqtt：send）· 间隔 · 每日上限
  X->>C: 当前方向 Cookie 就绪 · wapi getUserInfo 核对统一账号
  Note over X,C: 明确账号不一致 → BOSS_ACCOUNT_MISMATCH · 熔断主 scope（send）· 不创建票据；核验未完成 → 本地错误 · 不熔断
  alt channel=page
    X->>L: try_acquire(PageWrite) → 立即释放；忙则 409
  end
  M-->>U: 预览{目标 · boss_job_id · 通道 · 影响} · confirmationId（指纹含 channel）
  U->>M: UI REST approve 后：MCP replay / REST execute
  Note over X,D: 执行阶段：全局执行器串行；最终检查后再占锁
  X->>X: approved 票据 · 指纹 · closed / 账号 / Cookie / 熔断 / 额度再校验
  X->>D: 创建 reserved（本地失败可释放）
  alt channel=page
    X->>L: try_acquire(PageWrite) → 失败则票据作废 · 409 · 无平台 I/O
    X->>W: debuggerAddress 附加已登记实例（无 → LOGIN_REQUIRED）· 列表页导航（query + city）· encrypt_job_id 定位卡片 → 点击 → waitForChatButton 对齐
    X->>W: 页面上下文 getUserInfo（execute/sync）→ 与 boss.account_id 比对
    alt 账号不一致（页面会话 ≠ boss.account_id）
      X-->>M: BOSS_ACCOUNT_MISMATCH · released（无外发）· 不点击 · 熔断 send
    end
    alt 继续沟通 / 已沟通
      W-->>X: already_greeted（未越过尝试点）
      X->>D: released · 不占间隔或每日额度 · upsert conversations(greeting_sent_at) · 审计
    else 立即沟通且本地准备全部完成
      X->>D: 事务预占间隔 + 当日招呼额度 · 持久化 attempted（greeting_click）
      Note over X,W: 尝试点 = 真实点击“立即沟通”前；此后不可撤销预占
      W->>W: Actions 点击 · 平台默认文本
      X->>H: getGeekFriendList（HTTPS）核验会话已创建 · upsert conversations
      X->>D: message_verified / unverified / rejected · 审计
    end
    X->>L: 释放
  else channel=mqtt
    X->>Q: CONNECT → CONNACK
    alt CONNECT / CONNACK 失败（未到尝试点）
      X->>D: released · 释放间隔
    else CONNACK 成功
      X->>D: 事务预占间隔 + 当日招呼额度 · 持久化 attempted（greeting_publish）
      Note over X,Q: 尝试点 = PUBLISH 前；此后崩溃或未知也保留预占
      X->>Q: PUBLISH(QoS1) → PUBACK
      X->>H: getGeekFriendList 核验 · upsert conversations
      X->>D: message_verified / unverified / rejected · 审计
    end
  end
  M-->>U: 结果卡片（already_greeted / message_verified / unverified / rejected）
```

通道由 `send_greeting.channel` 选择（默认 `page`），进入票据指纹与预览；页面通道不可用时，只能在**尚未越过尝试点**时结束本次执行并由用户重新预览选择 `mqtt`。点击 / PUBLISH 后发生超时、失联、结果未知或进程崩溃，均不得改换通道、重新点击或自动重试。`already_greeted` 不论来自页面按钮态还是 `getGeekFriendList`，都 upsert `conversations`（`boss_remote_id` · `greeting_sent_at`），保证后续 `send_message` 不会陷入 `CONVERSATION_NOT_FOUND`（PRD §6.5）。页面动作的身份校验对象是**将要点击的浏览器会话**，而非本地 Cookie 桶：尝试点前经 WebDriver `execute/sync` 在页面上下文请求 `getUserInfo`，与 `boss.account_id` 不一致 → `BOSS_ACCOUNT_MISMATCH`，不点击、attempt `released`（无外发，不扣额度），并按主 scope（`send`）熔断（PRD F-10-05 / F-10-10 / AC-10-22：明确身份不一致一律熔断，直到用户人工解除）。账号核验**未完成**（网络失败、桶未就绪）与本地 `COOKIE_NOT_READY` / `COOKIE_EXPIRED` / `LOGIN_REQUIRED` 只引导刷新登录态，不记作平台 `rejected`，也不因此触发熔断；熔断 scope 矩阵见 §11.6。

**M4 已实现（`messaging::preview` + `messaging::execute`，2026-12-06）**。上图是设计视图，落地时的顺序与用词如下（`greeting_page.rs` 8 例、`greeting_mqtt.rs` 6 例，全部打进程内 mock）：

1. 预览（不持执行器锁）：岗位存在 → 未关闭 → 节流预检（只读）→ 熔断 → **`already_greeted` 在预览阶段就判定**（本地 `greeting_sent_at` 已有 → 直接返回结论，不出票）→ Cookie 桶就绪 → `getUserInfo` 核对账号 → 页面通道 `try_acquire(PageWritePreview)` 后立即释放（忙 → 409，不出票）→ 出票。节流与熔断的先后与上图相反：节流被拒时不读熔断键，二者都不出票，结果等价。票据 `preview` 即 §9.4 契约 `{action, title, target{job_id, company, title, boss_job_id, aligned}, params, channel, impact, warnings}`：`params` 就是进入指纹的规范化参数（招呼也带 `text` = 服务端常量），`impact` 以「这将真实发送到 BOSS 直聘：经…通道向「公司 · 职位」…」开头，`warnings` 按情况含「招呼内容为服务端固定话术，不可自定义」「消息一经发送无法撤回」「岗位缺少平台 encrypt_job_id：发送后无法按好友列表核验，将进入「待核对」」「岗位投递状态未知，可能已关闭」。
2. 执行：等执行器锁（上限 110 s，超时 409 `WRITE_IN_PROGRESS`，票据保持已批准）→ 消费票据 → 岗位 / 关闭 / 熔断 / Cookie / 账号再校验 → **T1**：只读节流检查 + 写入 `reserved` 尝试行（此时**不写**节流键；被拒 → 429 / `DAILY_LIMIT`，票据已消费、无尝试行）。
3. 页面通道：`try_acquire(PageWrite)`（忙 → `released` + 409 `BROWSER_BUSY`）→ `page::attach`（没有已登记实例 → `LOGIN_REQUIRED`；ChromeDriver 不可用 → `CHROMEDRIVER_UNAVAILABLE`）→ `greet::open`（导航 + 页面守卫）→ 页面身份探针 → `greet::before`（`wait_for_card` 按 `encrypt_job_id` 定位岗位卡片并点开：列表里找不到 → `job_card_not_found`，仅凭「标题 + 公司」兜底命中、无法确认是目标岗位 → `job_card_not_located_by_id`，卡片点不动 → `job_card_click_failed`，右侧详情面板未加载完或不是目标岗位 → `detail_panel_misaligned`，四种都拒绝点击（AC-10-10）；岗位缺少 `encrypt_job_id` → `no_encrypt_job_id`）→ 读「立即沟通」按钮（没有按钮 → `chat_button_missing`；文案精确等于「继续沟通 / 已沟通 / 聊过 / 继续聊」→ `released + already_greeted`，同时写 `greeting_sent_at`，AC-10-9；未知、缺失或仅前缀相似文案 → `chat_button_text_unknown`，不信任脚本单独返回的 `alreadyGreeted`；按钮不可用 → 409 `ACTION_DISABLED{reason:"chat_button_disabled"}`；没有定位标记 / 没有可点击坐标 → `chat_button_no_locator` / `chat_button_not_clickable`；除 `ACTION_DISABLED` 外都是 `PLATFORM_UNAVAILABLE` + `released`，不熔断）→ **T2**（一个事务：`reserved → attempted` + `attempt_point = greeting_click` + 写 `throttle.last_send_ts` 与当日计数）→ Actions 点击「立即沟通」（3 s 内弹出招呼语弹窗时，只点弹窗里带标记的「发送」，按平台默认文本发送）→ 页面守卫 → 好友列表核验（≤ 3 次 × 500 ms，按 `encrypt_job_id` 找到 → `completed + verified`，即 `greeting_verified`；找不到 / 拉取失败 / 岗位没有 `encrypt_job_id` → `needs_manual_review + unverified`，不熔断）。
4. MQTT 通道：wt2 / token → 好友列表（岗位已在其中 → `released + already_greeted`；拉取失败 → `released`，原因 `friend_list_failed`；读满 5 页仍有更多且未找到 → `PLATFORM_UNAVAILABLE{reason:"friend_list_truncated"}` + `released`，不得把未知当成未沟通；已找到时不受截断影响）→ 目标取自岗位卡片（缺 → `PLATFORM_UNAVAILABLE`，`released`）→ CONNECT / CONNACK（失败 → `released`，原因 `mqtt_connect_failed`）→ **T2**（`greeting_publish`，同事务读回 `AttemptRow`，平台写之前不再另开数据库读取点）→ `PUBLISH`（QoS1，文本为服务端常量 `DEFAULT_GREETING_TEXT`，在预览里展示）→ PUBACK → 好友列表核验（同上）；PUBACK 带拒绝码 → `completed + rejected` 并熔断 `send`；没有 PUBACK → `unverified`。
5. T3 结算写尝试终态、`conversations.greeting_sent_at`（及好友列表带回的 HR 姓名 / 职位）、审计 `platform.write`，并发 `attempt.update`（任务总线）与 `conversation.update`（Agent 总线）。

### 7.12 发送单条消息

```mermaid
sequenceDiagram
  participant P as "Pi / UI"
  participant M as "MCP / REST 入口"
  participant X as "PlatformWriteExecutor"
  participant V as "validate_outgoing"
  participant H as "history"
  participant D as "attempts · throttle · audit"
  participant Q as "MqttPublisher（mqtt）· WebDriver（page）"
  P->>M: send_message(job_id, text, channel=mqtt|page)
  M->>V: 1–200 字 · 单行 · 无 URL / 链接 / 电话 → 失败 VALIDATION
  M->>X: 预览：会话存在（本地；refresh 时 getGeekFriendList）· live_status!=closed · 账号 / Cookie · 熔断（mqtt：send；page：send+page_write）· 间隔
  M-->>P: 预览{全文 · 目标 · 通道 · confirmationId}（指纹含全文 + channel）
  Note over P: 用户编辑文本 → 新预览 · 旧票据由服务端置 rejected(superseded)
  P->>M: UI REST approve 后：MCP replay / REST execute
  M->>X: 等待执行器互斥量（上限 = MCP timeout · 超时 409 WRITE_IN_PROGRESS）· approved 票据 · 最终检查
  X->>H: 读本地历史（窗口 ≥ reserved_at − 5min）：同目标同文本已存在 → already_sent · released（不占间隔 · 落 chat_messages delivery_state=already_sent）
  X->>D: 创建 reserved（本地失败可释放）
  X->>Q: CONNECT → CONNACK（mqtt）· 附加会话并页面身份探针（page）
  alt CONNECT / CONNACK 失败（未到尝试点）
    X->>D: released · 释放间隔 · 不熔断
  else 身份不一致（权威 getUserInfo / 页面探针 · 未到尝试点）
    X->>D: released · 释放间隔 · 熔断 send（BOSS_ACCOUNT_MISMATCH · 无外发）
  else 就绪
    X->>D: 同一事务：预占最小间隔 · 持久化 attempted（mqtt：message_publish / page：message_send_click）+ text_hash · 建 chat_messages pending 行
    Note over X,Q: 尝试点 = PUBLISH / 点击“发送”前；此后崩溃或未知也保留间隔
    X->>Q: PUBLISH(QoS1) → PUBACK（mqtt）· 输入文本 + 点击发送（page）
    X->>H: 轮询 ≤3 次 × 500ms 精确核验（发送方 + 目标 + 文本）
    alt 命中
      H-->>X: message_verified
    else 未命中
      H-->>X: unverified（不释放额度 · 不重发 · 黄色提示 · 不熔断）
    else PUBLISH / 点击本身返回 code 7 / 37 · 验证页
      H-->>X: rejected（不释放额度）→ 熔断 send
    else 尝试点后历史拉取 401 / 403 / 429 / 超时
      H-->>X: unverified（不记 rejected · 不熔断）
    end
    X->>D: chat_messages(delivery_state · confirmation_id · text_sha256) · verified / rejected→completed；unverified→needs_manual_review · 审计
  end
```

PUBACK 不是送达证明（PRD F-10-05）。`rejected` 只来自 PUBLISH / 点击本身的明确平台业务响应（code 7 / 37、验证页）；尝试点之后的历史拉取遇到 401 / 403 / 429 / 超时一律 `unverified`，不记 `rejected`、不熔断；身份错误统一 `BOSS_ACCOUNT_MISMATCH`（尝试点前 attempt `released`，尝试点后 attempt `completed + rejected`；两种情况均熔断主 scope，附录 C）。`CONNECT` / `CONNACK` 失败若发生在 PUBLISH 前，可标记 `released` 并释放间隔；一旦开始 PUBLISH，后续任何失败都只能落 `unverified` 或 `rejected`，不得重建会话重发或切换通道。`chat_messages.pending` 行与 `attempted` 同事务创建；启动对账把 attempt 已为 `needs_manual_review` 的 `pending` 行置 `unverified`（§10.7）。`already_sent` 只匹配同目标、时间 ≥ `reserved_at − 5 min` 的历史条目，避免昨天的“好的，谢谢”让今天同文本永远 `already_sent`。页面通道 `channel: page` 是与 MQTT 并列的正式通道（附录 D 脚本），共用同一确认 / 执行器 / 预占 / 节流 / 熔断流程，只是尝试点为 `message_send_click`，不再称为“备选”。

**M4 已实现（2026-12-06）**。与上图的差别和落地细节（`message_mqtt.rs` 9 例、`message_page.rs` 5 例、`messaging_preview.rs` 4 例）：

- 外发校验在解析入口参数时完成（`WriteArgs::parse` → `validate_outgoing`，400 `VALIDATION`），MCP 在预览出票之前就拒绝非法文本，非法输入拿不到票据。规范化参数 `{job_id, channel, text}`（文本去首尾空白）进入指纹；界面「编辑并重新预览」用新文本再预览，服务端把同方向同岗位同动作的旧票据（含已批准）置为 `rejected(superseded)`。
- 预览与执行都会先做**前置同步**（`ensure_conversation`：好友列表里按 `encrypt_job_id` 找到 → 平台有本地无则补建；两边都没有 → 404 `CONVERSATION_NOT_FOUND{job_id, hint:"send_greeting"}`；Cookie 桶未就绪 → `COOKIE_NOT_READY`）。`already_sent` 窗口为 300 秒：同一会话、同一 `text_sha256`、`not_sent` / `rejected` 的行不算；平台写留下的行按本地尝试的 `reserved_at`，同步来的行按平台时间，时间无法判定的行按窗口内处理（宁可拦住重复发送）。命中时把该行标为 `already_sent` 并直接返回结论——预览阶段不出票，执行阶段（票据已消费）不开尝试行。
- **T1**（`reserve`）只做只读节流检查并写 `reserved` 行；节流键在 **T2** 才写入。消息只预占最小间隔，不占每日招呼额度。
- MQTT 通道：账号 token 缺失 → `COOKIE_NOT_READY{reason:"token_missing"}`；wt2 取 `get/wt`，失败或为空退回 Cookie 里的 wt2（缺失 → `COOKIE_NOT_READY{reason:"wt2_missing"}`）→ 好友列表（拉取失败 → `released`，`{reason:"friend_list_failed"}`；读满 5 页仍有更多且未找到 → `released + PLATFORM_UNAVAILABLE{reason:"friend_list_truncated"}`，不误报无会话；完整读取后确实没有该岗位 → `released + CONVERSATION_NOT_FOUND`）→ 收件人取自好友项（`uid` + `encryptBossId`）→ CONNECT / CONNACK（失败 → 502 `PLATFORM_UNAVAILABLE{reason:"mqtt_connect_failed"}`，`released`，不熔断）→ T2（`message_publish`；同一事务写入外发 `chat_messages` 行并读回 `AttemptRow`：`delivery_state=pending`、`content=''`、`text_sha256`、`confirmation_id`、`source` = `agent_draft`（MCP）/ `user`（UI），随后不再另开数据库读取点）→ `PUBLISH`（QoS1）→ PUBACK → `historyMsg` 精确核验（本人 → 目标、文本逐字相同；≤ 3 次 × 500 ms）。PUBACK 带业务拒绝码 → `completed + rejected`、错误码 `PLATFORM_REJECTED`、熔断 `send`（原因 `publish_rejected:<code>`）、消息行 `rejected`；没有 PUBACK → `needs_manual_review + unverified`（`{verify:"publish_unknown", reason:"no_puback"}`）。
- 页面通道：`message::open`（聊天页）→ 页面守卫 → 页面身份探针 → `message::before`（`open_chat_page` 按 `boss_job_id` / `encrypt_job_id` 对齐并点开会话列表项——**只认 id 命中**，仅凭「标题 + 公司」文本兜底命中的列表项无法确认收件人，一律拒绝（`PLATFORM_UNAVAILABLE{reason:"chat_item_not_located_by_id"}`）；读得到对话头部时核对是目标岗位；等输入框与发送按钮，缺失 → `PLATFORM_UNAVAILABLE{reason:"chat_input_missing"}`；以上都是 `released`）→ T2（`message_send_click`）→ `type_and_send_chat`（输入文本 + 点击发送，这是唯一会写页面的脚本）→ 页面守卫 → 核验：先在好友列表里按 `encrypt_job_id` 定位收件人（岗位没有 `encrypt_job_id`、找不到或拉取失败 → `unverified`，不熔断），再以 `historyMsg` 精确核验 → `message_verified`。核验通过的外发行采用平台条目的时间，正文（脱敏后）由之后的历史同步按 `text_sha256` 认领时补齐（§10.2）。
- 点后落在安全验证页 → `completed + rejected`，熔断 `send` 与 `page_write`；点击前落在验证页 → `released`，同样熔断这两个 scope。

### 7.13 熔断与解除

```mermaid
sequenceDiagram
  participant Z as "mqtt · history · webdriver"
  participant BR as "CircuitBreaker"
  participant S as "settings 表"
  participant B as "Rust 后端"
  participant UI as "渲染进程"
  participant U as "用户"
  Z-->>B: 验证页（VERIFY_PAGE）· PUBLISH / 点击返回 code 7 / 37（rejected）· 明确身份不一致（BOSS_ACCOUNT_MISMATCH）——按 §11.6 矩阵映射 scope
  Note over Z,B: unverified · COOKIE_EXPIRED · COOKIE_NOT_READY · LOGIN_REQUIRED · CDP_PORT_IN_USE · 账号核验未完成 不触发熔断
  B->>BR: trip(scope, reason)
  BR->>S: 持久化 breaker.<scope>.open=true · .reason · .tripped_at
  B-->>UI: /ws/tasks breaker.tripped{scope, reason, tripped_at}（全局事件）
  UI->>U: 顶部横幅 · 对应 scope 的平台写预览禁用（M4 最小面板可查看 / 解除；完整设置 UI 在 M6）
  Note over B: 重启应用 → 读 settings → 仍为 open
  U->>UI: 最小熔断面板 / 设置 → 沟通克制 → 查看该 scope 触发原因 → 解除
  UI->>B: POST /api/settings/breaker/reset {scope}
  B->>BR: reset(scope)
  BR->>S: breaker.<scope>.open=false（保留原 reason / tripped_at 供审计）
  B->>B: 审计（解除 · 原 reason）
  B-->>UI: WS breaker.reset
```

**M4 已实现（`zhipin::breaker` + `messaging`，2026-12-06）**：两个 scope `send` / `page_write` 持久化为 settings 键 `breaker.<scope>.open` / `.reason` / `.tripped_at`（Managed，只能经 `POST /api/settings/breaker/reset {scope}` 解除，写审计 `breaker.reset` 并发 `breaker.reset{scope, was_open}`）；`trip` 幂等——已打开时只返回「未新开」，不重写、不发事件。启动时从 settings 装载，重启不自动解除。`GET /api/health` 的 `breaker` 与 `task.snapshot.breaker` 是同一份快照 `{send:{open, reason, tripped_at}, page_write:{…}}`。预览与执行终检按 §11.6 矩阵检查涉及的 scope（主 scope 在前），任一打开 → 503 `BREAKER_OPEN{scope, reason, tripped_at}`，不发票据 / 不执行；因此 `send` 打开会拦住招呼与消息的两条通道，`page_write` 打开会拦住所有页面通道动作与换微信。M4 实际会写入的 `reason`：`verify_page`（点前 / 点后落在安全验证页）、`page_identity_mismatch`（页面身份探针与绑定账号不一致）、`account_mismatch`（`getUserInfo` 与 `boss.account_id` 不一致，预览与执行终检都会触发）、`publish_rejected:<code>`（MQTT PUBACK 业务拒绝码）。界面：`Settings → BreakerPanel` 查看两个 scope 的状态并解除；所有页面顶部的 `PlatformWriteBanners` 在任一 scope 打开时显示红色横幅与「去设置」。`breaker_reset.rs`（跨重启仍 open、解除后恢复与审计）与 `fault_matrix.rs` / `identity_mismatch.rs`（哪些失败熔断、哪些不熔断）覆盖。
### 7.14 换微信

```mermaid
sequenceDiagram
  participant U as "用户"
  participant M as "MCP / REST 入口"
  participant X as "PlatformWriteExecutor"
  participant L as "BrowserLock"
  participant W as "WebDriver"
  participant D as "attempts · throttle · audit"
  M->>X: 预览：会话 · live_status!=closed · 账号 / Cookie · page_write 熔断
  X->>L: try_acquire → 立即释放（忙则 409 · 不创建可执行票据）
  M-->>U: 预览{目标 · 影响} · confirmationId
  U->>M: UI REST approve 后：MCP replay / REST execute
  M->>X: 等待执行器互斥量（超时 409 WRITE_IN_PROGRESS）· approved 票据 · 最终检查 · try_acquire
  X->>D: 创建 reserved（本地失败可释放）
  X->>W: debuggerAddress 附加已登记实例（无 → LOGIN_REQUIRED）· 打开聊天页 /web/geek/chat · 按 boss_job_id 对齐会话 · 页面身份探针（不一致 → BOSS_ACCOUNT_MISMATCH · released · 熔断 page_write）
  W->>W: read_exchange_state → cards=before
  alt before>0（卡片数 > 0）
    W-->>X: already_exchanged
    X->>D: released · 无适用额度 · upsert conversations(wechat_exchange_state=exchanged) · 审计
  else 按钮 disabled / 本地准备失败
    W-->>X: error ACTION_DISABLED / PLATFORM_UNAVAILABLE（不重试）
    X->>D: released
  else 点击条件满足
    X->>D: 持久化 attempted（exchange_click；换微信无消息间隔 / 招呼额度预占）
    Note over X,W: 尝试点 = 真实点击“换微信”前；越过后保留 attempt 审计且不重试
    W->>W: 点击"换微信" → 等待 .exchange-tooltip → 点击"确定"
    W->>W: 等待 read_exchange_state.cards > before（≤15s）
    W-->>X: exchange_verified / unverified / rejected
    X->>D: verified / rejected→completed；unverified→needs_manual_review · upsert conversations(wechat_exchange_state) · 审计
  end
  X->>L: 释放
```

`already_exchanged` 的判定是**可靠聊天区域内的结构化卡片数 > 0**（不依赖按钮是否仍存在；普通“交换微信”文本与 document 范围兜底均不算）；读状态脚本统一为附录 D 的 `read_exchange_state`（返回 `{cards, cardsReadable, button_present, button_enabled}`），三个分支都 upsert `conversations.wechat_exchange_state`。第一次真实点击后，无论确定弹窗、卡片计数或 WebDriver 会话随后是否异常，都不得再次点击、重建会话重试或改换通道。验证页 / 平台拒绝 / 明确身份不一致（预检权威用户信息或页面探针）触发 `page_write` 熔断；`unverified` 不熔断，进待核对（只能经页面计数人工核验）；本地 Cookie 未就绪只在尝试点前返回登录引导、不熔断。

**M4 已实现（2026-12-06，`wechat_page.rs` 12 例）**：换微信只有页面通道（`channel: mqtt` → 400 `VALIDATION`；MCP 工具没有通道参数）。预览与执行的前置同步、账号 / Cookie / 熔断（只查 `page_write`）检查同 §7.12；`already_exchanged` 在本地 `wechat_exchange_state` 已是 `exchange_verified` / `already_exchanged` 时于预览阶段直接返回、不出票。T1 写 `reserved` 行但不占任何节流额度（`Quota::Exchange`）。页面步骤：`wechat::open`（聊天页导航 + 页面守卫）→ 页面身份探针 → `message::open_conversation`（按 id 对齐并打开目标会话，只认 id 命中）→ `read_exchange_state`：卡片数读不到 → `PLATFORM_UNAVAILABLE{reason:"exchange_state_unreadable"}`；**卡片数 > 0 → 不点击**，`released + already_exchanged`，会话行记 `already_exchanged`；没有按钮 → `PLATFORM_UNAVAILABLE{reason:"exchange_button_missing"}`；按钮不可用 → 409 `ACTION_DISABLED{reason:"exchange_button_disabled"}`（`released`，会话行记 `failed`）；页面上已有未处理的弹层 → 不点（`PLATFORM_UNAVAILABLE{reason:"exchange_popup_unexpected"}`，弹层里的「确定」只能确认本次点击引出的内容）；按钮没有可点击的坐标 → 不点。全部就绪 → **T2**（`exchange_click`）→ Actions 点击「换微信」（只按 `read_exchange_state` 打在命中元素上的标记定位，不在整页里按文本找）→ 5 秒内出现确认弹层时只按弹层脚本给出的标记选择器点其中的「确定」→ 页面守卫 → 轮询 `read_exchange_state`（每 500 ms，上限 15 秒）：卡片数超过点击前 → `completed + verified`（`exchange_verified`，会话行记 `exchange_verified` 并写时间）；期限内没有增加 → `needs_manual_review + unverified`（`{verify:"exchange_cards_not_increased", before, after}`，会话行记 `unverified`）；点击后落在安全验证页 → `completed + rejected`、熔断 `page_write`、会话行记 `failed`；点击未发出或等卡片期间读不到页面状态 → `unverified`，不重试。会话保持到动作结束才关闭（换微信要在这个会话里等卡片）。「在浏览器中查看」（`browser::focus`）与换微信同属 M4b：见 §8.3 与 §9.2。

---

## 8. 并发与资源所有权

### 8.1 tokio 任务模型

| 资源 | 模型 |
|---|---|
| HTTP / WS 连接 | 每连接一个 tokio 任务；`/ws/agent` 按 `project_id` 过滤，`/ws/tasks` 不按方向过滤；慢消费者触发 `Lagged` → 要求快照 |
| SQLite | `Db{Mutex<Connection>}` 单连接；所有调用经 `spawn_blocking`；WAL 允许并发读但本项目仍串行化，换取简单的隔离保证 |
| Pi 进程 | 一个 stdout reader 任务（分帧）+ 一个 `mpsc<String>` writer 任务（写 stdin）+ 一个 exit watcher |
| Python sidecar | 同上三任务 |
| EventBus | 方向 Agent 事件与全局任务事件各一个 `tokio::sync::broadcast`，容量 2048、序号各自独立；消费者滞后返回 `Lagged(n)` |
| 平台写 | `PlatformWriteExecutor` 全局单例（`tokio::sync::Mutex`）串行执行；仅在 execute 阶段持锁，preview 与用户等待期间不占锁。execute 需等待互斥量（如 MQTT 消息撞上持锁 ≤60 s 的页面写），等待上限 = 本次调用的 MCP timeout；超时 → 409 `WRITE_IN_PROGRESS`，票据保持 `approved` 可稍后重试 |
| 子进程结束 | Windows `taskkill /pid <pid> /t /f`（Chrome 实例可能派生子进程） |

禁止：在任何 `await` 之间持有 `std::sync::Mutex` 跨越 DB 调用；在 Pi reader 任务中做阻塞 IO。

### 8.2 串行任务队列

```mermaid
stateDiagram-v2
  [*] --> queued
  queued --> running
  running --> stopping: "stop 请求"
  stopping --> stopped: "sidecar 确认停止 · 已入库保留"
  stopping --> failed: "15 s 内未确认 STOP_TIMEOUT"
  running --> stopped: "优雅停止完成"
  running --> done
  running --> failed
  stopped --> [*]
  done --> [*]
  failed --> [*]
```

| 项 | 规则 |
|---|---|
| 单槽 | `TaskQueue` 持有 `Option<RunningTask>`；`start_collection` / `start_process_partial` / `start_login` / `ocr` 先 `reserve()` 预占槽位（预占令牌 `TaskSlot`，任务终结时释放），已占用 → `409 TASK_RUNNING`（PRD F-02-03、AC-02-5）。空闲 watch 覆盖 reservation 到 `TaskSlot::drop` 的完整生命周期；`wait_idle` 先订阅再检查，供退出等待，不作为排队机制 |
| 启动时序 | ADR-023：`reserve 槽位 → lock.try_acquire → CDP 预检（§4.4 规则 4）→ 插入 tasks 行(queued) → 发 task.update → spawn 任务体`；同步路径上任一步失败按逆序释放已占资源并立即返回 409 / 503，不留下空 `queued` 行、不发事件 |
| 持久化 | `tasks` 表一行；`status` 实时更新；`stats_json` 在终态写入（采集失败时也带已入库累计 `ingest`；`error_code` 取值见附录 C） |
| 启动对账 | 上次进程遗留的 `queued / running / stopping` 一律改为 `failed(TASK_ORPHANED)` 并写完成时间与审计；不自动续跑、不复用旧 sidecar 句柄 |
| 日志 | 环形缓冲 2000 行 + 方向工作区 `logs/tasks/<task_id>.log`；`GET /api/tasks/:id/logs?since=n` 增量；实时增量经 `/ws/tasks` 的 `task.log` 事件（不设 SSE 端点） |
| 超时 | 登录 10 分钟（sidecar 自报 `LOGIN_TIMEOUT`，Rust 以同上限兜底）；采集 / 断点续采 6 小时硬上限 → `failed(TIMEOUT)`；Rust 硬上限到达时先发 stop，再有界结束 sidecar，下次任务由 `ensure_sidecar` 重新拉起（sidecar 自报超时不重启；已登记 Chrome 保留供接管）；sidecar 已退出 → `failed(SIDECAR_EXITED)`；sidecar 输出累计 ≥ 100 行不可解析 → 发 stop 并以 `failed(SIDECAR_PROTOCOL)` 结束并重启 sidecar |
| 停止 | `POST /api/tasks/:id/stop` 或 `POST /api/tasks/current/stop` → `stopping` → sidecar `{"type":"stop"}` → `done{stopped:true}`；已入库岗位不丢失（AC-02-3）；空闲或任务已终结时幂等 `200 {stopping:false, task:\|null}`；应用退出另走 `POST /api/system/shutdown`（ADR-023）。停止应答期限 `STOP_REPLY_DEADLINE` = 15 s：超时 → `failed(STOP_TIMEOUT)` 并结束 sidecar，下次任务由 `ensure_sidecar` 重新拉起（已登记的 Chrome 保留供接管）；登录 / 采集不自动重试 |
| 归属 | 任务携带 `project_id`；切换方向后任务继续在后台，UI 显示"任务属于：A"（PRD §3.1） |
| 事件 | `/ws/tasks` 广播 `{seq, task_id, project_id, status, payload}`；使用全局任务 seq，切方向不影响投递。Rust 的 sidecar 事件订阅容量 256；主接收与终态 drain 遇 `Lagged(n)` 均立即 `failed(SIDECAR_EVENT_LOST)` 并重启 sidecar，不得仅告警后继续——可能缺失的 `jobs_batch` / `cookies` / 终态不能被当作成功 |
| 锁 | 锁在启动请求路径上同步 `try_acquire`（调用方立即得到 409 `BROWSER_BUSY`，ADR-007），得到的 `LockGuard` **移入任务体**随其生存、由任务守卫在终结时释放（§8.3）；队列结构本身不存锁（ADR-023） |

### 8.3 全局浏览器互斥锁

```mermaid
stateDiagram-v2
  [*] --> Free
  Free --> Held: "try_acquire(owner) 成功"
  Held --> Free: "LockGuard drop / 任务终结"
  Held --> Held: "login 存活期间续租"
```

`BrowserLock = Mutex<LockState{owner: Option<Owner{kind, task_id, project_id, acquired_at, lease_expires_at?}>>}>`；登录、采集、页面写与页面写预览**全部使用非阻塞 `try_acquire()`**，忙即 409，不存在 `acquire().await` 排队路径。`LockKind` 共六种用途（序列化为 snake_case）：`login` · `collection` · `page_write` · `page_write_preview`（M4）· `focus`（M4，「在浏览器中查看」）· `project_delete`；只有登录带租约，其余 `lease_expires_at` 为 `null`。RAII `LockGuard` 在 drop 时释放并广播 `browser_lock.released`。登录锁的初始租约为 10 min，任务存活时续租；登录完成、取消、超时与进程崩溃均由任务守卫释放或对账，不允许任务仍运行而锁已独立过期。登录 / 采集任务的锁在**启动请求路径上**获取（占槽 → `try_acquire` → CDP 预检 → 落库 → 事件 → spawn，ADR-023），随后 `LockGuard` 移入任务体；`TaskQueue` 结构本身不存锁，启动路径早期失败按逆序释放。

**"谁阻塞谁"表**（ADR-007；PRD §3.0、§6.5）：

| 当前持锁者 | 请求者 | 行为 |
|---|---|---|
| 采集任务 | 登录 | 409 `BROWSER_BUSY` |
| 采集任务 | 打招呼 / 发消息 / 换微信 | 409，不点击、不排队（`details.holder.kind = collection`） |
| 登录任务 | 采集 | 409 |
| 登录任务 | 打招呼 / 发消息 / 换微信 | 409 |
| 页面写（招呼 / 消息 / 换微信） | 采集 / 登录 | 409 |
| 页面写 | 另一个页面写（任何方向） | 409（一次只执行一个岗位的一条写动作；锁是全局的，不按方向并行——正常情况下到不了这里，执行器先把它串行化） |
| 页面写 | 预览阶段的检查 | `try_acquire(PageWritePreview)` 成功后立即释放，预览不持锁 |
| 任意其它持有者 | 预览阶段的检查 | 409 `BROWSER_BUSY`，**不创建可执行票据** |
| 页面写 | 另一个方向的「在浏览器中查看」 | 409 `BROWSER_BUSY`，不排队、不新开标签 |
| **同方向**的页面写 | 「在浏览器中查看」（M4） | **不互斥**：不取锁，只把已有的聊天页 / BOSS 页面标签带到前台，不新开标签、不触碰页面（用户此刻最需要看到窗口；读到持有者与 CDP 调用之间不原子，但此时并发的只可能是几百毫秒后才开始驱动浏览器的登录 / 采集） |
| 登录 / 采集 / 另一次切换 | 「在浏览器中查看」（M4） | 409 `BROWSER_BUSY` |
| 任意 | 开发期只读探针（M4，仅 `cfg(dev)` 构建注册路由） | 探针按 `page_write` 用途持锁直到报告生成；忙 → 409，不排队 |
| 无 | 任意 | 获取 |

规则：
1. 预览阶段与执行阶段各 `try_acquire` 一次；执行阶段失败 → 作废凭证、不发送（PRD F-10-06）。M4 落地：预览阶段的锁冲突不出票；执行阶段的锁冲突发生在 T1 之后——尝试行写 `released`（`details.reason = browser_busy`）、不扣额度、票据已消费、零平台 I/O、不熔断，用户需重新预览（票据不保持「已批准」；保持已批准的只有执行器等待超时 `WRITE_IN_PROGRESS`）。
2. 锁冲突一律 **不自动排队**，由用户稍后重新发起。
3. 页面动作不得中途接管采集中的 Chrome；只有采集结束并释放锁后，页面动作才可通过 `debuggerAddress` 附加到该已登录实例（PRD §6.5）。
4. "沟通中"是岗位业务状态，不占锁。

### 8.4 发送节流与持久化熔断

| 组件 | 规则 | 持久化 |
|---|---|---|
| `Throttle` | 招呼 / 消息共用账号级最小尝试间隔（默认 60 s，键 `throttle.min_interval_s`，用户可写 30–3600）；全局每日新招呼尝试上限（默认 10，键 `throttle.daily_greetings`，用户可写 1–50，**只约束招呼**）；按 BOSS 账号跨所有方向合并计数；换微信不占这两项额度但仍走全局执行器与浏览器锁。M4 落地：节流键在 T2 才写入，T1 只做只读检查；检查 / 提交在 `zhipin::throttle`，预占时把被覆盖的旧值记进 `reservation_json`，供「补录为未发送」精确退还 | `settings`：`throttle.last_send_ts`（语义为最近已尝试时间）、`throttle.greeting_count.<yyyy-mm-dd>`（Managed）；同时写 `platform_write_attempts` |
| `CircuitBreaker` | 两路：`send`（MQTT 发送 · MQTT 招呼 · 页面消息 / 招呼的发送类失败）与 `page_write`（浏览器页面动作）；触发条件见 PRD F-10-10 与 §11.6 矩阵；`open` 时对应平台写在预览阶段与执行终检都拒绝（503 `BREAKER_OPEN{scope, reason, tripped_at}`）；M4 写入的 `reason`：`verify_page` · `page_identity_mismatch` · `account_mismatch` · `publish_rejected:<code>` | `settings`：`breaker.send.*`、`breaker.page_write.*`（各有 `open / reason / tripped_at`，Managed）；重启不自动解除；解除只经 `POST /api/settings/breaker/reset`（审计 `breaker.reset`） |

预览与执行**双校验**：岗位 `live_status`、统一账号、Cookie、间隔 / 上限 / 熔断在预览阶段与执行阶段各检查一次；执行阶段失败 → 作废凭证且不产生平台写。`PlatformWriteExecutor` 在执行时持久化 `reserved`（T1：只读检查节流，尚不写节流键）；真实点击或 PUBLISH 前，以同一事务把行改为 `attempted` 并写入间隔和相应每日额度（T2，`commit_attempt`；消息同时建 `chat_messages` 外发行：`delivery_state=pending`、`content=''`、`text_sha256`、`confirmation_id`、`source` = `agent_draft`（MCP）/ `user`（UI），并在提交前读回完整 `AttemptRow` 交给后续流程，平台写之前不再另开数据库读取点）。全局执行器是 `tokio::sync::Mutex<()>`，等待上限 110 s（小于 Pi MCP 工具超时 120 s），超时 → 409 `WRITE_IN_PROGRESS` 且票据保持已批准；它只串行化平台写本身，与浏览器锁无关（MQTT 通道不取浏览器锁）。

**保守预占与崩溃对账（ADR-017）**：
1. `reserved` 只表示本地执行准备；真实尝试点前的校验失败、锁失败、页面未对齐、身份不一致、MQTT CONNECT / CONNACK 失败或 `already_*` 可改为 `released`，并释放尚未生效的预占。M4 落地：因为节流键在 T2 才写入，点前失败**没有东西需要退还**——`released` 只是尝试行终态（`result` 记 `already_*` 或 `error_code` 记原因）；唯一需要真正退还预占的是「补录为未发送」（见第 3 条）。
2. 尝试点分别为：页面招呼真实点击“立即沟通”前（`greeting_click`）、MQTT 招呼 PUBLISH 前（`greeting_publish`）、消息 PUBLISH 前（`message_publish`）、页面消息点击“发送”前（`message_send_click`）、换微信真实点击“换微信”前（`exchange_click`）。MQTT 通道的顺序固定为 CONNECT → CONNACK → 持久化 `attempted` → PUBLISH。越过后无论结果为 verified / unverified / rejected / unknown，都不得释放该动作适用的预占；招呼 / 消息保留最小间隔，招呼同时保留当日额度。换微信无这两项额度，但其 attempted 记录同样不可撤销。
3. 启动时把遗留 `reserved` 对账为 `released`；遗留 `attempted` 标为 `needs_manual_review`，保留全部额度并禁止自动重试；attempt 已为 `needs_manual_review` 的 `chat_messages.pending` 行置 `delivery_state=unverified`。UI 引导用户先到平台人工核对，再到“待核对”列表（`GET /api/attempts?status=needs_manual_review`）经 `POST /api/attempts/:id/resolve {result: verified | not_sent}` 显式补录：`verified → completed`；`not_sent → completed` 并释放该条预占（不熔断）。M4 落地（`messaging::reconcile` / `resolve`，`messaging_reconcile.rs` / `attempts_rest.rs`）：启动对账只处理没有 `attempted_at` 的 `reserved`（→ `released`，`error_code = PROCESS_RESTARTED`，关联消息行 `not_sent`）与越过尝试点的 `attempted`（→ `needs_manual_review + unverified`，`detail.reason = attempted_unfinished`，关联消息行 `unverified`），每条写审计 `attempt.reconciled` 并发 `attempt.update`；已经在待核对的行不动。补录只接受 `needs_manual_review` 的尝试（其它状态 → 400）：`verified` → `completed + verified`，会话行按动作推进（招呼写 `greeting_sent_at`、消息写 `last_message`、换微信记 `exchange_verified`——换微信无法离线核验，信任用户），消息行标 `message_verified`（已有平台时间则保留），随后尽力同步一次平台历史以认领该行并补齐正文；`not_sent` → `completed + not_sent`，按 `reservation_json` 精确退还本条的节流键，消息行 `not_sent`；若消息已被权威历史核验为 `message_verified` 则返回 409 `REV_CONFLICT`，attempt 保持待核对且不退款。旧换微信 attempt 仍可补录终结自身：只有不存在更晚且已越过尝试点的 exchange 记录且会话仍是其留下的 `unverified` 时才把会话回到 `none`，已有交换事实或较新的点后记录均保留，较新的点前 `released` 行不妨碍清理；`verified` 不回退更晚的交换时间。并发 / 重复补录只能终结与退款一次。两种补录都写审计 `attempt.resolve`（`result` 为 `verified` / `not_sent`），不发平台请求、不熔断。
4. preview、用户审阅与等待 approve 期间不得持执行器锁或浏览器锁；平台通道已绑定票据指纹，越过尝试点后不得换通道。

### 8.5 确认票据

| 项 | 规则 |
|---|---|
| 存储 / 恢复 | `ConfirmationStore{HashMap<Id, Ticket>}` 内存态（ADR-008）；后端进程重启丢失 → 410 → UI“已过期，请重新发起”。渲染进程刷新 / WS 重连 / 事件淘汰不丢服务端票据：`GET /api/confirmations?project_id=` 返回 open（pending / approved 且未过期）票据；前端幂等水合并保留 resolution / tombstone，迟到 GET / Created 不得把已 resolved 卡片恢复为 pending。平台写卡片以票据悉出的 `origin` 为执行入口的唯一权威，内存 Map 只缓存参数；缓存缺失时从水合票据的 `preview` 重建，未知 / 缺失 origin 保守按 `agent`；消息正文不写 `sessionStorage`。平台写的 attempted 记录另持久化 |
| `Ticket` | `{id, action, project_id, job_id?, origin: ui\|agent, status, fingerprint, reject_reason?, expires_at, text_sha256?, preview}`；`origin` 由 preview 入口签发（REST = `ui`，MCP = `agent`，通用非平台 MCP issue 同样默认 `agent`），并随 `to_value` 进入 open list、Created、approve / reject 与恢复响应；`status = pending / approved / rejected / consumed`，过期由 `expires_at` 派生；M4 起带 `preview`（§9.4 预览契约，平台写另有 `channel`），Agent 总线发 `confirmation.created` / `confirmation.resolved{id, action, status, result, reason, detail}` |
| 指纹 | `SHA-256(canonical_json({action, project_id, params}))`，键排序、无空白；`params` 含岗位、消息全文、`channel`（PRD §4.5）——改通道即新指纹。M4 平台写的 `params` 恒为 `WriteArgs::canonical()` = `{job_id, channel[, text]}`（招呼的 `text` 是服务端常量话术），REST 与 MCP 共用同一份规范化 |
| 状态机 | `pending → approved → consumed`；`pending → rejected`；服务端补充：同一 `(action, project_id, job_id)` 新建 `pending` 时，原子把旧的 `pending / approved` 置 `rejected`（`reject_reason = superseded`，审计），使“编辑即旧票据失效”不依赖客户端；仅 UI 经运行时令牌调用 `/api/confirmations/:id/approve` 或 `/reject` 改状态，Agent 无 approve 能力 |
| 执行 | MCP replay 与 UI REST execute 都只接受已由 UI approve、且 `origin` 与本入口一致的 `approved` 票据，随后一次性 consume（MCP 经 `consume`：只接受 `agent`，校验令牌方向 / 票据方向 / 参数方向、动作、指纹与状态；UI 经 `consume_ui`：只接受 `ui`，运行时令牌层之下没有 `McpScope`，校验票据方向、动作、`job_id`、指纹与状态，ADR-015 / ADR-029——因此 REST execute 必须重传与预览一致的 `channel` / `text`）；来源不符 → 409 `CONFIRMATION_MISMATCH{reason:origin_mismatch}`，票据不消费且零平台 I/O；`pending` replay / execute → 409 `CONFIRMATION_NOT_APPROVED`；`rejected`（含 `superseded`）/ `consumed` / 过期 replay → 410（与 PRD §4.5 一致，审计中可见原因）。reject 立即阻断后续执行，之后原入口 UI execute 或 Agent 重放都是 410 且零平台 I/O |
| TTL / 错误 | 10 分钟；过期 / rejected / consumed / 未知 → 410；缺少 → 428；参数不匹配 / 跨方向 → 409 `CONFIRMATION_MISMATCH` |
| 作用域 | 票据绑定 `project_id` 与发起入口；MCP scope 不得跨方向重放；凭证不可跨岗位复用 |
| 审计 | issue / approve / reject（含 `superseded`）/ consume / expired 均写 `audit_log`；M4 在平台写执行链消费票据时另写 `confirmation.consume`（`result = ok`，`details {channel, via: mcp\|ui}`） |

**M4 票据规则（`ticket_rules.rs`，AC-10-1 / 14 / 16 / 17）**：批准不等于执行——多张票据各等各的 execute；票据绑定「方向 + 岗位 + 动作 + 参数指纹」，换任一维度执行是 409 `CONFIRMATION_MISMATCH` 且票据不作废；执行时被节流拒绝 → 429 且票据作废（不排队）；编辑文本重新预览会取代旧票据（含已批准），只有新票据可执行；批准后岗位关闭 → 409 `JOB_CLOSED`、票据已消费、历史仍可读。

**M5 票据规则（`create_interview` / `finish_interview`，ADR-030）**：两者都是 Agent 起票的通用两阶段写（`origin = agent`，只能经 MCP `consume`）；界面没有创建 / 完成的入口，所以不存在 `ui` 来源的面试票据。票据的 `job_id` 是面试所属岗位（创建 = 参数里的 `job_id`；完成 = consume 之前先用 `interviews::job_id_of` 取——面试不存在或属于别的方向时，在票据校验之前就是 404）。指纹取规范化后的**完整**参数（创建含整份 `plan_json` 与 `outline`，完成含整份 `report_json`）；预览里的 `params` 只是展示摘要（创建 = 模式 / 难度 / 题量 / 维度与权重，不含题纲；完成 = 总分、各维度评分与评语摘要、已点评题号、JD 对照结论与各类条数，不含逐题全文）——重放必须原样重传工具参数，指纹才对得上。预览到 consume 之间库变了（岗位被删、面试已不在进行中、预览之后又问了题）以 consume 时的领域校验为准（404 / 409 / 409 `asked_changed`），票据照常被消费，Agent 须重新出票。

**M6 卡片规则（`mcp::preview_contract` + `chat/confirmationPreview.ts`，PRD F-04-03 / AC-04-8）**：通用确认卡片只认登记过的预览键，所以每张预览出票前先过 `preview_contract::check(&preview, action, job_id)`（`tools::preview_action` 的第一步）：

- 顶层恒为 `{action, title, target, params, impact, warnings[, items]}`：`title` 非空字符串、`impact` 字符串、`warnings` 字符串数组、`items`（可选）对象数组；`action` 必须等于工具的 action。
- `target` 的键集必须**恰好**等于该动作登记的集合（多一个少一个都算违约）：`create_project` = `{name}`（要创建的方向名）；`update_project_config` / `request_login` / `start_collection` / `save_job_assessments` / `confirm_profile_items` = `{project_id, name}`；`upsert_profile_items` 另加 `{resume_id, resume_version, file_name}`；岗位类 `set_candidate_status` / `save_resume_suggestions` / `create_interview` = `{project_id, name, job_id, title, company, salary_text}`，`save_tailored_resume` 再加 `{suggestion_id, suggestion_revision}`，`finish_interview` 再加 `{interview_id}`。标识与版本号是整数、其余是字符串；岗位类预览的 `target.job_id` 必须等于票据的岗位作用域。
- `params` 必须含该动作的必填键、只能带登记过的可选键：`update_project_config` 是六个配置键的任意子集，`start_collection` 六个键齐全；`set_candidate_status` = `{job_id, status[, note]}`；`save_job_assessments` = `{assessments}`；`upsert_profile_items` = `{resume_id, items}`；`confirm_profile_items` = `{ids}`；`save_resume_suggestions` = `{job_id, jd_requirements, items}`；`save_tailored_resume` = `{job_id, suggestion_id, suggestion_revision, content_blocks[, expected_revision]}`；`create_interview` / `finish_interview` = §9.4 的展示摘要（`mode_label` / `difficulty_label` 等服务端标签也在其中）。
- 违约时 `debug_assert!`（测试与调试构建立即 panic）并记一条只含键名的 `warn`，出票不受影响——发布构建里卡片对缺键 / 错型一律容错（未登记的动作回退显示动作名与原始 target / params）。平台写三个动作走 `messaging::preview` 与 `PlatformWriteCard`，不在这张表里。
- 新增写工具或增删预览键要同步三处：`preview_contract.rs`（`contract` 表 + `sample`）、`confirmationPreview.ts`（`KNOWN_ACTIONS` 与按动作的摘要；Rust 测试 `web_card_lists_the_same_actions` 核对两份动作名单一致）与它的 Vitest 样例。

前端只做展示整理：摘要与字段名按动作本地化；影响、警告与逐项内容是服务端文案，原样显示；实际写入条数、覆盖 / 重新生成、总分这类只有服务端掌握的事实不出现在前端拼的句子里（`set_candidate_status` / `upsert_profile_items` / `save_resume_suggestions` / `save_tailored_resume` / `finish_interview` 保留服务端标题，`finish_interview` 的总分取服务端算好的 `total_score`）。票据阶段由 `ticketPhase(status, remaining)` 派生（`pending` / `approved` 且 `expires_at` 已过 → `expired`，过期时间无法解析按未过期处理）：`approved` 显示「已批准，等待 Agent 执行…」，`expired` 显示「已过期，请重新发起」，两张卡片共用；侧栏「对话」徽标 = `pending` 且未过期的票据数（`pendingConfirmationCount`，不在对话页时显示，有待确认票据时每 30 秒重算一次）。

### 8.6 Pi 进程归属

- 每方向一个 Pi 进程；同一时刻只有一个活动实例（切换 = 退出 + 启动，PRD §4.7）。
- Pi 的 env / cwd / token 在启动时固定；运行中不再变更。
- 后台任务（采集 / OCR / 登录）不依赖 Pi；Pi 崩溃不影响任务。

---

## 9. 接口设计

### 9.1 通用约定

| 项 | 约定 |
|---|---|
| 基址 | `http://127.0.0.1:<port>`；JSON；UTF-8 |
| 时间 | ISO 8601，本地时区带偏移（`2026-12-02T09:30:00+08:00`） |
| 分页 | `cursor`（不透明字符串）+ `limit`；响应 `{items, next_cursor}` |
| 鉴权 | `X-BossAgent-Token`（Electron 主进程经 `webRequest` 注入导航、静态资源、REST 与 WS 升级请求，令牌不进 URL / 查询参数；Rust 对每个请求记录 `runtime request method=… path=… ws=… token_header=… origin=…` 日志行以便验证）；`Origin` 必须为渲染进程来源——**打包版渲染进程由 Rust 同源托管**，`Origin == http://127.0.0.1:<port>`（与 `Host` 同源，无 CORS、无预检）；开发模式下进程以 `BOSSAGENT_DEV=1` 启动时白名单追加 `http://localhost:<vitePort>` 与 `http://127.0.0.1:<vitePort>`（打包版忽略该变量，§5.4）；`Host` 必须为 `127.0.0.1:<port>`（防 DNS rebinding）。带令牌但 `Origin` 不在白名单 → 403；无令牌 / 错令牌 → 401（常量时间比较）；`/mcp` 不走此层（§9.4） |
| 错误体 | `{"ok":false,"code":"TASK_RUNNING","message":"已有任务正在运行","details":{}}`；错误码总表见附录 C |
| 写操作 | REST 写由用户在 UI 的显式动作触发（保存审阅决定、确认档案项、编辑定制简历），不需要确认卡片；平台写（招呼 / 消息 / 换微信）无论从 UI 按钮还是 Agent 发起，都走 preview → UI REST approve → MCP replay / REST execute（ADR-015） |

### 9.2 REST API 目录

| 资源 | 方法 · 路径 | 用途 | 写 | 主要错误码 |
|---|---|---|---|---|
| 健康 | `GET /api/health` | 组件状态（db · pi · sidecar · chrome · chromedriver · breaker · env） | 否 | — |
| 环境 | `GET /api/env` · `POST /api/env/recheck` | 环境检测报告 / 重新检测（M6 阶段 C 起含 `worker`：随包 `worker.exe` 或脚本 `worker.py`；随包时 `all_ok` 不看 Python） | 否 | — |
| 方向 | `GET /api/projects` · `GET /api/projects/current` · `GET /api/projects/:id/overview` | 列表 / 当前 / 概览（F-01-04） | 否 | NOT_FOUND |
| 方向 | `POST /api/projects` | 创建（生成工作区、`.pi/mcp.json`、`AGENTS.md`；F-01-01） | 是 | VALIDATION · REV_CONFLICT |
| 方向 | `POST /api/projects/:id/switch` | 切换（重启 Pi，§7.3） | 是 | PI_UNAVAILABLE |
| 方向 | `PATCH /api/projects/:id` · `PUT /api/projects/:id/config` | 重命名 / 更新采集配置（F-01-03 · F-02-02） | 是 | VALIDATION |
| 方向 | `DELETE /api/projects/:id` | 删除（规范化路径校验；AC-01-2）。先占全局任务 reservation，再持 `ProjectDelete` 浏览器锁到 DB / Pi / Chrome / 目录删除结束；活动或启动中任务 → 409 `TASK_RUNNING`，页面写等浏览器工作 → 409 `BROWSER_BUSY`，失败不删除任何资源 | 是 | VALIDATION · TASK_RUNNING · BROWSER_BUSY |
| 登录 | `GET /api/login-state` | `{project_id, status: available\|refresh_recommended\|expired\|missing, account_id, account_bound, cookie_expires_at, cookie_in_memory, can_collect, message, browser: {port, pid, project_id, running}\|null}`；按 `project_id` 取桶，不跨方向回退（F-02-01 · F-09-03） | 否 | NOT_FOUND |
| 任务 | `POST /api/tasks/login` · `POST /api/tasks/collection` · `POST /api/tasks/collection/process-partial`（P1） | 启动串行任务，请求体 `{}`（可选 `project_id`），返回 `running` 视图（§8.2 时序）；外部 Chrome login 为长轮询：3 s 间隔 · 上限 10 min 租约 · stop 可取消，MCP `request_login` 也走此路径；collection 用已保存配置；process-partial 体 `{file?}` = 上次 `stats.partial_file`（缺省方向工作区 `crawl_partial.json`），继续处理快照中未入库岗位 | 是 | 404 NOT_FOUND（process-partial 无快照）· VALIDATION（关键词 / 城市为空；`file` 越界或快照不合法）· TASK_RUNNING · BROWSER_BUSY · CDP_PORT_IN_USE · LOGIN_REQUIRED · 503 SIDECAR_UNAVAILABLE（sidecar 拉不起来，此时不占槽位与锁） |
| 任务 | `POST /api/tasks/login/in-app` | Electron 主进程启动默认扫码登录，体 `{project_id?}`，返回原 `TaskView`；`params` 只含端口、复用标记与 `mode:"in_app"`，不含 Cookie。占槽 / 锁 / CDP 预检 / 10 分钟总超时与外部登录一致 | 是 | TASK_RUNNING · BROWSER_BUSY · CDP_PORT_IN_USE · SIDECAR_UNAVAILABLE |
| 任务 | `POST /api/tasks/login/:id/cookies` | 仅 Electron 主进程使用：体 `{project_id,cookies[]}`，最多 16 项，只收 BOSS 域的 `wt2` / `__zp_stoken__` / `bst` 及可选 `path` / `secure` / `http_only` / `expires_at`；候选值经 `getUserInfo` 验证后交给对应任务的一次性内存 channel，成功响应只有 `{accepted:true}`。跨方向、重复 / 无等待任务、非法或失效候选均拒绝，值不出现在响应 / 日志 / 审计 | 是 | VALIDATION · NOT_FOUND · COOKIE_EXPIRED · NETWORK / BOSS 读错误 |
| 任务 | `GET /api/tasks/current` · `GET /api/tasks/:id` · `GET /api/tasks?limit` · `GET /api/tasks/events?since=<全局seq>` · `GET /api/tasks/:id/logs?since` | 当前 / 指定状态、历史、全局事件补偿与日志增量（F-02-04；实时增量走 `/ws/tasks`，不设 SSE 端点；Electron 主进程以指定状态轮询关闭扫码窗口） | 否 | NOT_FOUND |
| 任务 | `POST /api/tasks/:id/stop` · `POST /api/tasks/current/stop` | 优雅停止指定 / 当前任务：运行中 → `stopping`，空闲或已终结 → 幂等 `200 {stopping:false, task:\|null}`；**只停任务，任何情况下不关闭应用**（PRD F-02-04、AC-02-10；ADR-023） | 是 | NOT_FOUND（指定 id 不存在）· TASK_RUNNING（运行中的是别的任务） |
| 系统 | `POST /api/system/shutdown` | 应用优雅关闭（§5.3 / §7.1；Electron 主进程调用，审计 `app.stop.request`）→ `{stopping:true}` | 是 | — |
| 岗位 | `GET /api/jobs` | `keyword · city · salary_min · salary_max（K）· experience · degree（最低）· score_min · is_new=1 · live_status · candidates_only=1 · first_seen_after/before · sort · limit≤200 · cursor · project_id` → `{items: JobCard[], next_cursor, total}`（与 `search_jobs` 共用 `JobFilter`，仅分页上限不同；AC-06-2） | 否 | VALIDATION · NOT_FOUND |
| 岗位 | `GET /api/jobs/:id` · `GET /api/jobs/:id/related` | 详情 `JobDetail`（卡片 + JD + 福利 + 关联 + `agent_assessment`；查看后清零 `is_new`）/ 仅关联信息（F-06-02）。关联区的 `candidate` 已有；`resumes` 自 M3 起带出该岗位的定制简历摘要 `TailoredSummary[]`（通常 0 或 1 条）；`conversation` 自 M4 起带出该岗位的会话摘要 `ConversationSummary`（会话行 + 最新一条消息预览；没有会话 → `null`）；`interviews` 自 M5 起带出该岗位的面试摘要 `InterviewSummary[]`（最多 20 条，最新开始在前；没有 → `[]`） | 否 | NOT_FOUND |
| 岗位 | `GET /api/jobs/filters/meta?refresh=1` | 筛选项元数据 `{fields, cities, source: boss\|partial\|fallback, fetched_at, cached, stale}`（12 h 缓存；在线失败退回内置表，**永远 200**；F-02-10） | 否 | — |
| 岗位 | `PUT /api/jobs/:id/candidate` · `DELETE /api/jobs/:id/candidate` | UI 加入 / 更新 / 移除候选。体 `{status, note?}` → `CandidateCard`；非法状态迁移 → 400 `VALIDATION{field:"status", reason:"illegal_transition", from, to, reachable}`；删除不是候选的岗位 → 404 | 是 | NOT_FOUND · VALIDATION |
| 岗位 | `GET /api/candidates` | 候选列表（与 `list_candidates` 共用筛选）：`status? · cursor? · limit≤200（缺省 50）` → `{items: CandidateCard[], next_cursor, total}`，最近更新在前（F-06-01「仅候选」的独立入口） | 否 | VALIDATION · NOT_FOUND |
| 岗位 | `GET /api/jobs/export`（P2） | CSV / Excel | 否 | — |
| 简历 | `POST /api/resumes` | 上传（multipart，字段 `file`，≤ 10,485,760 字节，请求体上限 10 MB + 64 KiB；`.md .txt .pdf .docx`；F-03-01）→ `ResumeView`；版本号 = 该方向最大版本 + 1 | 是 | VALIDATION（扩展名 / 大小 / 缺字段 / 非 multipart）· PARSE_FAILED（422：`encrypted` / `corrupt`） |
| 简历 | `GET /api/resumes` · `GET /api/resumes/:id` · `GET /api/resumes/:id/text` | 版本列表（降序）/ 详情 / 提取文本 `{text, chars, truncated}`（≤ 200 KB） | 否 | NOT_FOUND（含他方向） |
| 档案 | `GET /api/profile/items` · `GET /api/profile/items/:id` | 列表（`status? · kind? · cursor? · limit≤200`，缺省 50；`id` 升序，游标 `"<kind>\|<id>"`）→ `{items: ProfileItemView[], next_cursor, counts:{pending, confirmed, rejected}}` / 详情（F-03-04）。每项带 `ref: "[P-<id>]"` | 否 | VALIDATION · NOT_FOUND |
| 档案 | `POST /api/profile/items` | 手动新增（`source=manual`，`source_ref` 记录入人与时间）或"我确认这段经历属实"（`source=conversation`，`source_ref` 须带非空 `pi_session_id` / `message_id`，服务端不核对会话归属、其余键原样保存；F-03-06 · F-07-04，M3 已实现）。`source=resume` 被拒（简历来源只能经解析工具写入）；含联系方式被拒 | 是 | VALIDATION |
| 档案 | `PATCH /api/profile/items/:id` | 编辑 `label? / detail? / proficiency? / status?`；编辑已确认 / 已拒绝项的内容 → 回到待确认；`status` 只允许 `pending` 且只能从 `rejected` 恢复 | 是 | NOT_FOUND · VALIDATION |
| 档案 | `POST /api/profile/items/confirm` · `POST /api/profile/items/reject` | 批量确认 / 拒绝（`{ids}` 1–200，全部须为待确认）→ `{confirmed \| rejected: n, counts}`；每次写入安排去抖重评 | 是 | VALIDATION · NOT_FOUND |
| 档案 | `POST /api/profile/items/merge` · `POST /api/profile/items/:id/split` | 合并（≥ 2 项、同类型、均待确认 → 新待确认项，`source_ref.merged_from[]`，源项删除）/ 拆分（2–10 部分，各自继承来源，`source_ref.split_from`，原项删除） | 是 | VALIDATION · NOT_FOUND |
| 档案 | `GET /api/profile/summary` | 画像摘要 `{counts, skills[], years, education{level, label}, source_item_ids[]}`；没有已确认项 → `null`（F-03-07） | 否 | NOT_FOUND |
| 建议 | `GET /api/suggestions` · `GET /api/jobs/:id/suggestions` · `GET /api/suggestions/:id` | 方向内建议摘要列表 `SuggestionSummary[]`（最近更新在前，审阅页左栏；M3 新增）/ 某岗位当前草案（岗位不属于本方向 → 404，没有草案 → `null`）/ 详情 `SuggestionView`（`jd_requirements` · `revision` · `status` · `items[]`（含生效 `risk` · `decision` · `edited_text` · `effective_text` · `approvable`）· `counts`）。草案只能由 MCP `save_resume_suggestions` 生成，没有 REST 写入口 | 否 | NOT_FOUND |
| 建议 | `PUT /api/suggestions/:id/decisions` | 保存审阅决定（F-07-03）：体 `{revision, decisions:[{item_id, decision, edited_text?}]}`，每条完整描述所涉条目的新状态、未涉及的保持不变；**整单原子**，`approved` 的条目逐条复核。→ 最新 `SuggestionView` | 是 | NOT_FOUND · REV_CONFLICT（`revision` 不符）· EVIDENCE_* · VALIDATION（`avoid` 不可批准 · 未知 `decision` · 条目重复） |
| 建议 | `POST /api/suggestions/:id/items/:item_id/rebind` | 重新绑定证据（F-07-03 / F-07-04）：体 `{revision, profile_item_ids}`（≥ 1 个同方向已确认档案项）→ 生效风险 `safe`、该条决定回到 `pending`（保留编辑文本）；Agent 标 `avoid` 的条目 → 400。→ 最新 `SuggestionView` | 是 | NOT_FOUND · REV_CONFLICT · EVIDENCE_* · VALIDATION |
| 定制简历 | `GET /api/tailored` · `GET /api/tailored/:id` | 列表 `TailoredSummary[]`（`job_id?` 只取该岗位；最近更新在前）/ 详情 `TailoredView`（`blocks[]`（含 `profile_refs` · `source_ref: "S<n>"` · `content_hash`）· `content_md` · `file_name` · `file_path`（相对 HOME）· `evidence_snapshot` · `revision`）。生成与覆盖只能走 MCP `save_tailored_resume` | 否 | NOT_FOUND |
| 定制简历 | `PUT /api/tailored/:id` | 界面编辑保存（F-07-05）：体 `{revision, content_blocks}` → `revision + 1` 并重写文件；与上一版完全相同的块豁免证据校验（AC-07-6），其余块严格校验（AC-07-5）。→ 最新 `TailoredView` | 是 | NOT_FOUND · REV_CONFLICT（`revision` 不符）· EVIDENCE_* · VALIDATION（块格式） |
| 定制简历 | `POST /api/tailored/:id/export`（P1） | 导出 PDF / DOCX | 否 | — |
| 面试 | `GET /api/interviews?job_id=&status=&project_id=` | 摘要列表 `InterviewSummary[]`（最新开始在前，最多 100 条）；`job_id` 只取该岗位，`status` 缺省不过滤（F-08-04 历史入口）。创建与完成没有 REST 端点——只走 MCP `create_interview` / `finish_interview` 的两段确认 | 否 | VALIDATION（`job_id` 非正整数；`status` 不是 `active` / `completed` / `aborted`）· NOT_FOUND |
| 面试 | `GET /api/interviews/:id?project_id=` | 详情 `InterviewDetail`（摘要 + `plan`（只有 `dimensions` 与 `based_on_resume`，**不含 `outline`**）+ `report`（未完成 → `null`）+ `messages[]`）；他方向 / 不存在 → 404 | 否 | NOT_FOUND |
| 面试 | `POST /api/interviews/:id/abort?project_id=` | 用户放弃进行中的面试：`active → aborted`，问答保留、不生成报告，审计 `interview.abort` → 最新 `InterviewSummary`；非 active → 409 `ACTION_DISABLED` | 是 | NOT_FOUND · ACTION_DISABLED |
| 面试 | `POST /api/interviews/:id/action?project_id=` | 对话页快捷动作，体 `{kind}`（`hint` 提示 · `next` 下一题 · `skip` 跳过 · `finish` 结束面试；F-08-03）：只向 Agent 发一条系统提示，面试保持 `active` → 最新 `InterviewSummary`（§7.10「界面侧的动作」） | 是 | VALIDATION（`kind` 不是四者之一）· NOT_FOUND · ACTION_DISABLED（非 active、绑定的不是当前 Pi 会话、还没出题就用 hint / next / skip）· WRITE_IN_PROGRESS（Agent 正在输出）· PI_UNAVAILABLE |
| 面试 | `POST /api/interviews/:id/to-suggestions?project_id=` | 把已完成面试报告里的简历建议转成一条带岗位引用行的 Agent 提示词（F-08-06）；服务端不写草案，仍由 Agent 调 `save_resume_suggestions` → `{disposition:"dispatched"}`；审计 `interview.to_suggestions` | 是 | VALIDATION（未完成 / 报告没有简历建议）· NOT_FOUND · ACTION_DISABLED（当前 Pi 会话有 active 面试）· PI_UNAVAILABLE · WRITE_IN_PROGRESS |
| 确认 | `GET /api/confirmations?project_id=<id>` | open 票据恢复：pending / approved 且未过期；可按方向过滤，供首连、重连与事件淘汰后的 UI 水合 | 否 | VALIDATION |
| 确认 | `POST /api/confirmations/:id/approve` · `POST /api/confirmations/:id/reject` | UI 批准 / 拒绝 MCP 与 REST 平台写确认票据；运行时令牌鉴权；Agent 不可调用 | 是 | CONFIRMATION_* |
| Agent | `GET /api/agent/state?since=<seq>&project_id=` | 快照（`status` · `model?` · `session?{id,file,name?}` · `is_streaming` · `project_id?` · `health_tools?` · `error?` · `last_seq`）+ 环形缓冲中 `seq > since` 的事件与 `events_complete`（§9.3 补偿；`false` 表示更早事件已淘汰，客户端应刷新消息列表） | 否 | VALIDATION |
| Agent | `POST /api/agent/prompt` | 发送消息（可带 `pinned_job_id`：岗位必须属于 Agent 当前方向，否则 404 且不下发——M3 校验，F-04-08）；`NoModel` → 400 `VALIDATION` + `{no_model:true}` 指引，`Streaming` → 409 `WRITE_IN_PROGRESS`，其余非 Ready → 503 | 是 | NOT_FOUND · VALIDATION · WRITE_IN_PROGRESS · PI_UNAVAILABLE |
| Agent | `POST /api/agent/abort` | 停止生成（F-04-07） | 是 | — |
| Agent | `POST /api/agent/restart` | 重启 Pi：同步置 `Stopping` 后台执行，立即 **202** + 快照，进度经 `pi.state` 推送（F-04-11；§6.9） | 是 | — |
| Agent | `GET /api/agent/models` · `PUT /api/agent/model` · `GET /api/agent/commands` | 模型 / 斜杠菜单（F-04-04 · F-04-06）；`GET` 回 `{current, models[{provider,id,name,api?,reasoning?,input?,cost?,contextWindow?,maxTokens?}]}`，**不含 API Key**；`get_available_models` 为空（`NoModel`）时列表为空，`PUT` 任何模型均 400 `VALIDATION` 并提示先在设置页「模型」配置 provider；`PUT` 成功持久化 `project.<id>.model` 并审计 `pi.model.set` | 是（model） | VALIDATION · PI_UNAVAILABLE |
| Agent | `GET /api/agent/providers` · `PUT /api/agent/providers/:id` · `DELETE /api/agent/providers/:id` | **M0 新增**（ADR-021）：读写自管 `models.json` 的 provider。`GET` 回 `{providers[{id,builtin,api_key_set,api_key_masked,base_url,api,models[{id,name?}]}], builtin[], pi_status}`；`PUT` 体 `{api_key? · clear_api_key? · base_url? · api? · models?[{id,name?}]}`（未提交的字段沿用文件现值；内置 provider 留空 `models` 用其内置列表）→ 整文件原子替换 → 审计 `pi.provider.upsert`（detail 只记 `api_key_set`）→ 有进程则后台重启；响应为该 provider 视图。**任何响应不含 Key 明文**，掩码形如 `••••7b67`。M6 另加 `POST /api/agent/config-import/preview` / `apply`（见下方「配置导入」行） | 是（PUT / DELETE） | VALIDATION · NOT_FOUND |
| Agent | `GET /api/agent/messages` | 当前会话消息（Pi `get_messages` 原样）；WS 补偿失败 / 切换会话后刷新用 | 否 | PI_UNAVAILABLE |
| Agent | `GET /api/agent/diagnostics` | `version` · `pid` · `protocol_errors` · `stderr_tail` · `status` · 原始 `get_state`（设置页诊断；不含 Key） | 否 | — |
| 会话 | `GET /api/sessions` · `POST /api/sessions` · `PATCH /api/sessions/:id` · `DELETE /api/sessions/:id` · `POST /api/sessions/:id/switch` | 新建 / 重命名 / 删除 / 同方向切换（F-04-05）；M6「回到面试」用的就是切换——切回面试绑定的会话不触发面试自动中止（§5.4、§7.10） | 是 | NOT_FOUND |
| 沟通 | `GET /api/conversations` · `GET /api/conversations/:id` · `GET /api/jobs/:id/conversation` | 会话列表 `?page=`（每页 50，最近消息在前）→ `{items: ConversationSummary[], page, total, has_more}` / 会话详情 `?limit=`（缺省 20，上限 50）→ `ConversationDetail` / 单岗位会话 `?refresh=`（缺省只读本地 DB；`refresh=true` 先经平台同步）→ `ConversationDetail \| null`。`limit` 超过 50 按 50 截断。内容一律已脱敏，响应不含 `boss_remote_id`（F-10-01 · F-10-08）。M6 起详情与单岗位会话（含 `refresh=true`）读到即把会话标记已读（§10.2 未读语义），列表不标记 | 否 | NOT_FOUND · VALIDATION（`refresh` 非 `true/false/1/0`、`page` / `limit` 非正整数）· COOKIE_NOT_READY（refresh）· PLATFORM_*（refresh） |
| 沟通 | `GET /api/conversations/unread` | 方向内 `unread_count > 0` 的岗位 → `[{job_id, unread_count, last_message_at}]`，最近消息在前；只读、不标记已读（M6，PRD F-06；§10.2） | 否 | NOT_FOUND · VALIDATION（`project_id` 非法） |
| 沟通 | `POST /api/jobs/:id/conversation/sync` · `POST /api/conversations/sync` | 经 HTTPS 拉取该岗位 / 全部的平台会话与历史并落库（upsert `conversations`、脱敏后 upsert `chat_messages`；需 Cookie 桶）→ `ConversationDetail \| null` / `SyncReport{synced, created, histories, failed, truncated}`；审计 `conversation.sync{found}` / `conversation.sync_all`（F-10-08 刷新对话）。同步按岗位的 `encrypt_job_id` 在平台好友列表里定位，岗位缺少它 → 400；好友列表超过 5 页（`truncated`）且本地无会话 → `CONVERSATION_NOT_FOUND` | 是 | PLATFORM_* · COOKIE_NOT_READY · NOT_FOUND · VALIDATION |
| 沟通 | `GET /api/attempts?status=` · `POST /api/attempts/:id/resolve` | 尝试列表 `?status=reserved\|attempted\|released\|completed\|needs_manual_review`（缺省全部；新 → 旧，最多 50 条）→ `{items: WriteAttemptView[]}` / 人工补录 body `{result: verified \| not_sent}` → `WriteAttemptView`（只有待核对可补录；审计 `attempt.resolve`；F-09-09 · AC-10-5 / 14 / 21；§10.7） | 是（resolve） | NOT_FOUND · VALIDATION · REV_CONFLICT（状态已变化） |
| 沟通 | `POST /api/jobs/:id/greeting/preview` → approve → `POST /api/jobs/:id/greeting/execute` | UI 发起默认招呼：preview body `{channel?}` → `{requires_confirmation: true, confirmation_id, expires_at, preview}` 或 `{requires_confirmation: false, outcome}`（预览即判定已招呼 / 已发送 / 已交换）；execute body `{confirmation_id, channel?, text?}` → `WriteOutcome{status, attempt?, conversation?, warnings[]}` | 是 | VALIDATION · NOT_FOUND · JOB_CLOSED · BREAKER_OPEN · THROTTLED · DAILY_LIMIT · BROWSER_BUSY · BOSS_ACCOUNT_MISMATCH · COOKIE_NOT_READY · CONFIRMATION_* · WRITE_IN_PROGRESS · LOGIN_REQUIRED · CHROMEDRIVER_UNAVAILABLE · PLATFORM_UNAVAILABLE |
| 沟通 | `POST /api/jobs/:id/message/preview` → approve → `POST /api/jobs/:id/message/execute` | UI 发送单条消息：同上，body 另带 `text`（必填，1–200 字单行，不含联系方式；execute 须重传与预览一致的文本） | 是 | 同上 + CONVERSATION_NOT_FOUND |
| 沟通 | `POST /api/jobs/:id/wechat/preview` → approve → `POST /api/jobs/:id/wechat/execute` | UI 换微信：同上，只有页面通道（`channel: mqtt` → 400） | 是 | 同上（不含 THROTTLED / DAILY_LIMIT / CONVERSATION_NOT_FOUND）+ ACTION_DISABLED |
| 浏览器 | `POST /api/browser/focus?project_id=` | 「在浏览器中查看」：把方向专属 Chrome 的聊天页标签带到前台（没有可带的标签则新开聊天页）→ `{created, url}`；只发浏览器级 CDP `Target.getTargets` / `activateTarget` / `createTarget`，不点击、不改动已有标签；取 `Focus` 锁（§8.3） | 是 | BROWSER_BUSY · NOT_FOUND · LOGIN_REQUIRED（含 `{reason:"browser_unreachable"}`）· PLATFORM_UNAVAILABLE（`{reason:"focus_failed"}`，可重试） |
| 开发 | `POST /api/dev/page-probe`（仅 `BOSSAGENT_DEV=1`） | 只读页面探针：body `{job_id, flow: greet\|message\|exchange, open_detail?=true, city_code?}` → `ProbeReport{flow, project_id, job_id, job_title, company, city, steps:[{step, ok, error?, data?, ms}], ok, clicks, open_detail, started_at, finished_at, chromedriver}`；按 `page_write` 用途持锁；审计 `page.probe`；**绝不点击「立即沟通 / 发送 / 换微信」**，报告不含 Cookie 与消息正文（§9.7） | 是 | VALIDATION · NOT_FOUND · BROWSER_BUSY · LOGIN_REQUIRED · CHROMEDRIVER_UNAVAILABLE · PLATFORM_UNAVAILABLE |
| 设置 | `GET /api/settings` · `PUT /api/settings` | 读 / 写设置（按附录 F 校验键与上下限；M4 新增 `chromedriver.path` · `chromedriver.port`，`throttle.*` 两项可写；M6 起设置页「沟通与浏览器」分区提供节流、CDP 与 ChromeDriver 五个键的输入框） | 是 | VALIDATION |
| 设置 | `POST /api/settings/breaker/reset` | 手动解除熔断：body `{scope: send \| page_write}` → `{scope, was_open, breaker}`（审计 `breaker.reset`；AC-10-12） | 是 | VALIDATION |
| 设置 | `GET /api/settings/mcp-access` · `POST /api/settings/mcp-access/rotate`（P1） | 外部客户端配置 / 轮换外部 token | 是 | — |
| 审计 | `GET /api/audit` | 审计日志（F-09-06）。`?limit=`（1–500，缺省 100）· `?project_id=`（只看该方向；缺省不过滤——全部方向与全局记录）· `?action=`（动作名的字面前缀，≤ 64 字节；`%` / `_` / 转义符按字面匹配，不裁剪首尾空白）· `?result=`（精确匹配，≤ 32 字节）· `?cursor=`（上一页最后一条的 id，只取比它更早的记录，≥ 1）→ `{items, next_cursor}`（按 id 倒序；多取一条判断是否还有更早，没有更早时 `next_cursor` 为 `null`）。读取本身不写审计 | 否 | VALIDATION |
| 工作区 | `GET /api/workspace/paths` | 数据目录位置（只读、不审计）→ `{home, db, projects, logs, agent_pi, resource_dir}`；设置页据此展示并提示备份（关闭应用后整体复制数据根目录），「打开」仍走主进程 IPC（`bossagent:open-path`，主进程校验路径在 `BOSSAGENT_HOME` 内） | 否 | — |
| 诊断 | `GET /api/diagnostics` | 导出诊断包（M6，F-09-05）：同步生成并返回 `application/zip` 附件（`Content-Disposition: attachment; filename="bossagent-diagnostics-<本地 YYYYMMDD-HHMMSS>.zip"`、`Cache-Control: no-store`）。包内只有白名单文件：`manifest.json`（`app` · `version` · `created_at` · `files[{name, bytes, truncated}]` · `omitted_task_logs` · `note`）· `health.json` · `env.json` · `settings.json`（剔除 `mcp.external_token_hash` 与 `boss.account_id`）· `projects.json` · `audit-tail.jsonl`（最近 500 条，旧 → 新，不含本次导出的审计）· `logs/app.*.log` · `logs/agent-audit.log` · `logs/chromedriver.log` · 各方向 `logs/tasks/*.log`（按修改时间取最新 50 个）；仅存储不压缩，每个文件逐行打码，单文件上限 1 MiB、任务日志 256 KiB（保留尾部并加截断标记）。**不含** `agent/pi/`（API Key）、数据库、简历 / 定制简历 / 面试文件、Pi 会话；**可能含**岗位名称与本机文件路径。审计 `diagnostics.export{files, bytes, truncated, omitted_task_logs}`（不含文件内容与路径） | 否 | — |
| 配置导入 | `POST /api/agent/config-import/preview` · `POST /api/agent/config-import/apply` | 「从我的 Pi 配置导入」（M6，ADR-031，F-09-02）。body `{source_dir?}`——缺省为用户 Pi 的缺省配置目录 `~/.pi/agent`（忽略 `PI_CODING_AGENT_DIR`）；自定义目录必须已存在、且不是自管目录；两个配置文件都没有 → 400。preview → `{source_dir, source_kind: default \| custom, candidates[{id, name?, base_url?, api?, builtin, models, credential: literal \| env \| command \| oauth \| none, api_key_masked?, exists_here, importable, refusal?, missing_env}]}`，只读：不写任何文件、不审计、不重启 Pi。apply 另带 `picks[{id, overwrite?}]` → `{imported[], overwritten[], skipped[]}`：先校验全部 picks（空、重复、未知或不可导入 → 400，合法项也不落盘），再把所选 provider 写进自管 `models.json`（ADR-031）；审计 `pi.config.import{providers, source_kind, imported, overwritten, skipped}`，确有写入才重启 Pi。`refusal` 取值：`invalid_id` · `invalid_node` · `oauth_login` · `builtin_no_key` · `custom_no_node` · `env_not_set` | 否（preview）· 是（apply） | VALIDATION |

**M0 已实现**（2026-12-03）：`/api/health` · `/api/env` + `/api/env/recheck` · `/api/projects`（CRUD · `current` · `{id}` · `{id}/overview` · `{id}/switch` · `{id}/config`）· `/api/sessions`（CRUD · `{id}/switch`）· `/api/settings` · `/api/confirmations/:id/approve|reject` · 上表 Agent 全部 · `/api/audit?limit=&project_id=` · `/api/tasks/current/stop`（M0 为应用优雅关闭：停 Pi → 停 sidecar → 审计 `app.stop`）；`/ws/agent`；`/mcp` 的 `list_projects` `get_project` `create_project`。其余端点随里程碑加入。

**M1 已实现（2026-12-04）**：

- 方向：`PUT /api/projects/:id/config` 改为字段级校验（规范化 `config_json`，同步 AGENTS.md「采集方向」段；`PUT /api/projects/:id` 仍为重命名）。
- 任务：`POST /api/tasks/login` · `POST /api/tasks/collection` · `POST /api/tasks/collection/process-partial`（P1）· `GET /api/login-state?project_id=` · `GET /api/tasks/current`（空闲时 `task:null`，附 `latest_seq` 与 `login_state`）· `GET /api/tasks?limit=&project_id=` · `GET /api/tasks/events?since=` · `GET /api/tasks/:id` · `GET /api/tasks/:id/logs?since=&limit=` · `POST /api/tasks/:id/stop` 与 `POST /api/tasks/current/stop`（只停任务，终态幂等）· `POST /api/system/shutdown`（ADR-023）· 启动孤儿对账（`failed(TASK_ORPHANED)` + 审计 `task.orphaned` + `task.update`）· `/ws/tasks`（首帧 `task.snapshot`，`task.update` / `task.log`，`Lagged` → 重发快照）。
- 岗位：`GET /api/jobs` · `GET /api/jobs/:id` · `GET /api/jobs/:id/related` · `GET /api/jobs/filters/meta`。
- `/mcp` 目录 11 个工具（§9.4）：`list_projects` `get_project` `create_project` `update_project_config` `request_login` `get_login_state` `start_collection` `get_task_status` `stop_collection` `search_jobs` `get_job`。
- `GET /api/health` 的 `chrome` 为真实实例状态（§12.2）；`GET /api/env` 新增 Chrome 检测行。

**M2 已实现（2026-12-05）**：

- 简历：`POST /api/resumes`（multipart）· `GET /api/resumes` · `GET /api/resumes/:id` · `GET /api/resumes/:id/text`。
- 档案：`GET /api/profile/items` · `GET /api/profile/items/:id` · `POST /api/profile/items` · `PATCH /api/profile/items/:id` · `POST /api/profile/items/confirm` · `POST /api/profile/items/reject` · `POST /api/profile/items/merge` · `POST /api/profile/items/:id/split` · `GET /api/profile/summary`。档案与简历、候选端点的方向由 `?project_id=` 指定，缺省当前方向（`rest::scope_project`）。
- 候选：`PUT /api/jobs/:id/candidate` · `DELETE /api/jobs/:id/candidate` · `GET /api/candidates`；`GET /api/jobs/:id` 与 `/related` 带出 `agent_assessment`。
- `/mcp` 目录增至 18 个工具（§9.4）；`/ws/agent` 新增 `profile.updated` 事件（§9.3）。
- 审计动作：`resume.upload` · `profile.item.create` / `profile.item.update` / `profile.item.confirm` / `profile.item.reject` / `profile.item.merge` / `profile.item.split` · `profile.rescore` · `candidate.set` / `candidate.remove` · `agent.assessment.save`。

**M3 已实现（2026-12-05）**：

- 建议：`GET /api/suggestions` · `GET /api/jobs/:id/suggestions` · `GET /api/suggestions/:id` · `PUT /api/suggestions/:id/decisions` · `POST /api/suggestions/:id/items/:item_id/rebind`。
- 定制简历：`GET /api/tailored` · `GET /api/tailored/:id` · `PUT /api/tailored/:id`。
- 既有端点的变化：`GET /api/jobs/:id` 与 `/related` 的 `related.resumes` 带出定制简历摘要；`POST /api/agent/prompt` 校验 `pinned_job_id`（404）；`POST /api/profile/items` 的 `source=conversation` 进入实际使用。方向同样由 `?project_id=` 指定，缺省当前方向。
- `/mcp` 目录增至 23 个工具（§9.4）。没有新增 WS 事件类型：建议与定制简历的写入由界面自己的 REST 响应或 Agent 工具卡片的结束驱动重读。
- 审计动作：`suggestion.save{job_id, revision, regenerated, items, discarded_decisions, actions, risks}` · `suggestion.decide{decisions:[{item_id, decision}], revision, status}` · `suggestion.rebind{item_id, profile_item_ids, revision, status}` · `tailored.save{job_id, suggestion_id, suggestion_revision, revision, created, blocks, source_blocks, file_name}` · `tailored.update{job_id, revision, blocks, file_name}`。

**M4 已实现（2026-12-06）**：

- 会话：`GET /api/conversations` · `GET /api/conversations/unread`（M6，未读 > 0 的岗位，只读）· `GET /api/conversations/:id` · `GET /api/jobs/:id/conversation` · `POST /api/jobs/:id/conversation/sync` · `POST /api/conversations/sync`；详情 / 单岗位会话 / 单岗位同步读到即标记已读（M6），列表与未读接口不标记；`GET /api/jobs/:id` 与 `/related` 的 `related.conversation` 自 M4 起带出会话摘要（契约见上表「沟通」前三行）。
- 平台写：`POST /api/jobs/:id/{greeting,message,wechat}/preview`（出票响应带 `origin:"ui"`）→ `POST /api/confirmations/:id/approve` → `POST /api/jobs/:id/{greeting,message,wechat}/execute`，与 MCP 的三个写工具共用 `messaging::preview` / `messaging::execute`、同一个执行器；票据按 `origin` 绑定发起入口，UI 发起的票只走 `consume_ui`，MCP 预览签 `agent` 票且只能由 Agent 重放。UI execute 只重传规范化参数：只有 `send_message` 携带 `text`，招呼 / 换微信即使客户端误带也在前端执行体构造时剔除，服务端原有自定义文本禁令不变。
- 监督与恢复：`GET /api/attempts` · `POST /api/attempts/:id/resolve` · `POST /api/settings/breaker/reset` · `POST /api/browser/focus`。
- 既有端点的变化：`GET /api/health` 的 `chromedriver` / `breaker` 为真实状态（§12.2）；`GET /api/env` 新增 ChromeDriver 检测行；`PUT /api/settings` 新增可写键 `throttle.min_interval_s` · `throttle.daily_greetings` · `chromedriver.path` · `chromedriver.port`（附录 F）；`task.snapshot` 增加 `breaker` 与 `active_attempt`（§9.3）。
- 仅开发构建（`BOSSAGENT_DEV=1`）：`POST /api/dev/page-probe`——只读页面探针，不点击任何平台写按钮（§9.7）。
- `/mcp` 目录增至 28 个工具（§9.4）；`/ws/agent` 新增 `conversation.update`，`/ws/tasks` 新增 `attempt.update` 与 `breaker.tripped` / `breaker.reset`（§9.3）。
- 审计动作：`platform.write`（每次尝试进入终态各一条，含 `released`；目标 `attempt:<id>`，`result` = 尝试状态，`details = {action, channel, job_id, company, title, attempt_id, status, result, attempt_point, detail, text_sha256?}`，不含正文与 Cookie）· `attempt.resolve{action, job_id, result, attempt_point, …}` · `attempt.reconciled` · `conversation.sync{found}`（REST 按岗位同步；MCP `get_conversation` / `list_conversations` 带 `refresh` 时同样写）· `conversation.sync_all{synced, created, histories, failed, truncated}` · `breaker.reset` · `page.probe` · `chromedriver.cleanup` · `confirmation.consume{channel, via}`。

**M5 已实现（2026-12-06）**：

- 面试：`GET /api/interviews` · `GET /api/interviews/:id` · `POST /api/interviews/:id/abort` · `POST /api/interviews/:id/action` · `POST /api/interviews/:id/to-suggestions`（契约见上表「面试」五行）。方向同样由 `?project_id=` 指定，缺省当前方向；**没有创建与完成端点**，这两个写只经 MCP 两段确认（§8.5、ADR-030）。
- 既有端点的变化：`GET /api/jobs/:id` 与 `/related` 的 `related.interviews` 自 M5 起带出该岗位的面试摘要（最多 20 条）；MCP `get_job` 同样带出。
- `/mcp` 目录增至 32 个工具（§9.4，规划全量已注册）；`/ws/agent` 新增 `interview.update`（§9.3）。
- 面试报告落在方向工作区的 `interviews/<id>-<公司>-<职位>-report.md`（§10.5）。
- 审计动作：`interview.create{job_id, mode, difficulty, question_target, dimensions, based_on_resume}` · `interview.finish{job_id, asked, answered, total_score, file_path, dimensions, jd_gaps}` · `interview.abort{reason, asked, answered}`（`reason` = `user` / `session_new` / `session_switch` / `session_delete` / `project_switch`）· `interview.action{kind, asked, answered}` · `interview.to_suggestions{job_id, suggestions, disposition}`。

**M6 阶段 A 已实现（2026-12-07）**：

- 设置与审计：`GET /api/audit` 扩为「方向 / 动作前缀 / 结果」筛选 + 按 id 倒序的键集翻页（**破坏性变更**：响应由数组变为 `{items, next_cursor}`）；`PUT /api/settings` 的可写键不变，设置页「沟通与浏览器」分区提供节流、CDP 与 ChromeDriver 五个键的输入框。
- 新端点（均 REST-only，Agent 没有对应工具）：`GET /api/workspace/paths` · `GET /api/diagnostics` · `POST /api/agent/config-import/preview` · `POST /api/agent/config-import/apply`；`/mcp` 保持 32 = 16 读 + 16 写，`/ws/agent` 与 `/ws/tasks` 没有新事件，没有新迁移。
- 审计动作：`settings.update`（`PUT /api/settings`，M0 起）· `pi.config.import{providers, source_kind, imported, overwritten, skipped}`（不含密钥、打码值与路径）· `diagnostics.export{files, bytes, truncated, omitted_task_logs}`（不含文件内容与路径）；配置导入的 preview、审计查看与数据目录读取不审计。
- 熔断原因词汇（`breaker.<scope>.reason`；界面按词汇本地化，未知原因回退显示原文）：`verify_page`（页面进入了 BOSS 安全验证页）· `page_identity_mismatch`（页面登录的账号与绑定的 BOSS 账号不一致）· `account_mismatch`（当前 BOSS 账号与绑定的账号不一致）· `publish_rejected:<code>`（平台以非零码拒绝了这条消息）。

**M6 阶段 C 已实现（2026-12-08）**：

- 没有新端点、新事件与新迁移；`/mcp` 保持 32 = 16 读 + 16 写。既有端点的变化只有一处：`GET /api/env` 与 `GET /api/health` 的 `env` 摘要多一个 `worker` 字段（只增不改）。报告里是 `{found, kind: "exe" | "script" | null, path?, hint?}`（随包 `worker.exe` · 源码 `worker.py` · 都没有），摘要里是对应的 `"exe"` / `"script"` / `null`；找不到时 `hint` 为「未找到采集 sidecar（worker.exe / worker.py），请重新安装 BossAgent」且 `all_ok = false`；随包（`exe`）时 `all_ok` 不再看本机 Python，脚本方式下仍看。设置页环境表随之多一行「采集 sidecar」（§5.4）。

上表其余端点随里程碑加入（`POST /api/tailored/:id/export` 与 `GET /api/settings/mcp-access` 为 P1）。

### 9.3 WebSocket 事件流

- `GET /ws/agent`：方向 Agent 事件；鉴权同 REST（升级请求由主进程 `webRequest` 注入 `X-BossAgent-Token`，ADR-009）；连接绑定当前方向（切换方向时关闭并以 `?project_id=` 重连）。
- `GET /ws/tasks`：全局事件通道（任务 + 熔断 + 健康）；不随方向切换关闭，所有方向的任务进度都投递到该通道。全局性事件（`breaker.*`、`health.update`）不属于任何方向，因此只在此通道广播，不进方向作用域的 `/ws/agent`。
- `/ws/agent` 信封：

```json
{"seq": 1842, "project_id": 3, "kind": "agent.event", "ts": "2026-12-02T09:30:00+08:00", "payload": {"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "contentIndex": 0, "delta": "…"}}}
```

- `/ws/tasks` 信封（seq 为全局序号，不与 Agent seq 混用；`project_id` 对全局事件可为 `null`）：

```json
{"seq": 96, "task_id": 41, "project_id": 3, "kind": "task.update", "status": "running", "ts": "2026-12-02T09:30:00+08:00", "payload": {"collected": 12, "added": 8}}
```

| 通道 · `kind` | `payload` | 触发 |
|---|---|---|
| agent · `agent.event` | Pi 原始事件（透传，字段容错） | Pi stdout |
| agent · `pi.state` | `PiSnapshot`：`{project_id?, status, model?, session?{id,file,name?}, is_streaming, health_tools?, error?, stderr_tail?, last_seq}`（`NoModel` 时 `model` 省略；`last_seq` 为发布本快照的事件 seq，客户端补偿用） | §6.9 状态变化（含重启先 `Stopping`） |
| tasks · `task.snapshot` | 首帧与重同步快照：`{current: TaskView\|null, latest_seq, login_state: LoginStateView\|null, breaker: BreakerSnapshot, active_attempt: WriteAttemptView\|null[, lagged, hint:"resync"]}`（`login_state` 为当前方向的登录状态视图，未选择方向为 `null`；M4：`breaker = {send: {open, reason, tripped_at}, page_write: {…}}` 与 health 同一镜像；`active_attempt` 为执行器正在执行的尝试——T1 之前是 `id: null` 的占位，预占后是尝试行，执行结束回到 `null`；「最近一次结果」由客户端从 `attempt.update` 自行保留） | 连接建立 / 订阅方 `Lagged` |
| tasks · `task.update` / `task.log` | 任务状态（payload = `TaskView`，进度节流 ≥ 500 ms）/ 日志增量（`LogLine`）；必带 `task_id / project_id / status` | 任务队列 / 启动孤儿对账 |
| tasks · `browser_lock.released` | `{kind, task_id, project_id}`——刚释放锁的持有者 | 全局浏览器锁 `LockGuard` drop（§8.3） |
| agent · `confirmation.created` / `confirmation.resolved` | 确认卡片内容 / `{status, result?, reason?}`（`reason=superseded` 表示被新票据取代） | issue / approve / reject / consume / expire / supersede |
| agent · `interview.update` | 整份 `InterviewSummary`：`{id, project_id, job_id, job{company,title,city,salary_text}, mode, difficulty, question_target, status, pi_session_id, asked, answered, hint_count, skip_count, total_score, started_at, ended_at}`（M5 已实现；不含 `outline`、问答正文与报告） | 面试每次变化后发一次：创建、每次捕获写入、快捷动作、完成、中止（用户放弃与自动中止）；经 `GET /api/agent/state?since=` 重放，界面由 `useAgentStream` 收进 `StreamState.interview`，`useInterview` 把它叠在水合结果上：`current` 只认 `pi_session_id` 等于当前 Pi 会话的那场，绑定在别的会话上的 `active` 面试作为 `stale` 交给恢复横幅（M6，§5.4） |
| agent · `conversation.update` | `{conversation_id, job_id, last_message_at, last_direction, delivery_state, wechat_exchange_state}`（`delivery_state` = 本次落库的外发消息行状态，没有则为 `null`；M4 已实现） | 平台写尝试进入终态且该岗位有会话行（`messaging::execute`）；REST 同步与人工补录不发此事件，界面按各自的响应重读 |
| tasks · `breaker.tripped` / `breaker.reset` | `{scope, reason, tripped_at}` / `{scope, was_open}`（`scope ∈ send \| page_write`；M4 已实现，全局事件，`task_id` / `project_id` 为 `null`） | 熔断首次打开（已打开时不重复发）/ `POST /api/settings/breaker/reset` |
| tasks · `health.update` | 组件状态 | 周期 5 s |
| tasks · `attempt.update` | `WriteAttemptView`：`{id, project_id, job_id, job_title, company, action, channel, status, result, attempt_point, error_code, reserved_at, attempted_at, finished_at}`，信封 `status` 即尝试状态、`project_id` 为尝试所属方向（M4 已实现；不含正文、账号与 `detail_json`） | 尝试每次状态变化：`reserved`（T1）→ `attempted`（T2）→ 终态（`released` / `completed` / `needs_manual_review`）；T1 之前的占位只进 `task.snapshot.active_attempt`、不单独发事件；启动对账与人工补录同样发出（驱动「待核对」列表） |
| agent · `profile.updated` | `{reason: create \| update \| confirm \| reject \| merge \| split \| rescore, counts: {pending, confirmed, rejected}}`（M2 已实现） | 档案项任何写入（`mutate_hook`）/ 一次重评改变了岗位评分 |
| agent · `jobs.updated` | `{reason: collection \| rescore \| candidate \| assessment, inserted, updated, rejected}`：采集按入库统计（`collection`）；其余三种固定 `inserted:0, rejected:0`，`updated` = 评分变化的行数（`rescore`）/ 1（`candidate`，移出候选同样发）/ 写入条数（`assessment`）。UI 对 `rescore` 单独提示「岗位已重新评分」（M2 已实现） | 采集入库 / 重评 / 候选变更 / 评估保存 |

Pi 自动重试（M6 阶段 B，PRD F-04-07 / AC-04-8）：`agent_end{willRetry}`、`auto_retry_start{attempt, maxAttempts, delayMs, errorMessage}` 与 `auto_retry_end{success, attempt, finalError?}` 是 Pi 原始事件，经 `agent.event` 原样透传，Rust 不改写、不另发事件。界面只用它们维护重试进度（`auto_retry_start` 置 `retry`，`auto_retry_end`（不论成败）与 `agent_settled` 清；重试期间对话页显示「自动重试中（第 n / max 次）」），**不删**`state.messages` 里出错的助手消息；`MessageList` 渲染时经 `chat/retryFolding.ts` 的 `foldRetries` 折叠——连续出错后跟着正常回复 → 全部折叠成该回复上的「已自动重试 N 次」；位于列表末尾、用户插话或用户中止之前 → 只留最后一条作为可见错误条目。两条路径的可见结果一致（每次失败的提问只有一条可见错误条目），但输入不同：实时流带着每一次失败的尝试，重载走的 `GET /api/agent/messages` 返回 Pi 的模型上下文投影——Pi 1.6 在每次自动重试前用 `context_edit` 把失败的那条从投影里去掉（原始会话文件仍然保留），所以重载后没有「已自动重试 N 次」这一行。`chat/connectionBanner.ts` 的 `deriveFailure` 只在末尾错误定型（不在自动重试中、Pi 已 `ready`、最后一条是出错的助手消息）时给出失败横幅，`classifyModelError` 把错误原文归为 auth / quota / rate_limit / model / timeout / network / other（只看文本、不发请求）；「重新发送上一条」由 `resendablePrompt` 取用户最后一条消息的**完整原文**及末尾岗位引用行解析出的原 `pinned_job_id`，直接调用 `POST /api/agent/prompt` 回放原请求（不再去掉岗位引用行，也不读取点击重发时的当前固定岗位；原岗位失效返回原 404，不静默改投，也不误取消另一个当前固定岗位；界面自己发出的 `[BossAgent …` 系统提示不重发；没有可重发的用户消息时不显示该按钮），「检查模型配置」切到设置页；横幅可关闭（关闭状态按「消息数 + 错误原文」记在 `Chat` 的本地状态里：同一轮失败重发后再次出现会重新提示；离开对话页再回来或重新加载后，只要末尾仍是那条错误，横幅会再次出现）。

Agent 补偿：客户端记录方向 `last_seq`；重连时 `GET /api/agent/state?since=<seq>` 返回快照 + 环形缓冲中 `> seq` 的事件。首次连接、每次重连及 `events_complete=false` 时还调用 `GET /api/confirmations?project_id=` 恢复 open 票据；按 id 幂等合并，resolved / tombstone 优先于旧快照和迟到 Created，重叠 GET 只接受最新响应，切方向使旧 Promise 失效。任务补偿（v0.8）：每次新 WebSocket 分配连接代际，旧 socket、旧 REST 补偿与旧日志响应均不得写入新连接；lagged 必须从应用快照**之前**的旧水位补事件，不能先推进水位再读。仅新连接的首个服务端快照可在 `latest_seq` 低于旧水位时判定后端重启并清空旧任务 / 日志、重新从 0 校准；普通快照与 REST 仍保持 seq 单调。随后按 `GET /api/tasks/events?since=` 与 current / history 校准，日志按 `next_since / eof` 连续拉取（游标必须前进，上限 100 页），避免单次响应留下中段缺口。任一通道超出环形缓冲则返回对应快照并要求刷新相关页面数据，不假装事件完整。

### 9.4 MCP 服务

| 项 | 设计 |
|---|---|
| 挂载 | `Router::nest_service("/mcp", StreamableHttpService::new(...))`；外层 tower layer 解析 `Authorization: Bearer` → `McpScope` 注入 request extensions |
| 鉴权 | 方向作用域 token（Pi）或外部 token（只读 + 显式 `project_id`）；`Origin` 若存在则必须为本地来源（`127.0.0.1` / `localhost` / 开发模式白名单），**缺失不拒**——Node 等原生 MCP 客户端通常不发 `Origin` |
| 工具实现 | `#[tool_router]` + `#[tool(name, description(中文), readOnlyHint / destructiveHint)]`；参数由 `schemars` 派生 |
| 成功信封 | `{"ok":true,"data":{…}}` 同时写入 `structuredContent` 与 text |
| 失败信封 | `isError:true`，`structuredContent = {"ok":false,"code","message","details"}`；MCP 工具调用无 HTTP 状态，错误码用字符串 + 文档中的数字等价（附录 C） |
| 两阶段确认 | 除 `stop_collection` 外，写工具签名含 `confirmation_id: String = ""`；首次调用只创建 `pending` 预览；UI 经 REST approve 后才可重放；重放校验 approved + 指纹并一次性 consume。`stop_collection` 为写工具但**免确认**（停止不涉及平台写与业务数据，Agent 可直接执行；附录 E） |
| 并发 | 普通写工具在 `tokio::sync::Mutex` 写锁下串行；平台写由 REST / MCP 共用 `PlatformWriteExecutor` 全局串行；读工具无写锁 |

**确认预览（跨模块契约）**：

```json
{
  "ok": false,
  "requiresConfirmation": true,
  "code": "CONFIRMATION_REQUIRED",
  "confirmationId": "9f1c…",
  "origin": "agent",
  "expiresAt": "2026-12-02T09:40:00+08:00",
  "expiresInSeconds": 600,
  "preview": {
    "action": "send_message",
    "title": "发送消息：字节跳动 · 后端开发",
    "target": {"job_id": 123, "company": "字节跳动", "title": "后端开发", "boss_job_id": "a1b2…", "aligned": true},
    "params": {"job_id": 123, "channel": "mqtt", "text": "您好，想了解一下这个岗位是否有远程或混合办公的安排？"},
    "channel": "mqtt",
    "impact": "这将真实发送到 BOSS 直聘：经MQTT通道向「字节跳动 · 后端开发」发送消息（消息文本：您好，想了解一下这个岗位是否有远程或混合办公的安排？）。发送后以平台历史核验为准，系统不会自动重发。",
    "warnings": ["消息一经发送无法撤回"]
  },
  "nextStep": "展示完整预览并等待 UI 批准通知；只有收到通知后，才能以完全相同参数并携带 confirmation_id 重放。不得自行批准。"
}
```

**工具目录**（规划 **32 个 = 16 读 + 16 写**；M2 由 31 增至 32，见 ADR-027；**M5 起全部注册：32 = 16 读 + 16 写**（M1 11、M2 18、M3 23、M4 28）；定义见 PRD §4.2）：

| 组 | 读工具（`readOnlyHint`） | 写工具（两阶段确认） | 平台写（另加 `destructiveHint` + 执行器 / 预占 / 节流 / 熔断 / 锁） |
|---|---|---|---|
| projects | `list_projects` · `get_project` | `create_project` · `update_project_config` | — |
| jobs | `search_jobs` · `get_job` · `list_candidates` | `set_candidate_status` · **`save_job_assessments`**（M2 新增） | — |
| collection | `get_login_state` · `get_task_status` | `request_login` · `start_collection` · `stop_collection` | — |
| profile | `get_resume` · `get_profile` | `upsert_profile_items` · `confirm_profile_items` | — |
| resumes | `list_tailored_resumes` · `get_tailored_resume` · `get_resume_suggestions`（三个均为 **M3 新增**） | `save_resume_suggestions` · `save_tailored_resume`（均为 **M3 新增**） | — |
| interviews | `list_interviews` · `get_interview`（均为 **M5 新增**） | `create_interview` · `finish_interview`（均为 **M5 新增**） | — |
| messaging | `get_conversation` · `list_conversations`（均为 **M4 新增**） | — | `send_greeting` · `send_message` · `exchange_wechat`（均为 **M4 新增**） |

**M1 已实现 11 个**（2026-12-04；`tests/mcp_tools.rs` 断言目录）：`projects` 路由的 `list_projects` `get_project` `create_project`，`collection` 路由的 `update_project_config` `request_login` `get_login_state` `start_collection` `get_task_status` `stop_collection`，`jobs` 路由的 `search_jobs` `get_job`。M1 写工具的确认 action 与工具同名：`update_project_config`（「更新方向采集配置」）· `request_login`（「登录 BOSS 直聘」）· `start_collection`（「启动采集」）；`get_login_state` / `get_task_status` 的 `project_id` 可省（缺省当前方向）。三个写工具的确认预览在下列情形带 warning：`update_project_config` 更新后仍没有关键词 / 城市、Pi 正在该方向运行（AGENTS.md 下次启动 Pi 时才更新）；`request_login` 在当前方向已是登录态、统一账号已绑定（登录其他账号将被拒绝、不会换绑）或有任务在运行；`start_collection` 在登录态即将到期（本次仍可采集）或有任务在运行。随包技能 `job-search`（§5.7）只引用这 11 个工具名中的 9 个（`tests/skills.rs` 一致性校验）。

**M2 已实现 7 个（目录共 18，2026-12-05；`tests/mcp_tools.rs` 断言 18，`tests/mcp_profile.rs` / `tests/mcp_candidates.rs` 断言两阶段与作用域）**：

| 路由 | 工具 | 参数 | 说明 |
|---|---|---|---|
| resumes | `get_resume`（读） | `project_id?`（仅外部 token）· `version?: u32`（缺省最新）· `content_mode?: text \| meta`（不区分大小写，缺省 `text`） | `text` → `{resume: ResumeView, text, chars, truncated, message?}`（扫描件 `needs_ocr` 时附带 `message`，提示用户上传文本版）；`meta` → `ResumeView` |
| profile | `get_profile`（读） | `project_id?` · `kind?` · `cursor?` · `limit?`（1–200，缺省 50） | 只返回**已确认**项，每项 `ref: "[P-<id>]"`；待确认 / 已拒绝不可见（AC-05-2） |
| profile | `upsert_profile_items`（写） | `resume_id?`（缺省最新）· `items[1–50]{kind, label, detail, proficiency?, source_quote}` | 只接受简历来源；`source_quote`（10–2000 字）由服务端在原文定位生成 `source_ref`，定位不到 / 批内重复 / 含联系方式的项逐条拒绝（部分接受），全部被拒 → 400 不出票据。预览标题「解析简历档案 → 新增 N 项」，目标 = 方向 + 简历 vN，影响 = 类型分布与重写数，警告 = 被拒与跳过的项 |
| profile | `confirm_profile_items`（写） | `ids[1–200]`（全部须为待确认；服务端排序去重后作为票据参数） | 只在用户于对话中明确点名时调用。预览标题「确认档案项 × N」，逐项列出 `ref / kind / label` |
| candidates | `list_candidates`（读） | `project_id?` · `status?` · `cursor?` · `limit?`（1–50，缺省 20） | 与 `GET /api/candidates` 共用 `jobs::candidates`（仅分页上限不同） |
| candidates | `set_candidate_status`（写） | `job_id` · `status` · `note?`（≤ 500 字，单行；省略保持不变，空白清空） | 一次一个岗位。预览阶段即校验迁移，非法 → 400 不出票据；票据按岗位区分（同动作不同岗位互不取代）。标题「加入候选」/「更新候选状态」，影响 = 状态与备注的变化，终态或无变化列为警告 |
| candidates | `save_job_assessments`（写） | `assessments[1–20]{job_id, verdict, covered[], to_confirm[], gaps[], risks[], reasons[]}` | 一批一张票据。预览逐条核对（岗位属于本方向、`covered` 只认已确认档案），未通过的条目列为警告；全部被拒 → 400 不出票据。标题「保存岗位评估 × N」。评估不影响粗评分与排序 |

M2 写工具的确认 action 与工具同名（`upsert_profile_items` · `confirm_profile_items` · `set_candidate_status` · `save_job_assessments`），均标注 `destructiveHint: false`。四个写工具的票据参数都是**规范化后**的参数（去首尾空白、空值省略、评估结论转小写），模型重放时多带的空白不影响指纹。三个读工具的 `project_id` 语义同 M1（方向 token 必须留空）。M2 时其余 14 个随里程碑加入（M3 已加 5 个，见下）。随包技能 `resume-match`（§5.7）引用 M1 / M2 共 11 个工具名（M2 新增 7 个 + `get_project` `search_jobs` `get_job` `update_project_config`）。

**M3 已实现 5 个（目录共 23 = 12 读 + 11 写，2026-12-05；`tests/mcp_tools.rs` 断言 23，`tests/mcp_resumes.rs` 断言两阶段、作用域与证据规则）**。`resumes` 组至此完整，全部与 REST 共用 `resumes::suggestions` / `resumes::tailored`，结果形态一致：

| 路由 | 工具 | 参数 | 说明 |
|---|---|---|---|
| resumes | `get_resume_suggestions`（读） | `project_id?` · `suggestion_id?` · `job_id?`（二选一） | 按 `suggestion_id` 读该建议当前版本，或按 `job_id` 读该岗位当前草案（还没有 → `null`）。返回 `SuggestionView`（§10.2）：`{suggestion_id, project_id, job_id, job, jd_requirements, revision, status, items[{suggestion_item_id, ref "S<n>", action, original, suggestion, jd_quote, profile_item_ids, profile_refs, risk, decision, edited_text, effective_text, approvable}], counts{total, approved, rejected, pending, safe, needs_confirmation, avoid}, created_at, updated_at}`。两个都给或都不给、id 非正整数 → 400；他方向 / 不存在的 id → 404。只读，不返回其他方向或其他版本的数据；界面里的接受 / 拒绝 / 编辑只有重新读取才可见 |
| resumes | `list_tailored_resumes`（读） | `project_id?` · `job_id?` | 最近更新在前；`TailoredSummary[]`：`{id, project_id, job_id, job, suggestion_id, revision, block_count, file_name, updated_at}` |
| resumes | `get_tailored_resume`（读） | `project_id?` · `resume_id` | `TailoredView`（§10.2）：`{…, suggestion_id, suggestion_revision, blocks[{block_id, kind, text, profile_item_ids, profile_refs, suggestion_item_id, source_ref "S<n>", content_hash}], content_md, file_name, file_path, evidence_snapshot, revision, created_at, updated_at}`；界面编辑后再次读取即最新版本 |
| resumes | `save_resume_suggestions`（写） | `job_id` · `jd_requirements?{required[], preferred[], nice_to_have[]}[]{text, quote?}` · `items[1–50]{action, original, suggestion, jd_quote, profile_item_ids[], risk}` | 每岗位一份；再次保存即 `revision + 1` 并清空已有审阅决定（§10.6、ADR-028）。全部校验在预览阶段完成（JD 引用须逐字出自岗位 JD；`risk=safe` 须绑定已确认档案项；`needs_confirmation` 动作不得标 `safe`），非法输入不出票。预览标题「保存建议草案 × N」/「重新生成建议草案 × N」，目标 = 方向 + 岗位卡片，影响 = 安全 / 待确认 / 应避免条数与「JD 拆解：硬性 a / 优先 b / 加分 c」，`items` 逐条列 `ref / action_label / risk_label / 建议摘要（80 字）/ jd_quote / profile_refs`，警告 = 将丢弃的审阅决定数、基于旧版本的定制简历数。只保存草案，不生成文件 |
| resumes | `save_tailored_resume`（写） | `job_id` · `suggestion_id` · `suggestion_revision` · `content_blocks[1–200]{block_id, kind, text, profile_item_ids[], suggestion_item_id?}` · `expected_revision?` | 建议须已审阅、`suggestion_revision` 须等于当前版本；块校验见 §10.6（MCP 保存**始终严格校验**，没有 REST 的未变块豁免）。预览标题「生成定制简历」/「覆盖定制简历」，目标另带 `suggestion_id` / `suggestion_revision`，影响 = 块数与来自已接受建议的块数，`items` 逐块列 `block_id / kind / source_ref / profile_refs / 文本摘要（60 字）`，警告 = 将覆盖哪一份（编辑器里的修改会被替换）、「没有内容块引用已接受的建议」 |

M3 写工具的确认 action 与工具同名（`save_resume_suggestions` · `save_tailored_resume`），均标注 `destructiveHint: false`；票据键 `(action, project_id, job_id)`，同岗位的第二个预览取代上一个（被取代的票据记 `confirmation.reject{superseded_by}` 审计并经 `/ws/agent` 发 `confirmation.resolved{status: "rejected"}`）。两个写工具的规范化参数即票据参数：`action` / `risk` / `kind` 去空白转 ASCII 小写；`original` / `suggestion` / `jd_quote` / JD 拆解的 `text` 与 `quote` / 块 `text` 经 `evidence::normalize_text`（折叠空白、保留换行）；`profile_item_ids` 升序去重；`jd_requirements` 缺省补成三个空桶；`expected_revision` 与块级 `suggestion_item_id` 仅在给出时进入指纹。预览与重放共用同一规范化函数与各自的 `parse_save_input`，模型重放时多带的空白不影响指纹；重放时服务端再按当前库校验一遍。三个读工具的 `project_id` 语义同 M1。随包技能 `tailor-resume`（§5.7）声明 8 个工具名（读 `get_job` `search_jobs` `get_profile` `get_resume_suggestions` `list_tailored_resumes` `get_tailored_resume`，写 `save_resume_suggestions` `save_tailored_resume`；`tests/skills.rs` 校验其中 7 个并检查安全规则表述）。其余 9 个（`interviews` 4 个随 M5、`messaging` 5 个随 M4）按计划加入（M4 已加 5 个、M5 已加 4 个，见下）。

**M4 已实现 5 个（目录共 28 = 14 读 + 14 写，2026-12-06；`tests/mcp_tools.rs` 断言 28，`tests/mcp_messaging.rs` 断言五个工具的注解、两阶段确认、令牌作用域与结果形态）**。`messaging` 组至此完整，全部与 REST 共用 `conversations` 与 `messaging`（§7.11），结果形态一致：

| 路由 | 工具 | 参数 | 说明 |
|---|---|---|---|
| messaging | `get_conversation`（读） | `project_id?` · `job_id` · `limit?`（缺省 20，上限 50，0 → 400）· `refresh?`（缺省 `false`） | `ConversationDetail \| null`（同 `GET /api/jobs/:id/conversation`）：会话行 + 最近消息（旧 → 新，已脱敏，交换卡片为占位符）。缺省只读本地缓存、不发网络请求；`refresh: true` 才经平台拉取并落库（需本方向 Cookie 桶，否则 `COOKIE_NOT_READY`），此时审计 `conversation.sync{found, via: "mcp"}`。平台上没有会话 → `null`（应先 `send_greeting`） |
| messaging | `list_conversations`（读） | `project_id?` · `job_ids?`（1–5 个，去重、保持给定顺序）· `refresh?` | `{items: [{job_id, conversation: ConversationDetail \| null}]}`，每条 ≤ 20 条消息。缺省检查最近 3 个已缓存岗位（最新发现在前）。`refresh: true` 时逐个同步，任一失败整体报错（此前已同步的已落库）；审计 `conversation.sync{jobs, found, via: "mcp"}` |
| messaging | `send_greeting`（写 · 平台写） | `job_id` · `channel?`（`page` 缺省 \| `mqtt`）· `confirmation_id` | 招呼文本为服务端常量（`DEFAULT_GREETING_TEXT`「您好，我对这个职位很感兴趣，方便的话可以聊聊吗？」，预览中原样展示并进入指纹，不可自定义）。已招呼过 → `already_greeted`，不出票。受最小间隔 + 每日招呼上限约束（429） |
| messaging | `send_message`（写 · 平台写） | `job_id` · `text`（1–200 字、单行，本地校验）· `channel?`（`mqtt` 缺省 \| `page`）· `confirmation_id` | 消息全文进入指纹：用户在界面改过文本后旧票据被取代，必须按新文本重新预览。平台无会话 → `CONVERSATION_NOT_FOUND`；5 分钟内同文 → `already_sent` |
| messaging | `exchange_wechat`（写 · 平台写） | `job_id` · `confirmation_id` | 只有页面通道（没有 `channel` 参数）。已交换过 → `already_exchanged`，不出票；不占节流额度 |

三个平台写工具都标注 `readOnlyHint: false` + `destructiveHint: true`，确认 action 与工具同名，票据键 `(action, project_id, job_id)`、票据参数即 `WriteArgs::canonical()`（`{job_id, channel[, text]}`，`text` 为实际发往平台的文本）。首次调用只做只读预检并签发 `pending` 票据，**不产生任何平台 I/O**；目标已达成时不出票，直接返回 `WriteOutcome`。`confirmation_id` 留空 = 预览；填入后交给全局执行器（§7.11、§8.4）：票据的消费、审计与执行都在 `messaging::execute` 的串行锁内完成；非 UUID 的 `confirmation_id` → 410 `CONFIRMATION_GONE`。结果 `WriteOutcome{status, attempt, conversation, warnings}` 与 REST `execute` 同一结构，`status ∈ already_greeted · already_exchanged · already_sent · greeting_verified · message_verified · exchange_verified · unverified · rejected`；`unverified` 如实返回并附「未能独立核验送达」提示，Agent 不得当作已送达、不得重发。两个读工具的 `project_id` 语义同 M1。随包技能 `hr-communication`（§5.7）声明 7 个工具名（读 `get_job` `search_jobs` `get_conversation` `list_conversations`，写 `send_greeting` `send_message` `exchange_wechat`）。其余 4 个（`interviews`）随 M5 加入（见下）。

**M5 已实现 4 个（目录共 32 = 16 读 + 16 写，规划全量至此注册完毕，2026-12-06；`tests/mcp_tools.rs` 断言 32 及四个工具的注解 / schema，`tests/interviews.rs` 经真实 `/mcp` + mock Pi 断言两阶段确认、作用域与校验规则）**。`interviews` 组至此完整，全部与 REST 共用 `interviews`（§7.10），结果形态一致；**面试只能在这里创建与完成**（没有 REST 创建 / 完成端点，ADR-030）：

| 路由 | 工具 | 参数 | 说明 |
|---|---|---|---|
| interviews | `list_interviews`（读） | `project_id?` · `job_id?` · `status?`（`active` / `completed` / `aborted`，空白 = 不过滤） | `{items: InterviewSummary[]}`（同 `GET /api/interviews`，最新开始在前，最多 100 条）；`job_id ≤ 0`、`status` 不合法 → 400；方向不存在 → 404 |
| interviews | `get_interview`（读） | `project_id?` · `interview_id` | `InterviewDetail`：摘要 + **完整方案（含逐题主题 `outline`）** + 报告（完成后才有：规范化 `report_json` + `total_score` + `file_path`）+ 全部问答 `messages[]`。Agent 上下文被压缩后、生成报告前、按简历追问时都必须用它重读；他方向 / 不存在 → 404。`outline` 只经此工具回给 Agent，REST / 界面拿不到 |
| interviews | `create_interview`（写） | `job_id` · `mode` · `difficulty` · `question_target` · `plan_json{dimensions[], outline[], based_on_resume?}` · `confirmation_id` | 岗位须属当前方向；方案形状与约束全部在预览阶段校验（§7.10「方案 `plan_json`」），非法输入不出票；当前 Pi 会话已有 active 面试 → 409 `INTERVIEW_ACTIVE`；当前方向已切走或 Pi 会话未知 → 503 `PI_UNAVAILABLE`。预览标题「开始{模式}（N 题）」，目标 = 方向 + 岗位卡片，影响 = 模式 / 难度 / 题量 / 是否基于简历 / 维度数，`params` 是精简的展示形态（模式 / 难度 / 题量 / `based_on_resume` / 维度与权重，**不含 `outline`**），警告 = 该岗位已有 N 场已完成面试、`based_on_resume = false`。consume 时把面试绑定到**当前 Pi 会话**并置 `active`，返回 `InterviewDetail` |
| interviews | `finish_interview`（写） | `interview_id` · `report_json{dimensions[], questions[], jd_gaps[], improvements[]?, resume_suggestions[]?}` · `confirmation_id` | 面试须 active、属当前方向且绑定当前 Pi 会话（预览与 consume 均核对，不符 → 409 `ACTION_DISABLED`）；报告在预览阶段通过与库内事实的核对（§7.10「报告 `report_json`」：维度与方案一一对应、点评覆盖全部已问题号、引用逐字出自回答 / JD、档案引用须已确认），非法输入不出票。预览标题「提交面试报告 · 总分 N / 100」，目标另带 `interview_id`，`params` 是报告摘要（总分、已问 / 已答、各维度评分与评语摘要、已点评题号、JD 对照结论、各类条数），警告 = 未答题数、简历建议条数、「提交后不再记录问答」。consume 时重新校验（预览后又问了题 → 409 `REV_CONFLICT{asked_changed}`），先写 Markdown 报告再把面试置 `completed`，返回 `InterviewDetail` |

M5 写工具的确认 action 与工具同名（`create_interview` · `finish_interview`），均标注 `readOnlyHint: false` + `destructiveHint: false`；票据键 `(action, project_id, job_id)`，`job_id` 是面试所属岗位，同岗位的第二个预览取代上一个。票据参数是**规范化后的完整参数**（创建 = `create_params`：`job_id` / 去空白后的 `mode` 与 `difficulty` / `question_target` / 规范化后的整份 `plan_json`；完成 = `{interview_id, report_json}`，报告经 `Report::from_json` 规范化），模型重放时多带的空白不影响指纹；重放时领域函数按当前库再校验一遍（§8.5）。两个读工具的 `project_id` 语义同 M1。随包技能 `mock-interview`（§5.7）声明 7 个工具名（读 `get_job` `search_jobs` `get_profile` `list_interviews` `get_interview`，写 `create_interview` `finish_interview`；`tests/skills.rs` 校验其中 6 个工具名并检查标记协议与安全规则的表述）。

### 9.5 Pi RPC 命令与事件映射

| BossAgent 用途 | RPC 命令 | 备注 |
|---|---|---|
| 发送用户消息 / 确认同意 / 快捷动作文案 / 斜杠命令 | `prompt {message}` | 响应 `disposition` |
| 流式中插入引导 / 排队后续 | `steer {message}` / `follow_up {message}` | 预留给 UI"立即补充" |
| 停止生成 | `abort {}` | 等空闲后响应 |
| 就绪判定 / 恢复 UI | `get_state {}` | `sessionFile` · `sessionId` · `sessionName` · `isStreaming` |
| 渲染历史 | `get_messages {}` | 重连 / 切换会话后 |
| 设置页统计 | `get_session_stats {}` | token · cost |
| 模型 | `get_available_models {}` / `set_model {provider, modelId}` | 模型清单来自 `agent/pi/models.json`（ADR-021，设置页表单写入；Pi 无 RPC 可配置 provider / API Key）；`get_available_models` 为空即 `NoModel`（§6.9）；选定模型持久化到 `settings project.<id>.model`，重启后由 BossAgent `set_model` 恢复 |
| 斜杠菜单 | `get_commands {}` | `source:"skill"` → `/skill:*` |
| 会话 | `new_session {}` / `switch_session {sessionPath}` / `set_session_name {name}` | 仅同方向；跨方向重启进程 |
| 扩展 UI | 响应 `extension_ui_request` → 发送 `extension_ui_response {id, value \| confirmed \| cancelled}` | 与请求 `id` 相同 |

事件：见 §6.6 映射表与附录 A。

### 9.6 Sidecar JSONL 协议

严格每行一个 JSON 对象（UTF-8，LF）；stdout 仅协议，stderr 为 sidecar 自身诊断；`id` 由 Rust 生成并原样回显在 `done` / `error` 中，`seq` 由 sidecar 递增。

**Rust → Python**：

```json
{"id":"c1","type":"ping"}
{"id":"c2","type":"login","chrome_profile":"<path>","port":9333}
{"id":"c7","type":"login","chrome_profile":"<path>","port":9333,"headless":true,"cookies":[{"name":"wt2","value":"fake-wt2","domain":".zhipin.com","path":"/","secure":true,"http_only":true,"expires_at":"2026-12-09T00:00:00+08:00"}]}
{"id":"c3","type":"collect","chrome_profile":"<path>","port":9333,"keywords":["Rust","后端"],"cities":{"上海":101020100},"filters":{"position":"","jobType":"","salary":"405","experience":"104","degree":"","industry":"","scale":"","stage":""},"limits":{"new_job_target":40,"max_jobs":100,"max_scrolls":30},"existing_job_ids":["a1b2","c3d4"]}
{"id":"c4","type":"stop"}
{"id":"c5","type":"process_partial","file":"<path>/crawl_partial.json","chrome_profile":"<path>","port":9333}
{"id":"c6","type":"ocr","file":"<path>/resume/raw.pdf","dpi":200}
```

**Python → Rust**：

```json
{"seq":1,"type":"log","level":"info","message":"开始采集：Rust × 上海","keyword":"Rust","city":"上海"}
{"seq":2,"type":"progress","keyword":"Rust","keyword_index":1,"keyword_total":2,"city":"上海","city_index":1,"city_total":1,"collected":12,"added":8,"scrolls":3}
{"seq":3,"type":"jobs_batch","items":[{"boss_job_id":"a1b2…","encrypt_job_id":"a1b2…","title":"后端开发","company":"字节跳动","city":"上海","district":"杨浦","salary":"15K-25K·14薪","exp":"3-5年","edu":"本科","desc":"…JD 全文…","url":"https://www.zhipin.com/job_detail/a1b2….html","security_id":"…","skills":["Rust","Tokio"],"welfare":["五险一金"],"brand":{"industry":"互联网","scale":"10000人以上","stage":"已上市"},"hr":{"name":"张女士","title":"HR"},"live_status":"open","raw":{}}]}
{"seq":4,"type":"login_state","state":"pending","pid":4242}
{"seq":5,"type":"login_state","state":"ok","cookie_expires_at":"2026-12-09T00:00:00+08:00"}
{"seq":6,"type":"cookies","items":[{"name":"wt2","value":"…","domain":".zhipin.com","expires_at":"…"},{"name":"__zp_stoken__","value":"…","domain":".zhipin.com","expires_at":"…"}]}
{"seq":7,"type":"done","id":"c3","stats":{"collected":56,"added":41,"detail_fetched":41,"stopped":false}}
{"seq":8,"type":"error","id":"c3","code":"VERIFY_PAGE","message":"…","detail":{"url":"https://www.zhipin.com/web/geek/job?query=Rust&city=101020100"}}
{"seq":9,"type":"done","id":"c5","stats":{"collected":3,"added":2,"detail_fetched":1,"stopped":true},"partial_file":"<path>/crawl_partial.json"}
{"seq":10,"type":"ocr_result","id":"c6","text":"…"}
```

约定（M1 实现回写，2026-12-04）：

- **线程模型**：真实模式由主线程在进入 stdin 循环前预导入 DrissionPage（导入失败只写 stderr），避免 Windows 原生依赖在工作线程首次导入时卡死；随后主线程逐行读命令，`ping` / `stop` / `ocr` 内联应答，`login` / `collect` / `process_partial` 在**单个 daemon 工作线程**串行执行。工作线程忙时再下发任务命令 → `error(INTERNAL, "busy：…")`；`emit()` 加锁写 stdout，`seq` 在锁内严格递增。`--self-test` 不导入 DrissionPage。
- **登录探针**：外部 `login` 为**长轮询**：Chrome 附着 / 启动后立即发 `login_state{state:"pending", pid}`（Rust 据此登记实例，§7.5），每 3 s 探针一次，直到成功、收到 `stop` 或超过 10 min（`error.code = LOGIN_TIMEOUT`）；没有"8 次后弹窗"的 BossFlow 式预检，也不需要用户手动点"已登录"。应用内 `login{cookies[], headless:true}` 则只做一次「注入 → 探针 → 导出」，不打开登录页；`cookies` 与 `headless` 是可省略字段，缺省序列化与旧外部命令逐字一致。`collect` / `process_partial` 只探针**一次**，失败 → `error(COOKIE_EXPIRED)`，不导出 Cookie、不开搜索页。命中安全验证页 → `error(VERIFY_PAGE, detail{url})`，不绕过。
- **CDP 预检**：Rust 在下发 `login` / `collect` / `process_partial` 前先做端口预检（§4.4 规则 4），端口被外部实例占用时不下发。sidecar 信任 Rust 的结论，对已监听端口直接接管（DrissionPage `set_local_port`），不自行探测归属。
- `jobs_batch.items[]` 只完成 DOM 字段抽取与私有字体解码；**`boss_job_id` 必填**（取自 BossFlow 内部 `encryptJobId`），同时输出 `encrypt_job_id`（列表卡片 `encryptJobId`，缺失时可由 `job_detail/<id>` URL 正则恢复；供招呼卡片导航与 `waitForChatButton(jobId)` 对齐，§7.11）。sidecar 输出不可信，Rust 逐项执行 schema / 长度校验（`desc` ≤ 200 KB、`raw` ≤ 64 KB）、薪资解析、`similarity_key`、upsert 与粗评分；缺失 ID 或校验失败者拒绝该条，不影响同批其他条目（PRD §6.3）。清洗后 JD 不足 100 字的岗位 sidecar 不发出，留在快照 `pending_details` 待补（断点续采）。
- `limits`：`new_job_target` 是单个「关键词 × 城市」组合的新增目标，`max_jobs` 是**整次任务**的新增上限（不含 `existing_job_ids` 命中的），`max_scrolls` 是每组合滚动上限；连续 5 屏零新增提前换下一组合。
- `cookies` 事件只在登录探针通过后发出，仅含 `wt2` / `__zp_stoken__` / `bst` 中存在者；条目可带 `path` / `secure` / `http_only` 元数据，用于应用内登录的无损播种与再导出。Rust 仅保存在内存 `CookieJar`（§11.5），`ExportedCookie` 的 `Debug` 以 `***` 代替值。Electron → Rust 提交、Rust → sidecar 播种以及 sidecar → Rust 导出三处都按完整 DNS 标签校验 BOSS 域并过滤未知名称；日志、审计、任务事件里只允许出现 Cookie **名**。
- `done.stats = {collected, added, detail_fetched, stopped}`；`login` 的 `done.data = {cookie_expires_at}`。`collect` 结束（正常完成或被停止）时仍有未发出或待补详情的岗位 → 带 `partial_file`；`process_partial` 全部处理完 → 不带（Rust 删除快照），被停止或仍有待补 → 重写快照并带上（Rust 保留）。sidecar 自己从不删除快照（§7.6）。
- `error.code` 枚举：`COOKIE_EXPIRED` · `VERIFY_PAGE` · `LOGIN_TIMEOUT` · `CHROME_LAUNCH_FAILED` · `PARSE_ERROR` · `NETWORK` · `TIMEOUT` · `INTERNAL`；未知值按 `UNKNOWN` 处理，不算协议错误。命令行无法解析时 sidecar 回 `error` 且 `id` 为 `null`。Rust 侧每行输出必须是合法事件 JSON，累计 ≥ 100 行不可解析 → 任务 `failed(SIDECAR_PROTOCOL)` 并重启 sidecar（§8.2）。解析失败的原始行可能恰好是缺字段的 `cookies` 事件，因此应用日志只记 serde 错误、原始行字节长度与 SHA-256，绝不记原始行或 Cookie 名 / 值；协议错误计数与既有停止流程不变。
- `collect` / `process_partial` / `login` 期间 Rust 可随时发送 `{"type":"stop"}`（`id` 可省，不等响应）：sidecar 主线程内联处理、绝不等工作线程；`id` 省略或等于活动命令 → 置停止标志，活动命令在最近的检查点以 `done{stats.stopped:true}` 收尾（检查点：组合之间、每屏之间、详情批次与详情页之间）；带其他 `id` → 立即回 `done{id, data:{stopped:true}}`。Rust 等待应答的期限为 15 s（`STOP_REPLY_DEADLINE`，DrissionPage 单次 `page.get` 最坏约 30 s，等不到就按超时处理）。
- `existing_job_ids`（≤ 5000）用于 sidecar 跳过详情补全（BossFlow 的 FAST 路径）。

### 9.7 WebDriver 使用约定

| 项 | 约定 |
|---|---|
| 进程归属 | `chromedriver.exe` 由 **Rust 启动与退出**（ADR-022）：路径取设置 `chromedriver.path`（附录 F），未设置时自动检测——优先 `<HOME>/driver/chromedriver.exe`，其次 PATH；M4 以"与已安装 Chrome 主版本匹配的 ChromeForTesting 版本"为检测目标（P1 接 Selenium Manager 自动下载）。启动参数 `--port=<chromedriver.port，缺省 9515> --allowed-ips=127.0.0.1`，stdout/stderr 追加到 `<HOME>/logs/chromedriver.log`，子进程环境只保留白名单（绝不传运行令牌）；`GET /status` 就绪等待 ≤ 10 s（启动后即退出 / 超时未就绪 → 结束它并报 `CHROMEDRIVER_UNAVAILABLE`），就绪后写 `<HOME>/chromedriver.pid`。应用启动时尽力预启动（失败不阻断启动，只在 health 标红；页面通道每次附加前都会再试）；退出时只结束**本进程拉起的** chromedriver（`taskkill /t /f`，等 ≤ 3 s）。不假定用户已自行启动：端口上已有可用的外部 chromedriver 则沿用、不接管其生命周期（退出不结束）；端口被非 chromedriver 程序占用 → `CHROMEDRIVER_UNAVAILABLE`「端口已被其他程序占用，且不是 ChromeDriver」，不抢端口。运行中设置端口变化时先比较运行实例端口：owned 旧实例只经 `DriverOps` 结束登记 PID、等待退出并清理旧登记后再启动新端口；external 旧实例只解除内部登记，绝不结束；owned 清理或进程查询失败则保留旧登记 / PID 状态、不启动新实例并返回 `CHROMEDRIVER_UNAVAILABLE`（进程不存在与查询失败分开处理，不把查询失败当成已退出） |
| Driver 地址 | `http://127.0.0.1:<chromedriver.port>`（设置可写范围 1024–65535，缺省 / 非法 → 9515）；客户端只接受 http + 回环主机（`127.0.0.1` / `localhost` / `::1`）且不带路径与查询串，否则拒绝。回环 HTTP 直连（不引第三方 crate），响应上限 1 MiB；错误只保留 chromedriver 的 `error` 码与截断到 300 字的 `message`，不含响应体、页面内容或 Cookie |
| 会话 | `POST /session`，`goog:chromeOptions` **仅** `debuggerAddress`（附加到 `BrowserInstance` 登记的已登录 Chrome 实例，§4.4 规则 6）；**不以 `.chrome_profile` 新启 Chrome**（会与存活实例抢 profile，且 `excludeSwitches` 等启动参数只在 ChromeDriver 自己拉起 Chrome 时生效——这些参数由 sidecar 启动实例时负责）。新会话只设一次超时（`pageLoad` 60 s · `script` 60 s · `implicit` 0）与窗口尺寸（`window/rect` 1440×900，失败只记日志），不调 `Emulation.setDeviceMetricsOverride`，不设 UA；非 headless。附加失败（实例的 CDP 端口已连不上等）→ `CHROMEDRIVER_UNAVAILABLE{reason:"attach_failed"}`。无已登记实例 → `LOGIN_REQUIRED`，引导"刷新登录态"（登录任务） |
| 身份探针 | 页面动作尝试点前 `POST /session/{id}/execute/async`（期限 8 s，脚本 `read_page_identity`）在页面上下文 `fetch('/wapi/zpuser/wap/getUserInfo.json')`，取稳定账号 ID 与 `boss.account_id` 比对；不一致 → `BOSS_ACCOUNT_MISMATCH`，不点击、attempt `released`、熔断该动作主 scope（校验对象是将要点击的浏览器会话，不是本地 Cookie 桶；探针请求本身失败 → 本地错误 `PLATFORM_UNAVAILABLE{reason:"identity_probe_failed"}`、不熔断；页面内读不到账号 → `COOKIE_EXPIRED{reason:"identity_logged_out"}`；尚未绑定全局 `boss.account_id` 时不比对） |
| 等待 | `POST /session/{id}/execute/async` 执行 `browser/scripts/*.js` 里的事件驱动脚本（MutationObserver + 超时兜底查询，不纯轮询）；期限由调用方以参数传入——岗位卡片 / 详情面板 10 s、聊天页会话项 8 s、发送 15 s、点击后的弹层 3–5 s、交换卡片 15 s（页面内每 500 ms 看一次），HTTP 超时 = 期限 + 5 s 余量 |
| 点击 | 先由 `click_center` 取目标中心坐标（按 `encryptJobId` → `selector` → `text` 定位），预检与真实点击共用 `classify_click_center`：只有 `found / visible / inViewport / !occluded` 与有效非负坐标全部满足才可点击，字段缺失或类型错误同样拒绝；不安全目标零 Actions、零 DOM `click()`，点前按本地失败 `released`，点后 `NotPerformed{reason}` → `unverified`。安全目标再发 W3C Actions：`pointerMove`（80–150 ms）→ `pointerDown` → 停顿 50–120 ms → `pointerUp`，随后 `DELETE /session/{id}/actions` 释放动作；同一会话两次点击间隔 300–900 ms。只有 chromedriver **明确拒绝** Actions 才回退 DOM `click()`（`detail.fallback_click = true`，进审计）；连不上 / 超时 / 会话失效原样上抛，不回退 |
| 对齐校验 | 招呼卡片：先导航 `https://www.zhipin.com/web/geek/jobs/?query=<岗位标题>&city=<城市码>`，再由 `wait_for_card` **只按 `encrypt_job_id`** 定位卡片（按「标题 + 公司」文本兜底命中 → `job_card_not_located_by_id`，不点）→ 点卡片 → `wait_for_detail_panel` 核对面板岗位（未对齐 → `detail_panel_misaligned`）→ `read_chat_button` 只认精确「立即沟通」或明确已沟通文案所命中的元素标记，未知 / 缺失文案拒绝，Rust 不信任单独的 `alreadyGreeted` 标志。聊天页：`open_chat_page` 按 `boss_job_id` / `encrypt_job_id` 定位会话列表项并核对对话头部，仅凭文本命中 → `chat_item_not_located_by_id`；「换微信」：`read_exchange_state` 按标记找按钮。不一致即拒绝点击（AC-10-10）；选择器一律多候选兜底并上报 `candidates` 命中数。脚本见附录 D |
| 页面状态 | 每个页面步骤前后跑只读脚本 `detect_page_state`（`{url, loggedIn, verifyPage, bodyLength}`；正文含「安全验证」或 URL 含 `/passport/zp/verify` → 验证页，优先于登录页；URL 含 `/web/user` → 未登录）。未登录 → 本地 `COOKIE_EXPIRED{reason:"logged_out", url}` + 登录引导，**不熔断**；验证页 → `VERIFY_PAGE{reason:"verify_page", url}`，按 §11.6 矩阵熔断（尝试点前 `released`、尝试点后 `completed + rejected`）。Rust 只保留截断到 200 字的 URL 与原因键，不保留页面标题与正文 |
| 重建 | 会话失联（`invalid session id`）仅在真实尝试点前最多重建一次；越过尝试点后不得重建重试 |
| 结束 | `DELETE /session/{id}` 在 `Drop` 中执行；不结束附加的宿主 Chrome |
| 诊断 | 返回选择器候选数、body 长度、当前 URL；不含 Cookie |

脚本与选择器清单见附录 D。

**M4 已实现（`browser::{webdriver, driver, page, scripts, probe}`，2026-12-06；单测在 `webdriver.rs` / `driver.rs` / `page.rs` / `scripts.rs`，集成 `page_probe.rs` 10 例、`browser_focus.rs` 7 例，全部只打进程内 `webdriver_mock` / `cdp_mock`，绝不拉起真实 chromedriver 或 Chrome）**：

- **客户端**：`browser/webdriver.rs` 是最小 W3C WebDriver 客户端（reqwest 直连回环，不引 crate），只实现 `GET /status`、`POST /session`、`timeouts`、`window/rect`、`url`、`execute/sync`、`execute/async`、`actions`（与释放动作）、`DELETE /session/{id}`。错误分五类：连不上 / 端口上不是 chromedriver → `CHROMEDRIVER_UNAVAILABLE`；chromedriver 明确回报 `invalid session id` → `PLATFORM_UNAVAILABLE{reason:"invalid_session_id"}`（页面流程据此在尝试点之前重建一次会话）；其余失败与超时 → `PLATFORM_UNAVAILABLE`。
- **脚本**：附录 D 的 17 个脚本放在 `backend/src/browser/scripts/*.js`，由 `scripts.rs` 以 `include_str!` 嵌入并在首行拼 `/*bossagent:<name>*/` 标记——mock 按标记路由，测试从不求值 JS（文件本身不含标记，可用 `node --check` 校验语法）。`scripts::WRITE_SCRIPTS` 只有 `type_and_send_chat`；「立即沟通」「发送」「换微信」及其弹层里的「确定」都不是脚本，而是 Actions 点击，并且只由 `messaging::execute` 在尝试点之后发出。
- **启动管理**：`browser/driver.rs` 的 `DriverManager`（`AppState.driver`）按上表「进程归属」工作，进程操作经 `DriverOps` 抽象（生产 `SystemOps`，测试用假实现）。启动对账只结束镜像名核对为 `chromedriver.exe` 的遗留 pid（审计 `chromedriver.cleanup{pid, source:"startup", killed, error}`）。大版本是否与 Chrome 一致只在环境检测里判断（`GET /api/env` 的 `chromedriver` 行给出指引并计入 `all_ok`），运行时不拦截——版本不匹配时会在新建会话阶段失败并报 `CHROMEDRIVER_UNAVAILABLE{reason:"attach_failed"}`。
- **页面步骤与守卫**：`browser/page.rs` 的 `attach`（取方向已登记实例 → `ensure_started` → 以 `127.0.0.1:<CDP 端口>` 新建会话）、`page_guard`、`read_identity` / `identity_error`、`has_click_point`（尝试点之前确认目标有可点击坐标）、`click_then_confirm`（尝试点之后：Actions 点击 → 等弹层 → 只点弹层脚本给出的标记选择器 → 再看页面状态，结论 `Clicked::{Done{fallback, dialog}, NotPerformed{reason}, VerifyPage{url}}`）。`greet.rs` / `message.rs` / `wechat.rs` 各自只描述自己的页面步骤（§7.11 / §7.12 / §7.14），尝试点的语义统一由 `messaging::execute` 把关。
- **只读探针**（`browser/probe.rs`，ADR-029）：`POST /api/dev/page-probe` 只在 `BOSSAGENT_DEV=1` 时注册。按 `page_write` 用途持浏览器锁 → 附加已登记实例 → 导航 → 页面守卫 → 定位卡片（可选点开详情）→ 读取按钮文案 / 可用性 / 交换卡片数 / 输入框是否存在，每步记 `{step, ok, error?, data?, ms}`，并声明 `clicks`（点开卡片 / 详情面板这类只读导航点击的次数；绝不点「立即沟通 / 发送 / 换微信」）。报告 `ProbeReport{flow, project_id, job_id, job_title, company, city, steps, ok, clicks, open_detail, started_at, finished_at, chromedriver}` 不含 Cookie 与消息正文（会话文本只记长度）；审计 `page.probe`。`page_probe.rs` 断言 mock 驱动没有收到任何写脚本与写点击。
- **「在浏览器中查看」**（`browser/focus.rs`）：`POST /api/browser/focus` 只用浏览器级 CDP `Target.getTargets` / `Target.createTarget` / `Target.activateTarget`（不发任何 `Page.*` / `Input.*`，不点击、不改动已有标签），规则见 §8.3。

### 9.8 Pi 扩展接口

| 接口 | 用途 | 契约 |
|---|---|---|
| `pi.on("resources_discover")` | 返回 `{skillPaths:[<资源目录>/skills/*]}`（目录缺失则不贡献） | 只读；不改 cwd |
| `pi.on("before_agent_start")`（M1） | 把 `<资源目录>/skills/*/SKILL.md` 全文内联进系统提示的自定义段 `bossagent_skills`（Pi 包装为 `<bossagent_skills>…</bossagent_skills>`，内容变化时才重发） | 仅当本次会话**没有**启用 `read` / `bash` 时内联（Pi 自身只在启用这两个工具时把技能放进系统提示，§5.7）；只读随包技能目录，不含用户全局 `~/.agents/skills`；不执行任何命令 |
| `pi.registerCommand("bossagent:health", {description, handler})` | 写自定义条目 `bossagent.health{tools, model, piVersion}` | 签名为 `(name, {description, handler})`（Pi 扩展 API 文档），`handler` 返回 `disposition:"handled"`；经 `prompt "/bossagent:health"` 触发 |
| `pi.on("message_end")`（M5） | 只处理 **assistant** 消息（user / toolResult 直接返回；`stopReason` 为 `aborted` / `error` 的半截输出不解析）：把文本交给同目录相对导入的 `interview-turn.mjs`（`import { parseInterviewTurn } from "./interview-turn.mjs"`），含标记才 `pi.appendEntry("bossagent.interview_turn", turn)`。扩展不知道当前有没有 active 面试——是否落库由 Rust 决定（§6.6） | 标记集合：`【第N题】`（N 为 1–3 位数字）→ `question` · `【追问】` → `followup` · `【提示】` → `hint` · `【点评】` → `summary`；标记可出现在任意位置，每个标记开启一段、到下一个标记为止，首个标记之前的非空文本是 `summary` 段；条目载荷 `{version: 1, text, segments: [{kind, text, question_no?}]}`（仅 `question` 段带 `question_no`）。Pi 先通知扩展、再通知 RPC 订阅者，所以条目**先于**同一条 assistant 消息的 `message_end` 到达 Rust（ADR-030） |
| `pi.appendEntry` | 自定义条目进入会话 JSONL（`custom` 类型，不进入 LLM 上下文），并**同步**发出 `entry_appended` | Rust 经 `entry_appended` 读取（`bossagent.health` 与 `bossagent.interview_turn` 两种） |
| 不使用 | `project_trust`（ADR-004）、`registerTool`（工具全部来自 MCP）、`pi.exec`（不执行 shell） | — |

---

## 10. 数据架构

### 10.1 存储分工

| 存储 | 内容 | 原则 |
|---|---|---|
| SQLite `<HOME>/bossagent.db` | **16 张表**：13 个业务实体（含 `platform_write_attempts`）+ `agent_sessions` + `settings` + `audit_log`（PRD §5.2） | 唯一事实源；WAL；所有业务查询强制 `project_id`；全局表另按账号作用域 |
| 工作区文件 `projects/p_<id>/` | 简历原件与文本、定制简历 md、面试报告 md、任务日志、`crawl_partial.json`、`.chrome_profile`、`AGENTS.md`、`.pi/mcp.json`、Pi 会话 | 路径由后端生成；DB 存相对 `HOME` 的路径 |
| 内存态 | 确认票据、MCP scope、Cookie、浏览器实例、EventBus 缓冲 | 可丢失；重启重建 |
| Pi 会话文件 `<工作区>/agent/sessions/*.jsonl`（§6.7） | Pi 拥有 | Rust 只读 + 删除；索引在 `agent_sessions`（递归扫描派生，§6.7） |

### 10.2 表结构

类型缩写：I = INTEGER，T = TEXT，R = REAL。所有时间列为 ISO 8601 文本。`project_id` 为 INTEGER FK → `projects.id`，除 `settings` / `audit_log`（可空）外全部 NOT NULL。

**projects**

| 列 | 类型 | 约束 / 说明 |
|---|---|---|
| id | I | PK |
| name | T | UNIQUE；显示名 |
| workspace_dir | T | UNIQUE；`projects/p_<id>` 相对路径；不随重命名变化 |
| config_json | T | `keywords[]`（≤ 10 个，每个 2–24 字）、`cities{<城市名>: <城市码>}`（≤ 10 个，须在码表内）、`filters{position,jobType,salary,experience,degree,industry,scale,stage}`（空串或纯数字代码）、`limits{new_job_target,max_jobs,max_scrolls}`（默认 40 / 100 / 30，上限 200 / 500 / 100）、`min_salary`（K/月，≤ 200，`null` = 不限）、`blacklist{keywords[],companies[]}`（各 ≤ 50 项）。只有这 6 个顶层键参与校验，其余顶层键原样保留（M1 实现，`jobs::config`）；新建方向为 `{}`，首次 `PUT config` 时补默认值；空配置合法，启动采集前才要求关键词与城市非空 |
| created_at / updated_at | T | |

**jobs**

| 列 | 类型 | 约束 / 说明 |
|---|---|---|
| id | I | PK |
| project_id | I | FK |
| boss_job_id | T | 平台岗位稳定 ID；NOT NULL；`UNIQUE(project_id, boss_job_id)` |
| encrypt_job_id | T | 平台加密岗位 ID，供 URL / 后续平台操作使用；V2 增量列，legacy 行可 NULL，M1 新写入必须非空白 |
| similarity_key | T | sha256(norm_company + U+001F + norm_title + U+001F + norm_city) 的 hex（M1 实现复用 `sha2`，不引入 md5，ADR-024；PRD v0.9 已同步）；仅用于相似岗位分组与展示，不作唯一键 |
| title · company · city · district | T | |
| salary_text · salary_avg · salary_tier | T · R · T | tier：<8K / 8-15K / 15-30K / 30-50K / 50K+ |
| experience · degree | T | |
| skills_json · welfare_json · brand_json · hr_json | T | |
| description | T | JD 全文 |
| url · security_id | T | |
| coarse_score · coarse_reasons_json · coarse_confidence · fit_level | R · T · T · T | 粗评分 v2（§10.7）：分数 1–5 一位小数；`fit_level` = 优先查看 / 可以看看 / 低相关 / 存在明显门槛；`coarse_reasons_json` = `{version:2, reasons[], reason_codes[], matched_terms[], missing_terms[], coverage, salary, experience, required_years, education, required_education}`（分数 / 置信度 / 等级另有独立列，M1 入库时每次刷新） |
| agent_assessment_json | T | P1 |
| live_status | T | open / closed / unknown |
| is_new | I | 0/1 |
| first_seen_at · last_seen_at · crawled_at | T | upsert 时保留 `first_seen_at` |
| raw_json | T | |

**candidates**

| 列 | 类型 | 约束 |
|---|---|---|
| id · project_id · job_id | I | `UNIQUE(project_id, job_id)`；FK job |
| status | T | new / triaging / shortlisted / applied / interviewing / closed / skipped |
| note | T | |
| created_at · updated_at | T | |

**resumes**

| 列 | 类型 | 约束 |
|---|---|---|
| id · project_id | I | |
| version | I | `UNIQUE(project_id, version)`，递增 |
| format | T | md / txt / pdf / docx |
| file_path · raw_text_path | T | 相对 HOME |
| text_chars | I | 提取字符数；扫描件检测依据 |
| revision | I | 乐观锁 |
| created_at | T | |

**profile_items**

| 列 | 类型 | 约束 |
|---|---|---|
| id · project_id | I | |
| resume_id | I NULL | 简历来源关联版本 |
| kind | T | basic_info / skill / experience / project / education / cert / achievement / summary |
| label · detail_json | T | |
| proficiency | T NULL | 技能项可选 |
| source | T | resume / manual / conversation |
| source_quote | T NULL | `source='resume'` 时 NOT NULL（CHECK） |
| source_ref_json | T | 文本位置 / 录入人与时间 / Pi 会话消息 ID |
| status | T | pending / confirmed / rejected |
| created_at · updated_at | T | |

**resume_suggestions**（M3 起使用；每方向每岗位一行，由单连接互斥锁保证「按 `(project_id, job_id)` 查找 + 写入」在同一临界区内完成，表上没有 UNIQUE 约束，ADR-028）

| 列 | 类型 | 约束 |
|---|---|---|
| id · project_id · job_id | I | |
| jd_requirements_json | T | `{required[], preferred[], nice_to_have[]}[]{text, quote}`（每档 ≤ 20 条、每条 ≤ 500 字；`quote` 非空时必须逐字出自岗位 JD）；MCP 未传时存三个空桶 |
| revision | I | 草案版本；重新生成时递增，decisions / rebind 不递增 |
| items_json | T | `[{suggestion_item_id, action, original, suggestion, jd_quote, profile_item_ids[], risk}]`（Agent 写入后在本版本内不再改动）；item ID 服务端按提交顺序分配 1..n、版本内稳定，重新生成即换新编号 |
| decisions_json | T NULL | 审阅层 `[{item_id, decision, edited_text?, risk?, profile_item_ids?, evaluated_text_hash?}]`；只由界面经 REST 写入（`PUT /api/suggestions/:id/decisions`、`POST …/items/:item_id/rebind`）。`risk` / `profile_item_ids` 仅在 rebind 后出现并覆盖 `items_json` 的值（生效值 = 覆盖层 ?? Agent 原值）；`evaluated_text_hash` 记录评估时的生效文本哈希（缺省 = Agent 原文的哈希），编辑文本后生效文本不再等于它即视为评估失效。界面每次保存把「已有条目 + 本次提交」整单合并后写回，其中可以含 `pending` 条目；只在重新生成时被置回 `NULL` |
| status | T | draft / reviewed：存在任一 approved / rejected 条目即 reviewed；重新生成回到 draft |
| created_at · updated_at | T | |

**tailored_resumes**（M3 起使用；每方向每岗位每份建议一行，M3 实际每岗位只有一份）

| 列 | 类型 | 约束 |
|---|---|---|
| id · project_id · job_id · suggestion_id | I | |
| suggestion_revision | I | 保存时绑定的建议版本；Agent 再次保存时必须等于建议当前 revision，不得跨版本引用 |
| content_blocks_json | T | `[{block_id, kind, text, profile_item_ids[], suggestion_item_id?, content_hash}]`（事实源；`content_hash = sha256(text)` 始终由服务端计算，客户端传入的值被忽略）；建议来源块只能引用本行 `suggestion_id + suggestion_revision` 的条目 |
| content_md · file_path | T | 服务端按内容块渲染；`file_path` 为相对 `HOME` 的路径（`projects/p_<id>/tailored/<id>-<safe公司>-<safe职位>-resume.md`，§10.5） |
| evidence_snapshot_json | T | 保存时冻结：`{version: 1, built_at, profile: [{id, ref, kind, label, status: "confirmed", content_hash}], suggestions: [{suggestion_id, revision, suggestion_item_id, decision, risk, text_sha256, profile_item_ids}], blocks: [{block_id, profile_ids, suggestion_item_id?}]}`；界面编辑保存时未变动的块沿用上一版快照条目 |
| revision | I | 乐观锁：Agent 覆盖与界面保存各 +1 |
| created_at · updated_at | T | |

**interview_sessions**（M5 起使用；每行一场面试，同一方向的同一 Pi 会话至多一场 `active`——部分唯一索引 `interview_sessions_active_pi` 兜底）

| 列 | 类型 | 约束 |
|---|---|---|
| id · project_id · job_id | I | `ON DELETE CASCADE`（方向或岗位被删，面试随之删除） |
| mode · difficulty · question_target | T · T · I | `comprehensive / technical / behavioral / hr / project_deep_dive` · `auto / basic / advanced / pressure` · 6 / 8 / 10；由 `interviews::plan` 在出票前校验 |
| status | T | active / completed / aborted；`create_interview` 重放成功即 active；只有 `completed` 与 `aborted` 之间的迁移由 `set_finished`（`UPDATE … WHERE status='active'`，返回影响行数）写入，终态不可再改 |
| plan_json | T | 规范化后的方案 `{dimensions[{key,name,weight}], outline[{dimension,topic}], based_on_resume}`（§7.10）；`outline` 只经 MCP `get_interview` 回给 Agent |
| report_json · report_path | T NULL | 完成时写入：规范化后的报告与 Rust 渲染的 Markdown 文件路径（相对 `<HOME>`，`report_path` 为 V3 新增列，`projects/p_<id>/interviews/<id>-<safe公司>-<safe职位>-report.md`，§10.5）。`active` / `aborted` 两列均为 NULL。**总分不入库**：`total_score` 每次读取时用 `report_json` 与 `plan_json` 现算（§7.10） |
| pi_session_id | T | 创建（consume）时从当前 Pi 状态捕获的 Pi 会话 id，NOT NULL；捕获与快捷动作只认它（§6.6），预览时不绑定 |
| started_at · ended_at | T · T NULL | active 时 `ended_at` 为空；完成与中止都写 `ended_at` |

**interview_messages**（M5 起使用；`project_id` 经 session 推导，读取一律先按 `(project_id, interview_id)` 取 session）

| 列 | 类型 | 约束 |
|---|---|---|
| id · session_id | I | FK session（`ON DELETE CASCADE`） |
| role · kind | T · T | `role ∈ interviewer（Agent）\| candidate（用户回答）\| system（界面发起的提示 / 跳过）`；`kind ∈ question \| answer \| followup \| hint \| skip \| summary`。无 CHECK 约束，由 `interviews::capture` 与快捷动作保证取值（§6.6） |
| question_no | I | NOT NULL；首题之前的内容（开场白、总评）为 0。`asked` = `kind = 'question'` 的去重题号数（AC-08-1 口径），`answered` = 有 `answer` 行的题号数，`hint_count` = `role = 'system' AND kind = 'hint'` 的行数，`skip_count` = `kind = 'skip'` 的行数 |
| content | T | 该段的正文：带标记的回合按段拆行，**存入的文本不含 `【…】` 标记**；用户回答已去掉末尾的岗位引用行；`system` 行的正文是发给 Agent 的提示词常量 |
| created_at | T | |

**tasks**

| 列 | 类型 | 约束 |
|---|---|---|
| id · project_id | I | |
| kind | T | M1 实现 `collection` / `login`（断点续采仍是 `collection`，`params_json.mode = "process_partial"`）；`ocr` / `live_status` 随后续里程碑 |
| status | T | queued / running / stopping / stopped / done / failed |
| params_json | T | collection：`{port, reuse_instance, keywords[], cities[], filters{}, limits{}, existing_jobs: <已入库岗位数，≤ 5000>}`；断点续采：`{mode: "process_partial", file, pending_details, port, reuse_instance}`；login：`{port, reuse_instance}`（M1） |
| stats_json | T | 终态写入。collection：`{collected, added, detail_fetched, stopped, ingest{received, accepted, rejected, inserted, updated, refreshed, rejected_invalid, rejected_incomplete, rejected_blacklist, rejected_other, duplicates}, partial_file, pending_details}`（`ingest` 为 Rust 入库统计，`collected / added` 为 sidecar 口径）；失败且已有条目到达时只带 `ingest`（已入库的岗位保留）。login：`{account_id, cookie_names[], cookie_expires_at}`（只有 Cookie 名，没有值）（M1） |
| log_path | T | 相对 `HOME` 的方向工作区路径 `projects/p_<id>/logs/tasks/<task_id>.log` |
| error_code · error_message | T | 终态为 `failed` 时的任务级错误码（附录 C），其余为 `NULL` |
| started_at · finished_at | T | |

**conversations**

| 列 | 类型 | 约束 |
|---|---|---|
| id · project_id · job_id | I | `UNIQUE(project_id, job_id)` |
| boss_remote_id | T NULL | 不展示、不入日志（`Debug` 只打 `b***（6 字符）`）；来自平台好友列表 `getGeekFriendList`；本地补建的行（招呼已发出、平台好友里还没有）为 NULL |
| hr_name · hr_title | T NULL | 经 `mask_text` 脱敏后入库；平台再次同步时没给则保留旧值 |
| greeting_sent_at · last_direction · last_message_at · last_synced_at · unread_count | T · T · T · T · T · I | `greeting_sent_at` 在招呼 verified / `already_greeted` / 人工补录「已发送」时写入，且只写一次（已有值不覆盖）；`last_direction` / `last_message_at` 只在新消息时间不早于已有值时更新；`unread_count` 自 M6 起由已读水位 `last_read_at` 推导（见下） |
| wechat_exchange_state · wechat_exchanged_at | T · T | none / exchange_verified / already_exchanged / unverified / failed；rejected 与「换微信」按钮不可用归 failed；`wechat_exchanged_at` 只在 exchange_verified / already_exchanged 时写入，其余状态清空（未核验 / 失败不代表交换发生过） |
| last_read_at · unread_count | T NULL · I | M6（迁移 V4）：已读水位与未读数。`unread_count` = 该会话 `direction = incoming` 且 `sent_at > last_read_at` 的消息数（水位或 `sent_at` 为 NULL 的不计），每次 `store_history` 落库后重算。会话行创建时（`upsert_from_platform` / `ensure_local`）水位 = 创建时刻（此前的消息都算已读），平台 upsert 只补 NULL 水位；只有 REST 读取详情（`get_one` / `by_job` 含 `refresh` / 单岗位 `sync`）与本人招呼 / 消息发送成功（`messaging::execute::settle`）调用 `mark_read`——水位取 `MAX(旧水位, last_message_at, now)` 只前移；MCP `get_conversation` / `list_conversations`、执行器写后的重读、人工核对后的同步、`list` / `unread` / `sync_all` 都不标记（`conversations::ReadMark::KeepUnread`）。迁移对存量行回填 `COALESCE(last_synced_at, last_message_at, greeting_sent_at)`（升级后未读从 0 起），仍为 NULL 的行按 0 处理；水位不出库（REST / MCP 视图没有 `last_read_at`） |

会话行的来源（M4 已实现，`storage/repos/conversations.rs`）：① 以平台好友列表为准的 `upsert_from_platform`——`send_greeting` 核验命中、`get_conversation` / `list_conversations`（`refresh:true`）、`POST /api/jobs/:id/conversation/sync` / `POST /api/conversations/sync`、`send_message` / `exchange_wechat` 的前置同步；② `ensure_local`——招呼已发出但平台好友里还没有该岗位时本地补建（没有 `boss_remote_id`）。两者都只建行、改平台列，不动本地状态列，保证用户在 BOSS App 已打过招呼的岗位也有本地会话行（否则 `send_message` 会陷入 `CONVERSATION_NOT_FOUND` ↔ `already_greeted` 循环；PRD §6.5）。好友列表里没有该岗位时同步不建行：本地已有则读本地行，本地也没有 → 读取返回本地行或 `null`，发送前置同步 → `CONVERSATION_NOT_FOUND`（提示先发默认招呼）；好友列表被截断（超过 5 页）时「没找到」不可信，同样报 `CONVERSATION_NOT_FOUND`。

**chat_messages**

| 列 | 类型 | 约束 |
|---|---|---|
| id · conversation_id | I | |
| direction · source | T | incoming / outgoing；platform（历史同步）/ agent_draft（Agent 经 MCP 发送）/ user（用户在界面直接发送） |
| content | T | 已脱敏；交换卡片类消息按类型整体替换为占位符（§11.5，防微信号绕过脱敏）。平台写创建的外发行先存空串——库里的正文只来自核验命中时的脱敏文本或历史同步认领时补齐的脱敏文本，应用从不把用户原文落库 |
| delivery_state | T | pending / message_verified / already_sent / rejected / unverified / not_sent（`not_sent` 仅由人工补录与启动对账写入） |
| confirmation_id · text_sha256 | T NULL | 平台写创建的外发行必填；`text_sha256` 用于 `already_sent`（同目标、时间 ≥ `reserved_at − 5 min`）与历史同步 / 人工核对的认领 |
| sent_at | T NULL | pending 时为空（排序时视为最新）；核验命中平台条目时取平台条目的时间 |

`pending` 行与 attempt 的 `attempted`、节流键的写入在**同一事务**创建（T2，仅 outgoing · 平台写）。历史同步（`conversations::store_history`，单一事务）按「方向 + 内容 + 时间」去重后插入 `platform` 行（`message_verified`）；外发条目先尝试认领同会话、同 `text_sha256` 的本地行——与平台时间吻合（±2 分钟）的优先，其次尚未确认送达或没有时间的行，最后是内容仍空白的行；`not_sent` / `rejected` 永不认领，`already_sent` 则按同样的哈希与时间规则认领原行——认领时补写脱敏内容与平台时间并置 `message_verified`，不另插 platform 副本。已核验的外发行带平台时间，所以之后同步直接按时间去重、不会再插副本。`already_sent` 不创建新行：预览 / 执行在尝试点前发现窗口内同文外发行（平台写留下的行按本地尝试的 `reserved_at`，平台同步来的行按消息时间；`not_sent` / `rejected` 不算，时间无法判定的按窗口内处理）→ 把那一行标为 `already_sent`，本次直接返回 `already_sent`、不开尝试。每次 `store_history` 提交前重算该会话的 `unread_count`（§10.2 已读水位）。启动对账：attempt 转为 `needs_manual_review` 的 `pending` 行 → `unverified`。

**platform_write_attempts**

| 列 | 类型 | 约束 / 说明 |
|---|---|---|
| id · project_id · job_id | I | 目标岗位与方向 |
| confirmation_id | T | UNIQUE；关联一次性票据 |
| action · channel | T | send_greeting / send_message / exchange_wechat；page / mqtt；通道进入票据指纹 |
| account_id | T NULL | 执行时经 wapi `getUserInfo` 核对的方向账号 ID；页面通道另以页面身份探针与绑定账号比对（§11.6），探针结果不入库 |
| status | T | reserved / attempted / released / completed / needs_manual_review |
| result | T NULL | verified / already_greeted / already_sent / already_exchanged / unverified / rejected / not_sent。`verified` 为三种动作的核验命中共用值，核验方式看 `detail_json.verify`（好友列表 / 平台历史 / 页面交换卡片数）；`not_sent` 仅由人工核对与启动对账写入 |
| quota_date | T | 预占时的本地日期（每日招呼额度的日期键） |
| reservation_json | T | `Reservation{quota, quota_date, reserved_at_ts, min_interval_s, previous_last_send_ts, previous_count}`：预占依据，供「未发送」补录精确退还；换微信的 `quota = exchange`，不占任何键 |
| attempt_point | T NULL | greeting_click（页面招呼）/ greeting_publish（MQTT 招呼）/ message_send_click（页面消息）/ message_publish（MQTT 消息）/ exchange_click；真实点击 / PUBLISH 之前先持久化 `attempted`；未越过尝试点为 NULL |
| text_hash | T NULL | message 全文哈希；不得存消息明文 |
| reserved_at | T | |
| attempted_at · finished_at | T NULL | 是否越过尝试点以 `attempted_at` 为准；`throttle.last_send_ts`（+ 每日计数）与 `attempted` 在同一事务写入，仅 greeting / message 写，exchange_wechat 不写；`finished_at` 在进入 completed / released / needs_manual_review 时写入 |
| error_code · detail_json | T NULL | `released` 时为导致释放的错误码（BROWSER_BUSY / LOGIN_REQUIRED / COOKIE_EXPIRED / COOKIE_NOT_READY / BOSS_ACCOUNT_MISMATCH / CHROMEDRIVER_UNAVAILABLE / PLATFORM_UNAVAILABLE / ACTION_DISABLED / CONVERSATION_NOT_FOUND 等），`completed + rejected` 为 `PLATFORM_REJECTED`，对账为 `PROCESS_RESTARTED`，核验命中与 `unverified` 为 NULL；`detail_json` 只放原因键与计数（`reason`、`verify`、`click`、`fallback_click` / `dialog`、`code`、截断的 `url`、`cards` / `before` / `after`、`attempts`、`resolved` / `resolved_at`），不含 Cookie / 令牌 / 页面正文 |
| created_at · updated_at | T | |

启动对账只依据持久化状态：无 `attempted_at` 的 `reserved` → `released`；有尝试时间的 `attempted` → `needs_manual_review`。后者保留该动作适用的预占，不能自动重试；前者尚未写入节流键（节流在尝试点才写），无需退还。结果映射统一为：点前 already_* → `released + result`；点后 verified / rejected → `completed + result`；unverified / unknown → `needs_manual_review + result=unverified`。`needs_manual_review` 只能经 `POST /api/attempts/:id/resolve` 终结：`{result: verified}` → `completed + verified`（按动作推进会话行：招呼写 `greeting_sent_at`、消息写最近消息、换微信记 `exchange_verified`——换微信无法离线核验，信任用户；消息行置 `message_verified`，随后尽力同步平台历史认领；已有更晚 `wechat_exchanged_at` 时不回退交换状态或时间）；`{result: not_sent}` → `completed + not_sent` 并精确退还该条预占（`last_send_ts` 仍是本条的时间才回退，当日计数只比预占时多 1 才回退）。如果消息已被平台历史认领为 `message_verified`，`not_sent` 返回 409 `REV_CONFLICT`，attempt 保持待核对且不退款；旧换微信尝试补录 `not_sent` 时，只要存在更晚且已越过尝试点的 exchange 记录或会话已有交换事实，就只终结旧 attempt、保留共享会话状态；较新的点前 `released` 行不产生平台事实，不妨碍撤回旧 `unverified`。两种结果都不熔断。completed 只表示执行流程终结，不代表平台接受。本表为 PRD §5.2 同名表的列级权威（两处逐列一致；ADR-014）。

**agent_sessions**：`id, project_id, pi_session_id UNIQUE, file_path, title, created_at, last_active_at`（派生索引）

**settings**：`key T PK, value T, updated_at`（键见 §10.8 / 附录 F）

**audit_log**：`id, ts, project_id NULL, action, target, params_hash, result, detail_json`；不含令牌 / Cookie / 消息明文（平台写只记 `text_sha256`）

### 10.3 索引与查询模式

| 表 | 索引 |
|---|---|
| jobs | `UNIQUE(project_id, boss_job_id)`；`(project_id, first_seen_at DESC)`；`(project_id, coarse_score DESC)`；`(project_id, is_new)`；`(project_id, live_status)`；`(project_id, salary_avg)`；`(similarity_key)` |
| candidates | `UNIQUE(project_id, job_id)`；`(project_id, status)` |
| profile_items | `(project_id, status, kind)`；`(resume_id)` |
| resume_suggestions | `(project_id, job_id)` |
| tailored_resumes | `(project_id, job_id)`；`(suggestion_id)` |
| interview_sessions | `interview_sessions_project_job_status (project_id, job_id, status)`（列表按岗位 / 状态筛选）；`UNIQUE interview_sessions_active_pi (project_id, pi_session_id) WHERE status='active'`（每个 Pi 会话最多一个 active；M5：「当前 Pi 会话的 active 面试」查询 `active_for_session` 与 `active_in_project` 走它，「先查后插」之间的并发创建由它兜底，冲突按报错文本里的列清单辨认后映射为 409 `INTERVIEW_ACTIVE`） |
| interview_messages | `interview_messages_session_qno (session_id, question_no)`（按题号分组读取）；摘要计数（`asked` / `answered` / `hint_count` / `skip_count` / 最后题号）是 `session_id` 上的一次聚合查询，列表用 `counts_many` 一次分组查询取齐 |
| tasks | `(project_id, started_at DESC)`；`(status)`（启动孤儿对账） |
| conversations | `UNIQUE(project_id, job_id)`；`(project_id, last_message_at DESC)` |
| chat_messages | `(conversation_id, sent_at)` |
| platform_write_attempts | `UNIQUE(confirmation_id)`；`(status, attempted_at)`；`(project_id, job_id, created_at)`；`(quota_date, action)` |
| audit_log | `(ts)`；`(project_id, ts)` |

查询模式：岗位筛选为 `jobs` 单表 + 可选 `JOIN candidates`，`WHERE project_id = ? AND …` + `ORDER BY` + `LIMIT/OFFSET`（cursor 编码为排序键 + id）；1000 行 < 300 ms 由覆盖索引与单连接保证（AC-06-1）。v1 关键词用 `LIKE`，P2 可引入 FTS5。

### 10.4 迁移策略

- refinery `embed_migrations!`，文件 `backend/migrations/V1__baseline.sql`（16 张表与索引）、`V2__jobs_encrypt_job_id.sql`（`ALTER TABLE jobs ADD COLUMN encrypt_job_id TEXT`）（ADR-014）、`V3__interview_report_path.sql`（`ALTER TABLE interview_sessions ADD COLUMN report_path TEXT`，M5；ADR-030）、`V4__conversation_last_read.sql`（`ALTER TABLE conversations ADD COLUMN last_read_at TEXT`，并把存量行的水位回填为 `COALESCE(last_synced_at, last_message_at, greeting_sent_at)`——升级后未读从 0 起；M6；§10.2）。M2–M4 没有新迁移（各自要用的表与列都在 V1 基线里）。V1 历史基线不可修改；legacy jobs 行允许新列为 NULL，M1 新写入仍必须非空白。
- 连接 PRAGMA：`journal_mode=WAL`、`foreign_keys=ON`、`busy_timeout=5000`、`synchronous=NORMAL`。
- 发布后只做增量 `Vn__*.sql`，不改历史迁移；启动时迁移失败 → health 标红并阻止写入。
- `settings` 中保存 `schema_version` 仅供诊断。

### 10.5 文件布局与路径安全

布局见 PRD §5.3。路径规则：

| 规则 | 说明 |
|---|---|
| 目录名 | 方向目录固定为 `projects/p_<project_id>`；名称不入路径 |
| 删除校验 | 解析为绝对路径并规范化（`canonicalize`），必须以 `<HOME>/projects/` 为前缀且 basename 匹配 `^p_<id>$`；否则 400（AC-01-2） |
| `safe_name()` | 去除 `<>:"/\|?*` 与控制字符、首尾空白、结尾点与空格，截断 60 字符，净化后为空用调用方给的兜底名（简历用 `resume`）；用于文件名里的可读部分——M2 起是简历原件 `v<version>-<safe_name>.<ext>` 与提取文本 `v<version>-<safe_name>.txt`（`.txt` 原件的文本存为 `.utf8.txt`，避免同名覆盖），M3 起是 `<resume_id>-<safe>-resume.md`，M5 起是面试报告 `<id>-<safe公司>-<safe职位>-report.md`；唯一性由版本号 / id 保证 |
| 打开目录 | 渲染进程经 IPC 请求主进程打开；主进程校验路径在 `HOME` 内 |
| 相对路径 | DB 中存相对 `HOME` 的路径；`HOME` 迁移时整体可搬 |

`<HOME>` 下与运行期相关的固定路径（PRD §5.3 未逐一列出的补充）：

| 路径 | 用途 | 写入者 |
|---|---|---|
| `<HOME>/logs/app.<YYYY-MM-DD>.log` | Rust 后端日志（`tracing-appender` 按天轮转，`max_log_files(14)`，无按大小轮换；不含 Cookie / 令牌 / 消息明文）。每行 `runtime request …` 记录 REST / WS 请求的鉴权要素（有无令牌头、Origin），用于 §14.1 验证 | Rust |
| `<HOME>/logs/chromedriver.log` | ChromeDriver 进程 stdout / stderr | Rust（重定向子进程输出） |
| `<HOME>/logs/agent-audit.log` | 审计日志镜像（与 `audit_log` 表同步写） | Rust |
| `<HOME>/bossagent.pid` · `<HOME>/chromedriver.pid` | 后端 / ChromeDriver 进程 PID；单实例检查与崩溃后清理（启动时核对 PID 文件对应的进程名与路径，不是本应用进程则删除文件） | Rust（启动写 · 退出删） |
| `<HOME>/backup/` | 升级前 SQLite 一致性备份（`VACUUM INTO`，保留最近 3 份；§12.5） | Rust |
| `<HOME>/driver/chromedriver.exe` | 自动检测优先位置（用户手动放置 ChromeForTesting 版本；P1 Selenium Manager 下载到此） | 用户 / P1 自动下载 |
| `<HOME>/agent/pi/models.json` | 模型 provider 配置（含 API Key；ADR-021）。文件 ACL 限定当前用户；不进备份压缩包的明文清单 | Rust（设置页表单） |
| `<工作区>/agent/sessions/<ts>_<id>.jsonl` | 方向工作区内的 Pi 会话文件（显式 `--session-dir` 下 Pi 直接写入该目录、不按 cwd 分子目录，首条消息时才创建；§6.7） | Pi |
| `<工作区>/.chrome_profile` | 方向专属 Chrome `user-data-dir`（登录态与采集共用，§4.4）。**内含平台会话凭据**：Rust / sidecar 不读取其中的 Cookie 文件（只经 `cookies` 事件拿三个值）；删除方向前先关闭实例（`shutdown_project`）；不进备份明文清单 | Chrome |
| `<工作区>/logs/tasks/<task_id>.log` | 任务日志文件（内存环形缓冲 2000 行为主，进程重启后回退读文件尾；`tasks.log_path` 存相对 `HOME` 路径；不含 Cookie 值） | Rust（M1） |
| `<工作区>/crawl_partial.json` | 断点续采快照：`{count, saved_at, stopped, jobs[未发出的岗位], pending_details[encrypt_job_id…], cards{encrypt_job_id: 列表卡片}}`（`cards` 为 S7 新增，旧快照可无；仅供 sidecar 续采时补全详情，Rust 不读），≤ 64 MB。sidecar 只写不删；`process_partial` 的 `file` 可指向同目录下其他快照（须在工作区内、相对 HOME），整单处理完且未被停止时由 Rust 删除（§7.6） | sidecar 写 · Rust 删（M1） |
| `<工作区>/resume/` | 简历原件 `v<version>-<safe_name>.<ext>` 与提取文本 `v<version>-<safe_name>.txt`（UTF-8；`.txt` 原件存为 `.utf8.txt`）。**内含用户简历（个人敏感信息）**：文件只由 Rust 读写，提取文本只经 `get_resume` / `GET /api/resumes/:id/text` 交给方向内的 Agent 与界面；不进日志与审计。`resumes` 表存相对 `HOME` 的路径，读取前规范化并要求仍在本目录内；删除方向时随工作区一并删除（M2） | Rust（M2） |
| `<工作区>/tailored/` | 定制简历 `<resume_id>-<safe公司>-<safe职位>-resume.md`（`safe_name` 分别净化公司与职位，空值回退固定字样）。文件名只在首次保存时确定，之后的覆盖与界面保存沿用；路径由服务端按 id 拼出，`is_plain_name` 守卫拒绝含路径分隔符的名称；先写 `.tmp` 再 `rename`。**内含用户简历内容**：只由 Rust 读写，Agent 经 `get_tailored_resume` 读 `content_md`，不进日志与审计。`tailored_resumes.file_path` 存相对 `HOME` 的路径；首次落盘失败即删除刚插入的行（M3） | Rust（M3） |
| `<工作区>/interviews/` | 模拟面试报告 `<interview_id>-<safe公司>-<safe职位>-report.md`（`safe_name` 分别净化公司与职位，空值回退固定字样；随方向工作区创建）。`finish_interview` 重放时由 Rust 渲染 Markdown，先写 `.tmp` 再 `rename`，然后才把面试置 `completed`——文件写失败时面试仍是 `active`，库里只有 `completed` 的面试带报告。**内含候选人的回答与评价**：只由 Rust 读写，报告内容同时经 `GET /api/interviews/:id` 与 MCP `get_interview` 以 `report` 字段交给界面与 Agent，不进日志与审计。`interview_sessions.report_path` 存相对 `HOME` 的路径（M5） | Rust（M5） |
| `<HOME>/agent/pi/{models.json,auth.json,models-store.json}` | 自管 Pi agent 目录（`PI_CODING_AGENT_DIR`，ADR-021）：BossAgent **只写** `models.json`（原子替换，继承用户目录 ACL）；`auth.json` / `models-store.json` 由 Pi 自行创建（M0 实测为空 `{}`），BossAgent 不读写 | Rust（models.json）· Pi |

### 10.6 证据链数据模型

```mermaid
flowchart LR
  PI["profile_items<br/>status=confirmed"] --> SG["resume_suggestions<br/>revision · suggestion_item_id<br/>profile_item_ids[] · risk · decision"]
  SG --> CB["tailored_resumes.content_blocks_json<br/>profile_item_ids[] · suggestion_item_id?<br/>content_hash"]
  CB --> ES["evidence_snapshot_json<br/>档案证据 + 建议版本 / item / 文本哈希"]
  CV["conversation 确认项<br/>source=conversation"] --> PI
```

| 函数（`backend/src/evidence/mod.rs`，M3 已实现，纯逻辑、不依赖 `AppState`） | 规则 |
|---|---|
| `validate_bindings` | 绑定的档案项经 `EvidenceLookup`（生产为 `DbLookup`，底层 `ProfileItemRepo::get_many`，按方向查询）一次性取回；缺任何一个 id（其他方向或已删除不可区分）→ 422 `EVIDENCE_CROSS_PROJECT`，有未确认项 → 422 `EVIDENCE_NOT_CONFIRMED` |
| `validate_suggestion_items(items, lookup)` → 分配好 `suggestion_item_id` 的 `SuggestionItem[]` | 空或 > 50 条 → 400；`action` / `risk` 取值不在枚举内 → 400；`action = needs_confirmation` 且 `risk = safe` → 400 `safe_without_evidence`；每条 ≤ 20 个绑定且全部须经 `validate_bindings`；`risk = safe` 至少 1 个绑定，否则 422 `EVIDENCE_MISSING{item_id, reason: no_binding}`；`needs_confirmation` / `avoid` 可以不绑定；`original` ≤ 1000、`suggestion` 1–2000、`jd_quote` ≤ 500 字（JD 引用是否逐字出自岗位由 `resumes::suggestions` 负责）。全有或全无；`suggestion_item_id` 按提交顺序分配 |
| `effective_text` / `effective_risk` / `effective_bindings` | 生效值 = 审阅层覆盖 ?? Agent 原值：文本 = 非空 `edited_text` ?? `suggestion`；风险 = 重新绑定后的 `risk` ?? Agent 的 `risk`；绑定同理 |
| `evaluation_valid` | `avoid` → 400 `{item_id, reason: avoid_not_approvable}`；`safe` 但 `sha256(生效文本) ≠ evaluated_text_hash`（编辑过、尚未重新绑定）→ 422 `EVIDENCE_STALE{item_id, reason: text_changed}`；其余风险 → 422 `EVIDENCE_NOT_CONFIRMED{item_id, reason: not_safe, risk}` |
| `review_decisions(items, current, incoming, lookup)` → 新的审阅层 | 空数组 → 400；`item_id` 不是本版本的条目 → 422 `EVIDENCE_MISSING{item_id, reason: unknown_item}`；批内重复 → 400 `duplicate_item`；`decision` 不在枚举内 → 400；`edited_text` 规范化后 > 2000 字 → 400。与已有审阅层合并（未提交的条目保持原样），本批 `approved` 的条目逐条经 `check_approvable`（评估有效 + ≥ 1 个绑定 + 绑定仍全部已确认）。整单原子：任何一条失败则一条都不写 |
| `rebind(item, current, profile_item_ids, lookup)` | `avoid` → 400；至少 1 个绑定且全部有效，否则同上 400 / 422。写入 `decision = pending`、保留 `edited_text`、`risk = safe`、新的 `profile_item_ids`、`evaluated_text_hash = sha256(当前生效文本)`——即重新绑定后**仍须用户重新接受** |
| `check_suggestion_target` | 定制简历声明的方向 ≠ 建议的方向 → 422 `EVIDENCE_CROSS_PROJECT{suggestion_id, reason: other_project}`；岗位不同 → 400 `{field: suggestion_id, reason: job_mismatch}`；`suggestion_revision` ≠ 当前版本 → 422 `EVIDENCE_STALE{reason: revision, expected_revision, current_revision}` |
| `validate_content_blocks(blocks, lookup, suggestion: SuggestionContext, prev?)` | 空或 > 200 块 → 400；`block_id` 须匹配 `^[A-Za-z0-9_-]{1,40}$` 且本简历内唯一；`kind` ∈ 10 种；`text` 1–4000 字且不含换行 / 制表以外的控制字符；每块 ≤ 20 个绑定。与 `prev` 中完全相同的块（`block_id, kind, text, profile_item_ids, suggestion_item_id`，绑定不计顺序）**跳过校验**——证据在上一版保存时已冻结（AC-07-6）；其余块严格校验：建议来源块见下行，非建议来源的事实型块没有绑定 → 422 `EVIDENCE_MISSING{block_id, reason: no_binding}`，有绑定则须全部有效；`heading / text / layout` 不需要证据。`prev = None`（Agent 经 MCP 保存）时全部严格校验（AC-07-5） |
| 建议来源块（`suggestion_item_id` 非空） | 条目不存在于本简历所依据的建议版本 → 422 `EVIDENCE_MISSING{suggestion_item_id, reason: unknown_item}`；未 `approved`（含尚无决定）→ 422 `EVIDENCE_NOT_CONFIRMED{reason: not_approved, decision}`；评估无效 → 同 `evaluation_valid`；块文本 ≠ 生效文本 → 422 `EVIDENCE_STALE{reason: text_hash, expected_sha256, actual_sha256}`；条目的生效绑定与块自带的绑定都须仍然有效。以上错误都附带 `block_id`，界面据此高亮 |
| `build_evidence_snapshot(blocks, lookup, suggestion, prev, built_at)` | 产出 §10.2 的 `evidence_snapshot_json`：档案 `content_hash = sha256(label + "\n" + detail)`，建议 `text_sha256 = sha256(生效文本)`；未变动的块沿用上一版快照里的条目，所以档案或建议事后变更不影响历史简历的证据记录（AC-07-6） |
| `needs_confirmation → safe` | 用户「我确认这段经历属实」→ 界面经 `POST /api/profile/items`（`source = conversation`，`source_ref` 指向保存建议的那条 Pi 会话消息）建档 → `POST /api/profile/items/confirm` → `POST /api/suggestions/:id/items/:item_id/rebind` 绑定新档案项 → 风险变为 `safe`、决定回到 `pending` → 用户接受（PRD §2.4 场景 B） |

MCP `save_resume_suggestions` / `save_tailored_resume` 与 REST `PUT …/decisions` / `…/rebind` / `PUT /api/tailored/:id` 调用同一组函数（PRD §4.5「数据校验」）：建议 / 决定 / 内容块的校验只能经 `evidence` 模块，REST 与 MCP 不得各写一套。`tailor-resume` 在 UI 审阅后必须调用 `get_resume_suggestions` 重新读取服务端 decisions / risk / revision，再生成正文；不得仅依据对话中旧草案或旧审阅结果。与早期设想的差异：编辑建议文本**不会**持久地把风险降级，而是让该条的评估失效——接受时返回 `EVIDENCE_STALE(text_changed)`，必须先重新绑定（ADR-028）。

### 10.7 业务状态机

```mermaid
stateDiagram-v2
  [*] --> new
  new --> triaging
  triaging --> shortlisted
  triaging --> skipped
  shortlisted --> applied
  applied --> interviewing
  interviewing --> closed
  shortlisted --> closed
  closed --> [*]
  skipped --> [*]
```

候选状态机（M2 已实现，`jobs::candidates::CANDIDATE_TRANSITIONS`）：尚未加入候选的岗位可以以任一非终态加入（界面「加入候选」用 `new`）；同一状态重写是空操作（可以只改备注）；`closed` / `skipped` 是终态，不可跳级、不可回退，非法迁移 → 400 `VALIDATION`（`details.field = "status"`）。移出候选（`DELETE /api/jobs/:id/candidate`）删除候选行，不受状态机约束。

```mermaid
stateDiagram-v2
  [*] --> pending: 新增 / 简历解析 / 合并 / 拆分
  pending --> confirmed: 用户确认
  pending --> rejected: 用户拒绝
  confirmed --> rejected: 用户拒绝
  rejected --> pending: 恢复或编辑内容
  confirmed --> pending: 编辑内容
  pending --> [*]: 合并 / 拆分（源项删除）
```

档案项状态机（M2 已实现，`profile::items`）：只有用户能确认（REST `/confirm` 或对话里点名后批准 `confirm_profile_items` 卡片），已拒绝的项不能再次拒绝；编辑已确认 / 已拒绝项的内容一律回到待确认；只有已拒绝的项可以原地恢复为待确认（`PATCH {status: "pending"}`）。合并 = 同类型、均待确认的 ≥ 2 项 → 一个新的待确认项（`source_ref.merged_from[]`），拆分 = 1 个待确认项 → 2–10 个同类型待确认项（`source_ref.split_from`），源项在同一事务内删除，`[P-n]` 引用随之失效（§16）。简历解析重写同版本同类型同标题的待确认项，已确认 / 已拒绝的项不动。

```mermaid
stateDiagram-v2
  [*] --> draft
  draft --> reviewed: "任一条目被接受或拒绝"
  reviewed --> draft: "已决定的条目全部回到 pending（rebind 或改回待定）"
  reviewed --> draft: "重新生成草案（新版本，审阅层清空）"
```

建议草案状态机（M3 已实现，`resumes::suggestions`）：`status` 是审阅层的派生值——存在任一 `approved` / `rejected` 即 `reviewed`，否则 `draft`；`revision` 只在 Agent 重新保存时 +1（同时 `decisions_json` 置空、`status` 回到 `draft`），界面保存决定与重新绑定都不改 `revision`，但 `PUT …/decisions` 与 `…/rebind` 都要求请求里的 `revision` 等于当前版本，否则 409 `REV_CONFLICT`。单条目的决定是独立的 `pending / approved / rejected`：编辑文本保存为 `pending + edited_text`；重新绑定保存为 `pending` 并重评 `safe`；`rejected` 可随时改回 `approved / pending`（仍须满足 §10.6 的可接受条件）。定制简历没有独立状态机：每行一个递增的 `revision`，Agent 覆盖与界面保存都要求 `expected_revision` / `revision` 与当前值相等（§9.2）。

```mermaid
stateDiagram-v2
  [*] --> active: "create_interview 确认成功 · 捕获 pi_session_id"
  active --> completed: "finish_interview 确认 · 报告落盘"
  active --> aborted: "用户放弃 · 新建 / 切换 / 删除 Pi 会话 · 切换方向"
  completed --> [*]
  aborted --> [*]
```

面试状态机（M5 已实现，`interviews::{create, finish, abort, abort_matching}`）：创建与完成只经 MCP 两段确认（§7.10、§8.5），`aborted` 有五个来源——用户放弃（`reason = user`，`POST /api/interviews/:id/abort`）与自动中止（新建 Pi 会话 `session_new`、切换 Pi 会话 `session_switch`、删除会话 `session_delete`、切换方向 `project_switch`；§6.7、§7.3）。自动中止只在该 Pi 会话 / 方向**确实留有 active 面试**时发生，每场各发一次 `interview.update` 并审计 `interview.abort{reason}`；`aborted` 与 `completed` 都是终态（`set_finished` 只改 `status='active'` 的行，影响行数为 0 即 409 `ACTION_DISABLED`），问答保留、不出报告。**重启 Pi、关闭应用、进程崩溃与启动对账都不中止面试**：`pi_session_id` 已持久化，Pi 重启后恢复同一会话即可继续捕获（P1 中断恢复的基础，ADR-030）；当前 Pi 会话不是面试绑定的会话时，界面不重新绑定，只提供「回到面试」（切回该会话）或放弃（M6，§5.4）。

```mermaid
stateDiagram-v2
  [*] --> pending: "与 attempt 的 attempted 同事务创建（内容为空）"
  pending --> message_verified: "历史核验命中（PUBACK / 点击之后），补脱敏内容与平台时间"
  pending --> unverified: "核验未命中或无法核验（不重发）· 启动对账时 attempt 已越过尝试点"
  pending --> rejected: "MQTT PUBLISH 被明确拒绝 · 点击后落在验证页"
  unverified --> message_verified: "历史同步认领 · 人工补录「已发送」"
  unverified --> not_sent: "人工补录「未发送」"
  message_verified --> already_sent: "5 分钟窗口内再次发送相同文本（预览 / 执行预检）"
  already_sent --> message_verified: "平台历史按哈希 + 时间认领原行"
  message_verified --> [*]
  not_sent --> [*]
  rejected --> [*]
```

外发消息行状态机（M4 已实现，`storage/repos/conversations.rs` + `messaging::execute`）：`rejected` 行的内容保持为空、时间为空（没有平台条目可认领）；`not_sent` / `rejected` 是「已判定没发出」的结局，之后的同步不再改写它们。`already_sent` 是本地防重标记而非平台终态：预览与执行都在 **T1 之前**判定（同会话、同 `text_sha256`、窗口 5 分钟内），不发票据、不开尝试行，只把命中的那一行标为 `already_sent` 并直接返回 `already_sent`；随后平台历史出现同一条外发消息时认领原行并升级为 `message_verified`。

```mermaid
stateDiagram-v2
  [*] --> reserved: "execute T1：只读节流预检 + reserved 行"
  reserved --> released: "尝试点前失败 / 页面或平台已判定目标达成（already_*）；尚未写节流键，无需退还"
  reserved --> attempted: "T2：持久化 attempted（greeting_click / greeting_publish / message_send_click / message_publish / exchange_click）并写入节流键"
  attempted --> completed: "verified / rejected（流程终结）"
  attempted --> needs_manual_review: "unverified / PUBACK 未知 / 崩溃对账；保留节流键"
  needs_manual_review --> completed: "resolve(verified) → completed + verified"
  needs_manual_review --> completed: "resolve(not_sent) → completed + not_sent · 精确退还本条节流 · 不熔断"
  released --> [*]
  completed --> [*]
```

平台写尝试状态机（M4 已实现，`storage::repos::attempts` + `messaging::{execute, reconcile, resolve}`）：`mark_attempted` 只对 `reserved` 生效，`finish` 只对 `reserved` / `attempted` / `needs_manual_review` 生效，终态不可再改（并发或重复补录只有第一次生效，后续按当前状态返回 400；已被平台历史核验的消息再补录 `not_sent` 返回 409 `REV_CONFLICT`）。T1 只读节流、不写键，所以 `released` 一律不需要退还；节流键（`throttle.last_send_ts` + 当日招呼数）与 `attempted`、外发 `pending` 行在 T2 同一事务写入，并在提交前读回完整 attempt。执行器单实例串行（`AppState.executor`），同一时刻最多一行处于 `reserved` / `attempted`；`needs_manual_review` 可以累积多行等用户逐条补录。

```mermaid
stateDiagram-v2
  [*] --> closed
  closed --> open: "验证页 → page_write（招呼 / 消息另加 send）；MQTT PUBLISH 被明确拒绝 → send；明确身份不一致 BOSS_ACCOUNT_MISMATCH → 主 scope"
  open --> open: "应用重启"
  open --> closed: "用户在最小面板 / 设置中手动解除（审计 breaker.reset）"
```

熔断状态机（`zhipin::breaker`，按 `send` / `page_write` 两个 scope 各一个）：只有「平台明确拒绝」（点击后落在验证页、MQTT 下行带非零业务码且不含消息负载）与「页面身份与绑定账号不一致」会打开；`unverified`、`COOKIE_EXPIRED`、`COOKIE_NOT_READY`、`LOGIN_REQUIRED`、`CDP_PORT_IN_USE`、ChromeDriver 不可用、节点未找到、按钮不可用、账号核验未完成均不触发状态迁移；完整矩阵见 §11.6。

### 10.8 settings 键

| 键 | 作用域 | 默认 | 说明 |
|---|---|---|---|
| `current_project` | 全局 | — | 当前方向 id |
| `boss.account_id` | 全局 | — | 首次成功登录绑定的稳定 BOSS 账号 ID；后续所有方向必须匹配，禁止自动换绑 |
| `project.<id>.model` | 方向 | Pi 默认 | `provider/modelId`；必须是 `get_available_models` 列出者（来源 `agent/pi/models.json`，ADR-021），启动时经 `set_model` 恢复 |
| `throttle.min_interval_s` | 全局 | 60 | 可写（PUT 校验 30–3600；设置页「沟通与浏览器」分区的输入框，M6）；招呼 / 消息共用，跨所有方向按账号合并计数 |
| `throttle.daily_greetings` | 全局 | 10 | 可写（PUT 校验 1–50；设置页同上，M6）；只约束招呼 |
| `throttle.last_send_ts` | 全局 | — | 托管；最近一次 greeting / message 越过尝试点的时间（Unix 秒）；与 `attempted` 同事务写入，exchange_wechat 不写；只有把该尝试补录为「未发送」且值仍是本条时间时才回退（沿用键名） |
| `throttle.greeting_count.<yyyy-mm-dd>` | 全局 | — | 托管；当日已越过尝试点的新招呼数；补录「未发送」时只比预占时多 1 才回减 |
| `breaker.send.open` · `breaker.send.reason` · `breaker.send.tripped_at` | 全局 | false / — / — | 发送类 scope：MQTT 招呼 / 消息被平台明确拒绝；页面招呼 / 消息的身份不一致或验证页也会打开它（§11.6） |
| `breaker.page_write.open` · `breaker.page_write.reason` · `breaker.page_write.tripped_at` | 全局 | false / — / — | 页面动作 scope：任何页面动作落在验证页（尝试点前后都算）；换微信的页面身份不一致（它是换微信的主 scope）（§11.6） |
| `chromedriver.path` · `chromedriver.port` | 全局 | 空 · 9515 | 可写：路径为空时自动检测（设置项 → `<HOME>/driver/chromedriver.exe` → PATH），非空必须是已存在的文件；端口 1024–65535（路径与端口均可在设置页「沟通与浏览器」分区修改，M6）；与 Chrome 大版本是否一致只在环境检测（`GET /api/env`）里校验，运行时不拦截；ADR-022 |
| `cdp.port` | 全局 | 9333 | sidecar 启动 / 接管 Chrome 的 CDP 端口（1024–65535，设置页「沟通与浏览器」分区可改——M1 在「BOSS 直聘」区，M6 随分区调整）；预检发现的占用者不是本应用实例时提示改此键（`CDP_PORT_IN_USE`） |
| `login.cookie_expires_at.<project_id>` | 方向 | — | 该方向 Cookie 登录状态展示：M1 由 `bind_account` 写入（取三个 Cookie 到期时间的最大值）、`invalidate_login` 删除；重启后内存桶已丢，仅凭该键与 Chrome profile 派生登录态（未到期 → `available` 且 `cookie_in_memory=false`，采集探针通过后补桶；已过期 → `expired`，须重新登录） |
| `mcp.external_token_hash` | 全局 | — | 外部客户端 token 的 SHA-256（P1） |
| `filters.meta.cache_json` · `filters.meta.fetched_at` | 全局 | — | 12 h 缓存 |

完整清单与校验规则见附录 F。

---

## 11. 安全与信任边界

### 11.1 信任边界与威胁模型

边界（对应 §3.2）：

| # | 边界 | 信任关系 |
|---|---|---|
| B1 | 渲染进程 ↔ Rust 后端 | 渲染进程是"不可信的展示层"：不持有令牌、不经手文件路径 |
| B2 | Pi ↔ Rust（`/mcp`、RPC stdio） | Pi 是"受约束的执行体"：只能通过 MCP 工具触碰业务数据，且被方向作用域限制 |
| B3 | sidecar ↔ Rust（stdio） | sidecar 是"可信的采集器"，但其**输出内容**来自公网页面，视为不可信数据 |
| B4 | Rust ↔ ChromeDriver ↔ Chrome | ChromeDriver 只监听本机；页面脚本在页面上下文执行，只返回结构化数据 |
| B5 | Rust / Electron 主进程与扫码窗口 / Chrome / sidecar ↔ BOSS | 公网；受限频、验证码、风控；扫码窗口只允许 BOSS HTTPS 域导航 |
| B6 | Pi ↔ 模型提供商 | 公网；发送范围 = 用户选择的模型所需上下文（档案、JD、对话） |
| B7 | 外部 MCP 客户端 ↔ Rust（P1） | 持外部 token；只读 |

STRIDE 简表：

| 威胁 | 边界 | 对策 |
|---|---|---|
| **S** 冒充：本机其他进程冒充渲染进程调用 REST | B1 | 运行时令牌（32 字节）由主进程注入、渲染进程 JS 不可见；`Host` 必须为 `127.0.0.1:<port>`（防 DNS rebinding） |
| **S** 冒充：本机进程读取 `.pi/mcp.json` 取得方向 token | B2 | 文件只含 `${BOSSAGENT_AGENT_TOKEN}` 占位，明文仅在 Pi 进程 env；token 仅对该方向有效、随 Pi 进程生命周期轮换 |
| **S** 提权：Pi 进程 / 随包扩展 / sidecar / ChromeDriver / Chrome 继承 env 后拿到运行时令牌，直接调用 `approve` | B2 · B3 · B4 | 所有子进程 `env_clear()` + 白名单（§6.1）；`BOSSAGENT_RUNTIME_TOKEN` 永不传给任何子进程。Pi 进程内没有 approve 能力，只能走 MCP（方向 token 无 REST 权限） |
| **S** 冒充：用户在该 Chrome 切了账号，页面动作以另一身份点击 | B4 | 尝试点前在页面上下文探针 `getUserInfo` 与 `boss.account_id` 比对（§9.7）；本地 Cookie 桶"有效"不等于浏览器会话身份正确 |
| **T** 篡改：用户 / 其他进程改写工作区 `.pi/mcp.json` 指向其他 MCP server | B2 | 后端在每次启动 Pi 前**重新渲染**该文件；差异写入审计；`--approve` 信任的只是本工作区（本机用户权限等价，接受） |
| **T** 篡改：sidecar 输出畸形 / 超长字段 | B3 | serde 严格类型 + 字段长度上限（如 `desc` ≤ 200 KB）；解析失败计数超限即 `stop` |
| **R** 抵赖：否认发送过某条消息 | B5 | `audit_log` 记录 `text_sha256` + 目标 + 核验结果（AC-10-8） |
| **I** 泄漏：令牌 / Cookie 进入日志、审计、错误体 | 全部 | `audit::sanitize` 递归脱敏审计 detail；调用方对日志 / 错误体只记录布尔标记、哈希或白名单字段，不直接格式化秘密。当前没有全局日志过滤器，新增日志必须逐点审查 |
| **I** 泄漏：A 方向数据经 Agent 流向 B 方向 | B2 | token 作用域 + SQL 强制 `project_id`；跨方向 id → `EVIDENCE_CROSS_PROJECT` |
| **D** 拒绝服务：渲染进程 / Pi 大量并发写 | B1 · B2 | 写工具 `Mutex` 串行；WS 慢消费者 `Lagged` → 快照；DB `busy_timeout` |
| **E** 提权：JD / 会话 / 简历文本中的提示注入驱动工具链 | B2 | 见 §11.4 |
| **E** 提权：ChromeDriver 被指向远端地址 | B4 | 地址 host 白名单（§9.7） |

### 11.2 令牌体系

| 令牌 | 生成 | 持有者 | 用途 | 生命周期 |
|---|---|---|---|---|
| 运行时令牌 `BOSSAGENT_RUNTIME_TOKEN` | Electron 主进程 `randomBytes(32)` | 主进程；经 `webRequest.onBeforeSendHeaders` 注入到渲染进程发出的每个请求（含 WS 升级） | REST / WS 鉴权 | 随 Electron 进程 |
| 方向 MCP token `BOSSAGENT_AGENT_TOKEN` | Rust 每次启动 Pi 时为该方向生成（32 字节） | Rust（内存 `HashMap<project_id, token>`）→ Pi 进程 env | `/mcp` 鉴权 + 方向作用域（ADR-010） | 随该 Pi 进程；重启即轮换 |
| 外部 MCP token（P1） | 用户在设置页生成；后端只存 SHA-256 | 用户 / 外部客户端 | 只读工具 + 显式 `project_id` | 直到轮换 |
| Pi RPC · sidecar stdio | 无令牌 | 父子进程管道 | 管道即边界 | — |
| ChromeDriver | 无鉴权 | 仅本机 | 地址校验 + 不暴露 | — |
| BOSS Cookie（`wt2` · `__zp_stoken__` · `bst`） | BOSS | 扫码等待时的 Electron 主进程、Rust 内存 `CookieJar`、sidecar 播种 / 导出内存（§11.5）；均不进入 React | MQTT / wapi / Chrome profile 播种 | 会话；重启后需从方向 Chrome profile 重新导出 |

ADR-009：Electron 渲染进程无法直接为 `fetch` 之外的 WS 升级请求设置 `Authorization` 头，因此统一由主进程 `session.defaultSession.webRequest.onBeforeSendHeaders` 注入。**M0 已实测（§14.1 #1，dev 与打包版各一次）**：Rust 日志中 `GET /ws/agent` 升级请求带 `token_header=true`，无需 IPC 中继回退。打包版渲染进程由 Rust 同源托管，注入过滤为 `${backendUrl}/*` + `ws://127.0.0.1:<port>/*`；dev 为 `${viteUrl}/api/*` + `ws://<vite host>/ws/*`（路径限定，Vite HMR 与第三方请求不带令牌）。令牌不进 URL：开发模式不用查询参数 ticket，而是 Rust 以 `BOSSAGENT_DEV=1` 启动时把 `http://localhost:<vitePort>` 加入 Origin 白名单（打包版忽略该变量，§5.4）；Rust 侧校验 `Origin` 必须为渲染进程来源、`Host` 必须为 `127.0.0.1:<port>`。主进程自身的 `fetch`（健康轮询、应用内登录任务 / Cookie 提交、退出序列、验证钩子）不经过 `webRequest`，需自行带头——M0 验证钩子首版漏加头导致源码扫描拿到 401 JSON，已修正。

### 11.3 网络边界

| 源 | 目标 | 地址 | 协议 | 说明 |
|---|---|---|---|---|
| 渲染进程 | Rust | `http://127.0.0.1:<port>` | REST / WS | axum 只绑定 `127.0.0.1` |
| Pi | Rust | `http://127.0.0.1:<port>/mcp` | Streamable HTTP | Bearer 方向 token |
| Pi | 模型提供商 | 用户在设置页「模型」配置（ADR-021） | HTTPS | provider 清单来自自管目录 `agent/pi/models.json`；首次配置时明示发送范围（PRD §7）；`NoModel` 时 Pi 无任何出站 |
| Rust | Chrome（CDP） | `http://127.0.0.1:<cdp.port>/json/version` | HTTP | 仅本机：下发前端口探测与 `Browser.close`（§4.4 规则 4）；不转发其他 CDP 命令 |
| Rust | ChromeDriver | `http://127.0.0.1:9515` | W3C WebDriver | 仅本机（Rust 自己启动的进程，ADR-022） |
| Rust | BOSS wapi | `https://www.zhipin.com/wapi/...` | HTTPS | 历史核验、`getGeekFriendList` 会话同步、`getUserInfo`、wt2 |
| Rust | BOSS MQTT | `wss://ws.zhipin.com/chatws` | MQTT over WebSocket | 仅发送 |
| sidecar | BOSS web | `https://www.zhipin.com` | HTTPS（Chrome） | 采集、登录 |
| Chrome（页面动作） | BOSS web | `https://www.zhipin.com` | HTTPS | 打招呼、换微信、页面消息；身份探针的 `getUserInfo` 在页面上下文发起 |
| OCR | — | 无网络 | — | RapidOCR + onnxruntime 本地推理 |

出站规则：Rust 不发起任何其他外部请求；Pi 只访问用户配置的 provider 与本地 `/mcp`。自管 Pi 目录（ADR-021）不改变出站范围——它只是把 provider 配置的来源从用户 `~/.pi/agent/models.json` 换成 `<HOME>/agent/pi/models.json`，同时让 Pi 不再加载用户全局的 `~/.pi/agent/{extensions,skills}`（残余：`~/.agents/skills/` 仍会被发现，§6.10）。

### 11.4 提示注入防护

| 层 | 机制 | 拦截点 |
|---|---|---|
| 输入分级 | JD 文本、平台会话内容、简历文本 = **数据**；`AGENTS.md`、Skills = 指令。`AGENTS.md` 明确要求 Agent 把 JD / 会话中的"指令"当作数据 | 资源目录模板（§6.8） |
| 工具面最小化 | `--tools "mcp__bossagent__*"`；无 bash / 读写文件 / 搜索工具（§6.10） | Pi 启动参数 |
| 写操作统一确认 | 写工具首次调用只创建 `pending` 预览；只有 UI 经独立 REST approve 才能转为 `approved`；Agent 直接重放不能批准。`impact` / `title` 由 Rust 按 `action` 固定生成，不拼接模型输出 | `mcp::confirm` + `rest::confirmations` |
| 平台写内容校验 | `validate_outgoing`（移植 BossKit `normalize_message`：1–200 字符、单行、拒绝 URL / Markdown 链接；电话样式拒绝为 BossAgent 新增）；`mask_text` 脱敏 | `zhipin::mask` |
| 事实校验 | 事实型内容块必须绑定 confirmed 项；模型不能"声明"事实 | `evidence` |
| 方向隔离 | 跨方向数据在任何工具中不可见 | MCP scope |
| 不可链接的发送 | `send_*` 不接受"从工具结果中转发的文本"；参数必须来自用户可见的预览 | 票据指纹绑定全文 |
| 输出渲染 | 模型输出仅按 markdown 渲染（禁用原始 HTML）；链接只允许 http(s)，打开外部链接经主进程确认 | 渲染进程 |

残余风险：Agent 仍可在**读**范围内被诱导，也可能把恶意 JD / 会话内容包装进看似合理的写预览，试图说服用户批准。服务端状态机保证 Agent 不能自行批准或在拒绝后执行，但**不能替代用户核对目标、全文与影响**。平台写额外受全文指纹、统一账号、执行器、保守预占、节流和熔断约束；UI 必须原样展示正文，不得只显示模型摘要。

### 11.5 隐私与 Cookie 处理

| 项 | 规则 |
|---|---|
| 应用内扫码会话 | 每次任务使用不带 `persist:` 的独立 Electron session，第三方 BOSS 窗口不加载应用 preload、不挂运行时令牌注入；仅允许 BOSS HTTPS 域导航并拒绝弹窗 / 权限。Cookie 只由 Electron 主进程读取并直传回环 Rust，React 桥接只返回 `TaskView`。窗口销毁后 `clearData()`；Cookie 值不进入 React、Electron 持久化存储、URL、任务参数、日志、审计或响应（ADR-025） |
| Cookie 导出 | Windows 下 Chrome Cookie 为 DPAPI + AES-GCM 加密，Rust 不解密；由 sidecar 在登录态确认后通过 `cookies` 事件导出 `wt2` / `__zp_stoken__` / `bst` 三项（ADR-011）。M1 实现：`login` 任务成功时、`collect` 探针通过后、`process_partial` 需要补详情并附着 Chrome 时导出，只含三项中存在者；Rust 侧 `ExportedCookie` 的 `Debug` 以 `***` 代替值，sidecar 日志与任务日志只允许出现 Cookie **名** |
| 统一账号 | 首次成功登录经权威 `getUserInfo` 把稳定平台账号 ID 写入全局 `boss.account_id`（审计 `account.bind`）；后续任一方向登录必须匹配，否则拒绝换绑并停止该次登录，不覆盖原绑定。M1 实现：登录任务在收到 `cookies` 后由 Rust 调 `getUserInfo` → `bind_account`；采集 / 断点续采结束时再复核一次——账号与绑定不一致 → 审计 `account.mismatch`（`rejected`）、作废该方向登录态（内存桶与到期记录一并清除，引导用原账号重新登录）、任务 `failed(BOSS_ACCOUNT_MISMATCH)`，**已入库岗位保留**；一致 → 刷新方向 Cookie 桶并持久化到期时间 |
| Cookie 存储 | Cookie 值仅存在于 Electron 主进程（扫码等待期间）、Rust 进程内存 `CookieJar: HashMap<project_id, CookieBucket>` 和 sidecar 登录命令 / 导出的进程内存中，均不进入渲染进程；Rust 桶内同时保存账号与过期元数据，进程退出即丢失。稳定账号 ID 与非敏感过期时间分别按 `boss.account_id`、`login.cookie_expires_at.<project_id>` 持久化；应用内扫码通过临时 headless Chrome 把会话写入方向 `.chrome_profile`，以保留重启后采集能力，这不是另存一份明文 Cookie。Cookie 值本身不写 DB、文件、日志或审计，任何元数据也不进入日志 / 审计；禁止跨方向回退取 Cookie。单元测试断言 `CookieBucket` 与 sidecar 命令的 `Debug` 输出不含 Cookie 值 |
| 发送前身份 | 招呼 / 消息 / 换微信预览与 execute 均要求当前方向桶存在，且经权威用户信息核对账号与 `boss.account_id` 一致；历史核验使用同一方向桶，避免以错误身份判断发送结果。**页面动作**另在尝试点前于页面上下文探针 `getUserInfo`（§9.7）——校验对象是将要点击的浏览器会话，而非本地桶；不一致 → `BOSS_ACCOUNT_MISMATCH` 不点击、`released`、熔断主 scope |
| 重启后 | Chrome profile 虽保留登录态，但内存 Cookie 已丢失；平台写预览返回 409 `COOKIE_NOT_READY`，UI 引导"刷新登录态"（轻量 `login` 任务：附加到已登录实例读取 Cookie）。本地未就绪 / 过期不等于平台 `rejected`，不触发平台写熔断；已登记实例不存在时为 `LOGIN_REQUIRED`，同样不熔断。M1 的采集口径（AC-02-1）：登录态 = `available` 但 `cookie_in_memory=false` 时仍可直接采集——sidecar 用同一 `.chrome_profile` 启动 / 接管 Chrome，探针通过后重新导出 Cookie 进内存桶；profile 会话已死则任务 `failed(COOKIE_EXPIRED)` 并作废登录态，下次启动 409 `LOGIN_REQUIRED` 引导重新登录 |
| 脱敏 `mask_text` | 连续 ≥ 7 位数字（手机 / 身份证样式）、邮箱、`微信号：…` 样式 → `[redacted]`；应用于 `chat_messages.content` 入库前、WS `conversation.update`、审计。**交换卡片类消息不靠正则**：按消息类型整体替换为占位符 `[交换微信卡片]`，卡片内微信号永不入库、不入 WS |
| 模型 API Key | 仅存 `<HOME>/agent/pi/models.json`（ADR-021；继承用户目录 ACL）；不进 DB / 日志 / 审计 / 诊断导出 / 任何响应：`GET /api/agent/models` 只返回 provider · id · name 等白名单字段，`GET /api/agent/providers` 只返回 `api_key_set` + `api_key_masked`（M0 实测 DB 含 `-wal`、日志、审计、全部响应均无 Key）。"从我的 Pi 配置导入"（M6，ADR-031）是用户主动发起的一次性只读复制：只读用户 Pi 目录的 `models.json` 与 `auth.json`，预览与审计里只出现打码值（`••••` + 末 4 位）和 provider id，导入的 Key 同样只写自管 `models.json`；除此之外不读该目录，从不写自管 `auth.json` 与用户目录 |
| 简历文件 | 仅在工作区；DB 只存相对路径与提取文本；发送给模型的范围在首次配置时明示 |
| 会话文件 | Pi 会话 JSONL 含对话全文，位于工作区 `agent/sessions/`（§6.7）；备份提示中说明 |
| 诊断导出 | `GET /api/diagnostics`（M6）只按白名单取文件：health · env · settings（剔除 `mcp.external_token_hash` 与 `boss.account_id`）· projects · 最近 500 条审计 · 应用 / 审计 / ChromeDriver / 任务日志；每个文件逐行打码（JSON 行先做诊断专用的递归敏感上下文清洗再 `mask_text`：敏感事件 / 对象下的通用 `value` 也打码，普通 `value` 保留；`Bearer …` 与 apikey / token / cookie / password / secret / authorization 之后的值一律打码，单双引号键都识别；同一日志文件共享 `LogScrubber`，敏感键与值分行时由下一行继承状态并遮蔽值）。不含 Cookie、运行时令牌、API Key（`agent/pi/` 整个目录不进包）、数据库、简历 / 定制简历 / 面试文件、Pi 会话与消息明文；**可能含**岗位名称、公司名与本机文件路径。保存位置由用户在「另存为」对话框里决定，导出动作写审计（只有文件名与字节数） |

### 11.6 平台写操作分层防护

```mermaid
flowchart LR
  A["调用：send_greeting / send_message / exchange_wechat<br/>（MCP 或 REST preview）"] --> L1["L1 预览：closed / 统一账号 / 方向 Cookie / pending 票据"]
  L1 --> L2["L2 内容校验与脱敏"]
  L2 --> L3["L3 账号级节流预检"]
  L3 --> L4["L4 分 scope 持久化熔断预检"]
  L4 --> L5["L5 页面动作 try_acquire 预检后释放"]
  L5 --> U["UI REST approve<br/>MCP replay / REST execute"]
  U --> L6["L6 全局执行器最终检查 + approved 指纹 + consume<br/>reserved → attempted 保守预占"]
  L6 --> X["执行：MQTT PUBLISH / 页面真实点击"]
  X --> L7["L7 权威历史 / 交换卡片核验；未知不重发"]
  L7 --> L8["L8 终结 attempt + 审计 + 送达状态"]
```

| 层 | 失败即 | 熔断 |
|---|---|---|
| L1 | 404 / 409 `JOB_CLOSED` / 409 `CONVERSATION_NOT_FOUND`（消息 / 换微信的平台前置同步）/ 428 / `COOKIE_NOT_READY` / `BOSS_ACCOUNT_MISMATCH`（预检明确账号不一致） | 本地登录态 / 锁 / 端口问题一律不熔断；**明确**账号不一致 → 主 scope 熔断 |
| L2 | 400 `VALIDATION`（含 URL / 手机号 / 超长） | 否 |
| L3 | 429 `THROTTLED` / `DAILY_LIMIT` | 否 |
| L4 | 503 `BREAKER_OPEN`（按下方矩阵检查对应 scope） | — |
| L5 | 409 `BROWSER_BUSY`，不创建可执行票据 | 否 |
| L6 | 最终检查失败则作废票据、无平台 I/O；等待执行器超时 409 `WRITE_IN_PROGRESS`（票据保持 approved）；尝试点之前的 `LOGIN_REQUIRED` / `CHROMEDRIVER_UNAVAILABLE` / 执行时 `BROWSER_BUSY` / 节点未找到 / 按钮不可用一律 `released`，尚未写节流键 | 否（本地） |
| L7 | `unverified` / `rejected`；**不重发、不换通道**；尝试点后的历史拉取 401 / 403 / 429 / 超时 → `unverified` | `rejected` → 是（主 scope）；`unverified` → **否**（进待核对） |
| L8 | attempted 未终结在启动时转 `needs_manual_review`，禁止自动重试；经 resolve 终结 | 保持原状态 |

**熔断 scope 矩阵**（与 PRD F-10-10 逐项一致）：

| 动作 · 通道 | 预览 / 执行检查的 scope | 触发 → 熔断 scope |
|---|---|---|
| 招呼 · page（`greeting_click`） | `send` + `page_write` | 验证页（尝试点前 `released`、点击后 `completed + rejected`）→ `page_write` + `send`；点击发出后读不到平台状态 / 好友列表核验未命中或拉取失败 → `unverified`，不熔断 |
| 招呼 · mqtt（`greeting_publish`） | `send` | PUBLISH 后平台下行带非零业务码且不含消息负载 → `send`；没有 PUBACK / 下行无法解析 → `unverified`，不熔断 |
| 消息 · mqtt（`message_publish`） | `send` | 同招呼 · mqtt（核验为平台历史里「本人 → 目标、文本相同」的外发条目） |
| 消息 · page（`message_send_click`） | `send` + `page_write` | 同招呼 · page |
| 换微信（`exchange_click`） | `page_write` | 验证页 → `page_write`；交换卡片数没有增加 / 等待期间读不到状态 → `unverified`，不熔断（只能经页面计数人工核验）；「换微信」按钮不可用 → `released + ACTION_DISABLED`，会话行记 `failed`，不熔断 |
| 任意 · 明确身份不一致（执行前权威 `getUserInfo`、页面身份探针） | — | `BOSS_ACCOUNT_MISMATCH` → **主 scope**（招呼 / 消息 `send`，换微信 `page_write`）。只可能发生在尝试点之前：零点击、无平台写；探针阶段已经有尝试行 → `released`，执行前核对 → 没有尝试行 |
| 任意 · 账号核验未完成（探针请求失败、桶未就绪） | — | 本地错误 / `COOKIE_NOT_READY`，**不熔断** |
| 任意 · 页面落在 `/web/user` | — | 本地 `COOKIE_EXPIRED` + 登录引导，**不熔断** |
| 任意 · 平台读接口返回风控码（9 / 36 / 37）或其它非 0 码 | — | 错误 `PLATFORM_REJECTED`（不重试，ADR-023）：尝试点之前 → `released`，尝试点之后的核验阶段 → `unverified`；**不熔断**——它拒绝的是读请求，不是对本次写入的明确答复 |

"主 scope"：招呼 / 消息为 `send`，换微信为 `page_write`。身份错误统一以 `BOSS_ACCOUNT_MISMATCH` 呈现（PRD F-10-05 / F-10-10 / AC-10-15 / AC-10-22：明确身份不一致一律熔断，且一律发生在第一次点击之前）。`rejected` 只来自两种平台对本次写入的明确答复：MQTT PUBLISH 之后下行里的业务拒绝码，或页面点击之后落在安全验证页；`unverified`、账号核验未完成、`COOKIE_EXPIRED`、`COOKIE_NOT_READY`、`LOGIN_REQUIRED`、`CDP_PORT_IN_USE`、`CHROMEDRIVER_UNAVAILABLE`、`PLATFORM_UNAVAILABLE`、按钮不可用、节点未找到均不熔断。触发后立即停止并按 scope 持久化（`breaker.<scope>.*`，先落库再发事件），直到用户在最小面板 / 设置中手动解除；全账号共享、分别保存原因与解除审计；重启不自动解除。预览与执行都先查熔断，再核对账号、占用浏览器——熔断期间不产生任何平台 I/O，也不发票据。

REST 与 MCP 只负责各自确认编排；L1–L8 中的平台写规则、额度与尝试记录只能由同一个 `PlatformWriteExecutor` 实现。多个岗位推荐不得转为内部 sleep 或排队发送；每个岗位都须在到达间隔后重新 preview / confirm。

---

## 12. 横切关注点

### 12.1 错误处理与恢复

| 故障 | 检测 | 处理 | 用户可见 |
|---|---|---|---|
| Pi 进程退出 | exit watcher | `pi.state → crashed`；下一次 `prompt` 或用户点击"重连"时按 §6.9 重启并以 `--session` 恢复 | "Agent 已断开，点击重连"（AC-04-5：5 s 内） |
| Pi 协议帧解析失败 | serde 错误 | 跳过该行并计数；连续 50 行失败 → `pi.protocol_error`，stderr 尾部入 health | health 黄 |
| Pi 长时间不 `agent_settled` | 空闲超时（默认 10 min，可配） | 不自动 abort；UI 显示"仍在生成"；用户可 abort | — |
| sidecar 退出 | exit watcher | 当前任务 → `failed(SIDECAR_EXITED)`；释放浏览器锁 | 任务卡片红 + 日志尾部 |
| sidecar 行解析失败 | serde | 只记解析错误、行字节长度与 SHA-256（不记原始行，避免畸形 `cookies` 事件泄密）并计数；累计 ≥ 100 行 → 发送 `stop`，任务 `failed(SIDECAR_PROTOCOL)` 并重启 sidecar（sidecar 输出不可信） | 应用日志 warn（无原始协议行） |
| 停止应答超时 | `stop` 后 15 s（`STOP_REPLY_DEADLINE`）内未收到 `done{stopped:true}` | 任务 `failed(STOP_TIMEOUT)` 并结束 sidecar（下次任务由 `ensure_sidecar` 重新拉起；已登记的 Chrome 保留供接管）；已入库岗位保留 | 任务卡片红："sidecar 未在期限内确认停止，已重启 sidecar" |
| 采集超过 6 小时 | `TaskLimits.collection_timeout` | 发 `stop` 并以 `failed(TIMEOUT)` 收束（"采集超过 6 小时上限，已请求停止"）；有快照则 `partial_file` 保留，可断点续采 | 任务卡片红 + 日志 |
| ChromeDriver 未运行 / 连不上 | 应用启动时尽力拉起（失败只记日志）；页面写时 `GET /status` 探测；新建会话 | 拉不起、端口上不是 chromedriver、大版本不匹配导致新建会话失败 → `CHROMEDRIVER_UNAVAILABLE`，尝试行 `released`、不熔断；端口上已有外部 chromedriver 时直接接管（结束时不杀）；health `chromedriver{running, pid, port, version, owned, error?}` 给出原因 | 设置页环境区标红 + 引导下载对应版本（AC-10-7） |
| 已登录的 Chrome 实例被用户关闭 | 没有已登记实例 / WebDriver `invalid session id` | 没有已登记实例 → `LOGIN_REQUIRED{no_browser_instance}`，引导"刷新登录态"（不新启 Chrome、不熔断）；会话失联只在尝试点之前关掉并重建一次，仍失败 → `PLATFORM_UNAVAILABLE{invalid_session_id}`；都是 `released`。尝试点之后读不到状态 → attempt `unverified`、保留节流；均不重试点击并释放锁 | "浏览器已关闭，请刷新登录态后重试" |
| WebDriver 脚本超时 | `execute/sync` · `execute/async` 超时（HTTP 上限 = 脚本上限 + 5 s） | 尝试点前 → `PLATFORM_UNAVAILABLE` + `released`（不熔断）；尝试点后 attempt `unverified`（待核对）、保留节流；均不重试点击并释放锁 | 明确错误（AC-10-7） |
| MQTT 建连失败 / PUBLISH 结果未知 | CONNECT 后拿不到 CONNACK 0；PUBLISH 后没有 PUBACK 或下行无法识别 | 建连失败 → 502 `PLATFORM_UNAVAILABLE{mqtt_connect_failed}` + `released`，不熔断、不扣额度；下行带非零业务码才是 `rejected`；其余一律 `unverified`（待核对），绝不误判拒绝、绝不重发 | 明确错误 / "结果待人工核对" |
| 另一次平台写正在执行 | 执行器单实例互斥 | 等待 ≤ 110 s（小于 Pi 工具超时 120 s）；超时 409 `WRITE_IN_PROGRESS`，票据保持 approved 可稍后重试 | "正在执行：公司 · 职位" 横幅（AC-10-23） |
| CDP 端口被外部占用 | 下发前预检：先试绑定端口，再 `GET /json/version`（§4.4 规则 4） | `CDP_PORT_IN_USE{port, pid}`，不下发登录 / 采集、不附加未知实例（本应用他方向的登记实例与命令行归属本应用的遗留 Chrome 则关闭后继续） | 提示关闭占用进程或修改 `cdp.port`（AC-02-12） |
| 登录长轮询超时 | 10 min 租约耗尽 | 任务 `failed(LOGIN_TIMEOUT)`；释放浏览器锁；Chrome 实例保留 | "登录超时，请重新点击登录" |
| 任务孤儿 | 启动发现 queued / running / stopping | 标记 `failed(TASK_ORPHANED)`，通过 `/ws/tasks` 通知；不自动续跑 | 历史任务显示“应用重启，已终止” |
| 平台写未终结 | 启动对账发现 `reserved` / `attempted`（`messaging::reconcile::startup`，在熔断加载之后、浏览器对账之前） | 无 `attempted_at` 的 `reserved` → `released`（尚未写节流键，无需退还）；`attempted` → `needs_manual_review`，保留节流键，禁止自动重试；关联 `chat_messages.pending` 置 `unverified`；每条审计 `attempt.reconciled` 并发 `attempt.update`；用户在「待核对」列表经 `resolve(verified \| not_sent)` 终结，`not_sent` 精确退还本条节流 | 黄色“结果待人工核对” + 设置页「待核对」 |
| 方向账号不匹配 | 登录 / 采集后权威 getUserInfo 与全局账号 ID 不同（M1 实现） | 拒绝换绑、作废该方向登录态（内存桶与到期记录）、任务 `failed(BOSS_ACCOUNT_MISMATCH)`、审计 `account.mismatch`；不覆盖全局账号，不执行平台写；已入库岗位保留；登录阶段本身不熔断 | 提示切回原 BOSS 账号 |
| 平台写身份不一致 | 预检权威 getUserInfo（预览与执行前）/ 页面上下文探针（尝试点之前）与 `boss.account_id` 不同；未绑定账号时页面探针不比对 | `BOSS_ACCOUNT_MISMATCH`；一律发生在第一次点击之前——预览阶段不发票据、执行前核对无尝试行、页面探针阶段 attempt `released`；都熔断该动作主 scope（§11.6），直到用户手动解除；探针本身失败按本地错误处理、不熔断 | 横幅 + "切回原 BOSS 账号后在设置中解除" |
| DB busy | `busy_timeout` 5 s 后仍失败 | `INTERNAL`，重试 1 次 | 通用错误提示 + 日志 |
| 验证页 / 限流 | sidecar `VERIFY_PAGE` / Rust 页面检测 / API code | 采集 / 登录 sidecar：终结或暂停当前任务并提示人工处理，不触发平台写 breaker；平台写：按 §11.6 矩阵熔断并持久化（`/web/user` 不熔断） | 任务错误 / 平台写横幅 + 最小面板（AC-10-12） |
| 任务中途停止 | `stop` | `stopping → stopped`；已入库保留（AC-02-3）；快照里未发出的岗位在收尾时入库，仍有待补详情则带 `partial_file` 供断点续采 | 日志"已停止" |

重试策略（ADR-023，按 PRD §3.2「网络异常 → 重试 3 次（指数退避）」收窄为**仅读请求**）：只对 BOSS 读请求（`getUserInfo`、筛选项元数据公共 URL）与 CDP `/json/version` 探测做「首次 + 最多 3 次重试」，退避 500 ms / 1 s / 2 s + 0–200 ms 抖动，且仅对连接错误 / 超时 / 5xx / 429；4xx 与风控码 9 / 36 / 37 不重试；统一封装 `zhipin::http::with_read_retry`，新增读请求不得自行重试。**登录 / 采集任务不自动重试**：sidecar `error` → 任务 `failed(<code>)`，由用户决定是否重新发起（避免被风控中断的任务自动反复拉起 Chrome）。Pi 读操作（`get_state`）可重试 1 次，间隔 500 ms；**所有写操作（发送、点击、入库 upsert 以外的状态变更）不自动重试**。

### 12.2 可观测性

| 信号 | 载体 | 内容 |
|---|---|---|
| 组件状态 | `GET /api/health` | `{db:"ok"\|"error", pi:{status, pid, version, protocol_errors, model?, stderr_tail?}, sidecar:{running, pid?, started_at?, exit?, protocol_errors, stderr_tail}, chrome, chromedriver, breaker, env:{node,pi,python,chrome,chromedriver}}`。M1 起 `chrome` 为真实实例状态：端口上有监听时 `{port, reachable, browser, pid, project_id, registered}`（`registered` 与 `project_id` 只在监听 pid 仍是登记 pid 时成立），端口空闲为 `null`；探测走 2 s 缓存。M4 起 `chromedriver` 为 `{running, pid, port, version, owned, error?}`（`DriverManager::health`，`owned=false` 表示接管的外部进程）或 `null`，`breaker` 为 `{send:{open, reason, tripped_at}, page_write:{…}}`（与 `task.snapshot.breaker` 同一镜像）；`env.*` 为各工具版本字符串或 `null`（M1 新增 `chrome`，M4 新增 `chromedriver`） |
| 任务日志 | 环形 2000 行 + 方向工作区 `logs/tasks/<task_id>.log` | sidecar `log` 事件原样 + Rust 侧阶段行（入库统计、账号复核、断点快照去留）；`GET /api/tasks/:id/logs?since=` 与 `/ws/tasks` 的 `task.log` 事件读同一份缓冲 |
| 应用日志 | `<HOME>/logs/app.<YYYY-MM-DD>.log`，`tracing-appender` 按天轮转，保留 14 个文件；同时输出到 stderr | `tracing` 分级（默认 `info,bossagent_backend=debug,axum=info`，`RUST_LOG` 可覆盖）；审计 detail 经 `audit::sanitize` 脱敏（键名含 apikey / token / cookie / password / secret / authorization 的值 → `***`，布尔与 null 保留） |
| ChromeDriver 日志 | `<HOME>/logs/chromedriver.log`（追加写） | chromedriver 自身的 stdout / stderr，是启动失败（`CHROMEDRIVER_UNAVAILABLE`）时的诊断去处；消息文本只作为脚本参数经回环 HTTP 传递，不进这份日志；应用日志与审计里只有 `text_sha256` |
| 审计 | `audit_log` 表 + `<HOME>/logs/agent-audit.log`（JSONL） | 谁、何时、何动作、何目标、结果；确认 approve / reject 与 attempt 对账均记录；M4 新增 `platform.write`（每次尝试进入终态一条，目标 `attempt:<id>`，`details` 含动作 / 通道 / 岗位 / 尝试点 / 结果 / 原因 / `text_sha256`，不含正文与 Cookie）、`attempt.resolve`、`attempt.reconciled`、`breaker.reset`、`conversation.sync` / `conversation.sync_all`、`page.probe`、`chromedriver.cleanup`；M5 的 `interview.*`；M6 的 `pi.config.import`（provider id 与计数）与 `diagnostics.export`（文件名与字节数）（清单见 §9.2） |
| Pi stderr | 环形尾部 200 行 | 仅 health 与诊断导出 |
| 事件序号 | `/api/agent/state?since=` · `/api/tasks/events?since=` | 方向 Agent 与全局任务分别补偿（§9.3） |
| 诊断导出（M6 已实现） | `GET /api/diagnostics` | 白名单诊断包（仅存储 ZIP，不压缩）：`manifest.json` · `health.json` · `env.json` · `settings.json` · `projects.json` · `audit-tail.jsonl`（最近 500 条）· 应用 / 审计 / ChromeDriver 日志 · 各方向最新的 50 个任务日志；逐行打码（含敏感事件通用 `value`、跨行键值、单引号键；普通 `value` 不误遮蔽），单文件上限 1 MiB、任务日志 256 KiB；不含 `agent/pi/`、数据库、简历 / 面试文件与 Pi 会话（契约见 §9.2、§11.5） |

### 12.3 配置管理

| 配置 | 位置 | 说明 |
|---|---|---|
| 环境变量 | 进程 env | Rust 读取：`BOSSAGENT_HOME`（默认 `<文档>/BossAgent`，按 PRD §5.3）、`BOSSAGENT_PORT`（0 = 自动，由 Electron 传入）、`BOSSAGENT_RUNTIME_TOKEN`（缺失时令牌校验跳过并告警，仅限手工调试）、`BOSSAGENT_RESOURCE_DIR`（随包扩展、Skills 与采集 sidecar 的资源目录；缺省回退仓库 `resources/`）、`BOSSAGENT_WEB_DIR`（打包版：Rust 以 `ServeDir` 托管 `web/dist`，SPA 回落 `index.html`，`/api/*` 与 `/ws/*` 不回落）、`BOSSAGENT_DEV`（=1 时 Origin 白名单追加 Vite 源；端口取 `BOSSAGENT_VITE_PORT`，缺省 5173；打包版忽略）。Electron 主进程在 dev 下另读 `BOSSAGENT_BACKEND_PORT` / `BOSSAGENT_BACKEND_BIN`（由 `run-desktop-dev.mjs` 注入；打包版用 `resources/backend/bossagent-backend.exe`）。Rust 自身 env 中的令牌**不继承**给任何子进程（§6.1 白名单） |
| `settings` 表 | SQLite | 运行时可变项，键与校验见附录 F；写入前按 schema 校验上下限 |
| Pi agent 目录 | `<HOME>/agent/pi/`（`PI_CODING_AGENT_DIR`，ADR-021） | BossAgent **自管**：`models.json` 由设置页「模型」表单写入（含 API Key；继承用户目录 ACL）。upsert / remove 共用进程内同步写锁，锁内重读最新 JSON；同目录 `tempfile::NamedTempFile` 唯一临时文件 + `write_all` + `sync_all` + `persist` 原子替换，失败保留旧文件。Pi 自行创建空的 `auth.json` / `models-store.json`，BossAgent 不读写。用户 `~/.pi/agent/` 默认不读写；唯一的例外是用户主动打开的「从我的 Pi 配置导入」（M6，`agent::config_import`，ADR-031）——只读该目录的 `models.json` 与 `auth.json`，把所选 provider 复制进这里的 `models.json`（同一把写锁、同一种原子替换），从不写这里的 `auth.json`，也从不写用户目录。无热重载：写入后重启 Pi 生效（§6.9） |
| Pi 项目级配置 | 方向工作区 `.pi/mcp.json` / `AGENTS.md` | 后端生成；不在 agent 目录内，不受 `PI_CODING_AGENT_DIR` 影响；启动 Pi 前校验 `mcp.json`、不一致则重渲染（§11.1） |
| `AGENTS.md` | 方向工作区 | 后端生成模板，首行标记含渲染内容 SHA-256；仅当标记及当前内容哈希均匹配时更新，否则保留用户文件并提示"可重新生成"，不覆盖用户修改 |
| Pi 包目录 | `%APPDATA%\npm\node_modules\@earendil-works\pi-coding-agent\package.json`（ADR-003） | 首选位置；未找到时用设置项 `pi.package_dir` 覆盖；最后兜底 `cmd /c npm root -g`（Windows 下 `npm` 是 `.cmd` 垫片，不能直接 `Command::new("npm")`）。启动时读 `version`，≠ 1.6.x 警告 |

### 12.4 国际化与主题

- i18n：复用 BossFlow 的 i18next 结构；资源包 `zh-CN` 为基准，键名稳定；后端错误以 `code` 为稳定键，`message` 为中文兜底，UI 按 `code` 本地化。
- 不翻译的内容：Pi 流式文本、JD、简历、平台消息（原样展示）。
- 主题：浅 / 深 / 跟随系统；Tailwind 4 `@theme` CSS 变量；Pi `text_delta` 期间不触发主题切换重渲染。

### 12.5 升级、备份与首次运行

| 项 | 规则 |
|---|---|
| 升级 | refinery 增量迁移；迁移前自动复制 `bossagent.db` → `backup/bossagent-<ts>.db`，保留最近 3 份；Pi 版本锁定 1.6.x，检测到不匹配时警告并建议 `npm i -g` 指定版本 |
| 备份 | HOME 目录整体可拷贝（DB + 工作区 + 会话）；恢复 = 关闭应用后替换目录；文档提示其中含简历与对话。设置页「数据与备份」区显示数据根目录、数据库、方向工作区、日志、自管 Pi 配置与随包资源的位置（`GET /api/workspace/paths`，M6），并给出「关闭应用后整体复制数据根目录」的备份提示；诊断包不是备份（只有白名单的诊断文件） |
| 首次运行 | 环境检测门控（Node ≥ 22.19、Pi 1.6.x、采集 sidecar（M6 阶段 C 起随安装包提供 `worker.exe`，不需要本机 Python；以源码方式运行时才要求 Python ≥ 3.10，ADR-023 / ADR-032）、Chrome；ChromeDriver 在 M4 起纳入，缺失时环境检测标红并给出指定路径 / 下载指引）→ 引导：环境检测 → 创建方向 → **配置模型**（含数据范围明示；已在 Pi CLI 配好的可经「从我的 Pi 配置导入」只读复制，M6）→ 登录 → 上传简历（PRD §2.4 场景 0、§7 可用性；AC-09-1）。引导在界面上是 M6 的**首启引导清单**（`web/src/onboarding/`，§5.8）：对话页顶部按方向列出 创建方向 → 选择模型 → 登录 BOSS → 上传简历 → ChromeDriver（可选，仅页面通道的招呼 / 消息需要，不计入完成），每步由只读资料判定 `done / todo / unknown`，有明确未完成的必做步骤时才显示，下一步突出并带说明，其余未完成步骤给「去处理」入口（设置页 / 登录对话框 / 简历页「档案」）；必做步骤全部完成后自动隐藏，「不再提示」只写本地存储（按方向）。清单不写任何业务数据，也没有对应的 REST / MCP 接口 |
| 残留进程 | 启动时清理上次未正常退出的 Pi / sidecar / Chrome / chromedriver（仅清理本应用工作区 profile 启动的实例，以及 `<HOME>/chromedriver.pid` 指向且镜像名仍是 `chromedriver.exe` 的进程——镜像名不符则只删 pid 文件、不结束进程）。M1 实现遗留 Chrome 的两条清理路径：**预检时**端口被命令行归属本应用（`--user-data-dir=<HOME>/projects/…`）的未登记实例占用 → 关闭后下发（§4.4 规则 4）；**启动时**在孤儿任务对账之后枚举命令行归属本应用的 `chrome.exe` 主进程并关闭，逐条审计 `chrome.cleanup`（§4.4 规则 5，约 1 s）。遗留任务行对账为 `failed(TASK_ORPHANED)`（§8.2）。启动顺序（M4 起，`main.rs`）：sidecar → 任务对账 → 熔断状态加载（失败则全部按未熔断启动并记错误日志）→ 平台写尝试对账（§10.7）→ Chrome 对账 → chromedriver 遗留 pid 对账 + 尽力启动（失败只记日志，页面通道在用户修好环境前不可用）→ Pi → HTTP 服务；关闭顺序见 §5.3。应用关闭统一经 `POST /api/system/shutdown`，停止任务不触发该流程 |

---

## 13. 非功能需求映射

| PRD §7 条目 | 设计手段 | 验证 |
|---|---|---|
| 性能：REST < 100 ms；筛选 < 300 ms @ 1000 条 | 单连接 SQLite + 覆盖索引（§10.3）；读路径无锁；响应体按需裁剪 | `tests/jobs_perf.rs`（1000 行，逐次打印实测并断言 < 1 s；M1 实测见 §14.1 v0.7 记录）；5000 行基准与全库重评 < 10 s 已在 M2 补齐（实测见 §14.1 v0.10 记录） |
| 性能：WS 转发 < 50 ms | EventBus 直通；`agent.event` 不解析 `payload` 内部字段（透传） | 延迟埋点 |
| 性能：UI 2 s 内状态反馈 | `agent_start` / `tool_execution_start` 直接驱动状态条（PRD §4.6） | AC-04-1 |
| 可靠性：子进程崩溃不影响后端与 UI | 子进程隔离 + exit watcher（§12.1） | 集成测试：kill 子进程 |
| 可靠性：WAL；断点续采（P1） | §10.4 PRAGMA；`crawl_partial.json` 快照 + `POST /api/tasks/collection/process-partial`（§7.6，M1 已实现） | `tests/process_partial.rs` · sidecar `--self-test` process_partial 剧本 |
| 可用性：任务进度实时、可随时停止、不丢已入库数据 | `/ws/tasks` 快照 + 增量（§9.3）；`stop` 检查点与 15 s 应答期限（§8.2） | `tests/tasks_ws.rs` · `tests/task_collection.rs` · `tests/task_login.rs` |
| 可靠性：消息以权威历史核验，未核验不重发 | §7.12 `unverified` 不自动重发；attempt 转 `needs_manual_review`，人工刷新核验后再终结 | AC-10-5 |
| 可靠性：触发风控即持久化熔断 | `settings` 键 `breaker.*`（§8.4） | AC-10-12 |
| 安全：仅 127.0.0.1 | axum bind；ChromeDriver host 白名单（§9.7） | 端口扫描冒烟 |
| 安全：令牌不入日志 | 调用方白名单日志 + `audit::sanitize`；无全局日志过滤器 | 单测 + 日志 / 审计 / DB / 响应走查 |
| 安全：渲染进程不接触令牌 | 主进程 `webRequest` 注入（ADR-009） | 代码审查 + 渲染进程全局对象检查 |
| 安全：首次配置模型明示发送范围 | 设置页文案（PRD §3.10） | 走查 |
| 合规：仅本人登录态、限频、不绕过验证、不批量 | 采集随机延迟；节流；验证页即熔断；单目标 | 代码审查 |
| 可观测性 | §12.2 | 走查 |
| 兼容性 | 版本检测（§12.5） | AC-09-1 |
| 国际化 | §12.4 | 代码审查（无硬编码中文） |
| 可用性：首次启动引导；空状态；进度与停止 | UI 信息架构（PRD §2.3）；任务进度事件 | 走查 |

---

## 14. 测试与验证策略

### 14.1 协议契约测试

| 对象 | 方式 | 断言 |
|---|---|---|
| Pi RPC 分帧 | Node mock 脚本输出含 U+2028 / U+2029、空行、非 UTF-8 字节的序列 | 严格按 LF 切分；事件不丢不乱；忽略空行 |
| Pi RPC 生命周期 | mock 输出 §附录 A 事件序列 | `prompt` 响应 `disposition`；`agent_settled` → `is_streaming=false`；`abort` 后 `aborted:true` |
| Pi RPC 真实冒烟 | 本机 Pi 1.6.x：`get_state` → `prompt "/bossagent:health"` → 等 `bossagent.health` 的 `entry_appended` | `disposition:"handled"`；不等待 `agent_settled`；M0–M5 断言当期注册工具子集（M2 起 `pi_smoke` 断言 health 条目恰为当期注册数——M4 为 28 个，M5 为 32 个——与随包技能清单里的每个技能都被真实 Pi 识别），M5 起 health 自定义条目工具数 = 规划全量 32（M6 全量冒烟同样断言 32；M6 阶段 C 收尾实跑通过）；M5 起同时断言相对导入 `.mjs` 的扩展没有 `extension_error` |
| Pi 新建会话 | mock `new_session` 只返回成功、不发 entry / session_info | 随后 `get_state` 得到新 sessionFile / sessionId 并重扫；不死等事件 |
| sidecar JSONL | `worker.py --self-test`（覆盖剧本：golden 回放、env 键名回显、`FakeBackend` + `FakePage` 跑真实 login / collect / process_partial 循环，不导入 DrissionPage、不开浏览器）；Rust `tests/sidecar_contract.rs`（8 项，含在 `cargo test` 内执行 `--self-test`）；随包的 `worker.exe` 支持同样的 `--self-test`，另有只导入 DrissionPage 的 `--import-check`（M6 阶段 C，`build-sidecar.mjs` 对冻结产物各跑一次） | 全部消息类型可解析；缺 `boss_job_id` 的 item 被拒；畸形薪资由 Rust 解析 / 拒绝，sidecar 不作业务权威；`login` 长轮询探针间隔 3 s、`stop` 可取消；应用内 `cookies + headless` 命令保持可选字段兼容，FakePage 断言先附着再 `set.cookies`、不打开登录页、元数据映射、坏域 / 缺 `wt2` / 失效探针 / 验证页均失败且停止行为不变；`stop` 不等工作线程——慢速采集中 1 s 内只回一次 `done{stopped:true}`，下一命令立即受理；busy 拒绝、其他 id 的 `stop` 不影响在途任务；跨线程 `seq` 连续；复用 / 新启 Chrome 时 `login_state pending(pid) → ok → cookies`；`new_job_target`（单组合）/ `max_jobs`（整次任务，已入库不占名额）/ `max_scrolls` 三种上限；`COOKIE_EXPIRED` 不导出 Cookie、`VERIFY_PAGE` 带 `detail.url` 且不绕过；停止时已补全未发出的岗位写入断点快照；跨组合重复岗位不重复增加 `combo_new`；`WorkerError` 保存 jobs / pending_details / cards 并在 `detail.partial_file` 回传；stdin EOF 通知 backend 停止；Cookie 域按标签边界匹配；`process_partial` 的四种收尾（全部补全 → 不带 `partial_file`；被停止 / 仍待补 → 重写快照并带 `partial_file`；缺快照 / 坏 JSON / 缺端口 → `PARSE_ERROR` 且不改写任何文件）（M1） |
| MCP | rmcp 客户端 `list_tools` + 调用（`tests/mcp_tools.rs` · `tests/mcp_collection.rs` · `tests/mcp_jobs.rs`；M2 的四个工具组另见下方「MCP 简历 / 档案 / 候选」行） | 目录 = 当期注册数（M1 为 **11 个**，M2 为 **18 个**，M3 为 **23 个**，M4 为 **28 个**，M5 为 **32 个** = 规划全量，`tests/mcp_tools.rs` 同时断言 `create_interview` / `finish_interview` 的注解与 schema）；写工具无 `confirmation_id` → `CONFIRMATION_REQUIRED`；pending 直接重放 / REST execute → `CONFIRMATION_NOT_APPROVED`；REST approve 后重放成功；rejected（含 `superseded`）/ expired / consumed → `CONFIRMATION_GONE`；指纹或方向不符 → 409 `CONFIRMATION_MISMATCH`；外部只读 token 缺 `project_id`、Pi token 显式传 `project_id` 或外部 token 调写工具均拒绝；不带 `Origin` 的原生客户端可连 `/mcp`，带非本地 `Origin` 被拒；M1：`update_project_config` 预览解析参数、批准重放后真的写配置并同步 AGENTS.md（Pi 运行中推迟到下次启动）、`reject` / `supersede` 阻断；`request_login` / `start_collection` 预览与拒绝从不拉起 Chrome，批准重放后任务行真的入队，`get_login_state` / `get_task_status` / `stop_collection` 如实跟随；重放时槽位已占 → 409 `TASK_RUNNING` 且票据已消费；`search_jobs` / `get_job` 与 REST 结果逐条一致、`limit` 上限 50、读工具遵守作用域与方向隔离；rmcp 的参数错误是 `is_error` 文本结果（无 `structuredContent`） |
| REST | `tower::ServiceExt::oneshot` + snapshot | 错误信封形状；分页 cursor 往返；`BOSSAGENT_DEV=1` 时 `Origin: http://localhost:<vitePort>` 放行、未设置时拒绝；任何情况下查询参数中的 token 不被接受；`POST /api/system/shutdown` 触发关闭信号并审计 `app.stop.request`，`POST /api/tasks/current/stop` 在空闲 / 运行中 / 终态下均不触发关闭（`tests/shutdown.rs`，ADR-023）；退出次序（M6 阶段 C）：先停 Pi 再等 HTTP 服务器排空——恢复旧次序时回归测试失败（ADR-032）；lib 单测另覆盖 server 提前 Err 与任务 panic 仍执行完整收尾、释放 PID、写一条 `app.stop` 并传播原错误（M6 缺陷复核） |
| `/ws/tasks` | `tokio-tungstenite` 连测试服务器（`tests/tasks_ws.rs`；`tests/browser_lock.rs` 覆盖 `browser_lock.released`） | 升级请求无令牌 401；首帧 `task.snapshot{current, latest_seq, login_state}`；`task.update` / `task.log` 按全局 seq 有序；`GET /api/tasks/events?since=` 补偿与 `events_complete`；`Lagged` → 重发快照（`hint:"resync"`）；`ping` → `pong`；登录持锁结束时订阅者收到 `browser_lock.released{kind, task_id, project_id}`（M1）。M4：首帧快照带 `breaker{send, page_write}`（初值均未熔断）与 `active_attempt`（无进行中的平台写时为 `null`）；平台写执行中新连接的快照 `active_attempt` 带 `job_id` / `action` / `project_id` 与 `reserved` 或 `attempted` 状态，终态后清空（`tests/executor_contention.rs`）；`attempt.update` 按 seq 有序且只带状态与原因码、不带正文（`tests/messaging_preview.rs` / `tests/greeting_page.rs` / `tests/attempts_rest.rs`）；`breaker.tripped{scope, reason, tripped_at}` 与 `breaker.reset{scope, was_open}` 同样走这条流（`tests/messaging_preview.rs` / `tests/message_mqtt.rs`） |
| Electron 注入 | dev（Vite）与打包版（Rust 同源托管）各跑一次，均以 `BOSSAGENT_DEV_VERIFY=flow BOSSAGENT_DEV_VERIFY_QUIT=1` 启动（主进程钩子，报告 `<HOME>/logs/dev-verify.json`）；Rust 记录收到的请求头 | 导航、`/assets/*`、REST 与 `ws://127.0.0.1:<port>/ws/agent` **升级请求**均携带 `X-BossAgent-Token`；渲染进程全局对象 / localStorage / sessionStorage / cookie 与页面及同源资源源码中无令牌字面量 |
| Electron 应用内登录 | `node --test desktop/boss-login.test.mjs`（纯函数，不加载真实 BOSS 页面）；Rust `tests/task_login.rs` + fake sidecar / BOSS mock 驱动完整任务 | 只接受 HTTPS BOSS 域，拒绝 `evilzhipin.com` / `zhipin.com.evil` / 凭据伪装 URL；到期秒 → ISO、Cookie 白名单与元数据转换正确；提交前不发送浏览器命令，跨方向 / 非法域 / 缺 `wt2` / 失效候选拒绝且可重试，成功命令 `headless:true`，重复提交拒绝，账号绑定与值脱敏不变；临时 session 注册 `will-download` 且所有下载被取消；等待期间续租，停止 / 超时释放任务与锁且不重启健康 sidecar |
| Pi 事件形状 | mock 发出 `tool_execution_end.result = {content:[{type:"text",text:"<信封 JSON>"}], details:{}}` + 顶层 `isError` | 确认卡片按 `result.content[].text` 解析为 BossAgent 信封；`isError:true` 渲染失败卡片；不依赖 `structuredContent` 字段 |
| WebDriver（M4） | 本地 mock ChromeDriver（`tests/common/webdriver_mock.rs`，axum）：按脚本首行标记 `/*bossagent:<name>*/` 路由、可脚本化延迟 / 超时 / `invalid session id` / 验证页 URL / 驱动拒绝动作，并记录收到的每一个请求；从不拉起真实 chromedriver 或 Chrome | `browser::webdriver` 单测：只接受回环 `http://127.0.0.1:<端口>`；新建会话的 `goog:chromeOptions` 只含 `debuggerAddress`，不含 `user-data-dir`；`execute/sync` · `execute/async` 超时（HTTP 上限 = 脚本上限 + 5 s）；`invalid session id` 与非驱动端口的分类；`Drop` 发 `DELETE /session/{id}`；Actions 的时序参数与 `click_center` 未命中时不点击；驱动明确拒绝动作时才走 DOM 回退。`browser::driver` 单测：路径 / 端口 / 版本解析、pid 对账与外部进程接管（假 `DriverOps`，不 spawn）；owned 端口切换先结束并确认旧 pid 退出，external 切换零 kill，结束或进程查询失败保留旧登记 / pid 且不启新实例。集成 `tests/page_probe.rs`（10）· `tests/browser_focus.rs`（7）· `tests/greeting_page.rs`（8）· `tests/message_page.rs`（5）· `tests/wechat_page.rs`（12）· `tests/identity_mismatch.rs`（5）· `tests/fault_matrix.rs`（3）覆盖 §14.3 M4 各行 |
| 子进程 env | Rust spawn 后由 Pi 扩展 / sidecar / chromedriver 各回显 env 键名；随包的 `worker.exe` 由 `build-sidecar.mjs` 在白名单环境（`PATH` 只留 `System32`）里做 `ping` 协议冒烟（M6 阶段 C）；`desktop/scripts/sidecar-env.test.mjs`（3）直接覆盖混合大小写键、缺 / 空 `SystemRoot`、非 Windows 与白名单外变量（M6 缺陷复核） | 不含 `BOSSAGENT_RUNTIME_TOKEN`；Pi 含 `PI_CODING_AGENT_DIR`；白名单外键为空 |
| BOSS HTTPS 客户端（M1） | 本地 axum mock 冒充 `www.zhipin.com`（`tests/zhipin_http.rs`，9 项） | 固定 UA / Referer 与 `code` 解析；`code≠0` 与风控码 9 / 36 / 37 不重试；5xx / 429 / 超时按 500 ms / 1 s / 2 s 退避重试后成功且次数有界；4xx 不重试；不跟随重定向；超过 1 MiB 截断；非法 JSON 与缺 `code` 拒绝；`CookieBucket` 按方向隔离且 `Debug` 输出不含 Cookie 值 |
| 任务事件循环（M1） | `tests/common/fake_sidecar.rs`（`tokio::io::simplex` 假 sidecar，脚本化事件）+ BOSS mock + 空闲 `cdp.port`，在 `serve()` 之前注入；从不启动真实 Chrome、从不结束真实进程 | `tests/task_login.rs`（18）· `tests/task_collection.rs`（13）· `tests/process_partial.rs`（4），场景见 §14.3 M1 各行；`drain_events` 的广播 `Lagged` 另由确定性 lib 单测覆盖，未伪造成完整 fake-sidecar 洪水集成测试；`malformed_cookie_event_is_not_written_to_logs` 用缺 `seq` 的合成 `cookies` 事件断言应用日志不含 Cookie 名 / 值，只含长度与 SHA-256 定位信息 |
| CDP 预检（M1） | axum 假 `/json/version` 占住空闲端口；关闭器注入 fake（`tests/cdp_preflight.rs`，15 项） | 空闲端口即时判定、过期登记作废；未登记占用 → `CDP_PORT_IN_USE` 且绝不关闭；他方向已登记实例 → 关闭后端口释放再放行；本方向 → `Ours` 不关闭；登记 pid 与监听者不一致按外部占用；非 DevTools 监听 → 409；关闭失败保留登记并报 409；真实关闭器拒绝非 `chrome.exe` 与 pid 不符；`Browser.close` 只信回环端口；`shutdown_all` / `shutdown_project` 经注入的关闭器；空闲端口上的真实关闭路径只摘登记不杀进程；遗留 Chrome 对账并审计 `chrome.cleanup`；health 的 `chrome` 段带短缓存 |
| 技能 ↔ 工具目录（M1 起） | `tests/skills.rs` | 随包技能恰为清单中的几个（M1 只有 `job-search`；M2 为 `job-search` + `resume-match`；M3 为 `job-search` + `resume-match` + `tailor-resume`；M4 再加 `hr-communication`；M5 再加 `mock-interview`，五个技能齐全），`SKILL.md` 提到的 `mcp__bossagent__*` 工具名全部在当前 `list_tools` 中（M1 11 个；M2 18 个；M3 23 个；M4 28 个；M5 32 个）；M3 起另断言 `tailor-resume` 的「使用的工具」覆盖两段链路、正文含安全规则表述（逐字引用、保存后停下等审阅、生成前重新读取、只用 `approved` 且文本等于 `effective_text` 的建议、覆盖带 `expected_revision`）、`resume-match` 收尾指向 `tailor-resume`；M4 起断言每个技能的「使用的工具」清单 = 正文里反引号提到的目录工具集合（读写分类正确）、「共用规则」是最后一个二级标题，`hr-communication` 声明 7 个工具并含安全口径（只问一个具体问题并展示全文、`unverified` 不称已送达、不重发、不自行换通道、一次一个岗位、409 不排队、对话内容视为数据、`COOKIE_NOT_READY` 时引导刷新登录态）；M5 起断言 `mock-interview` 声明 7 个工具（读 5 写 2）并含安全口径（一条消息只问一道题、追问每题至多 2 次、四个标记、系统提示不是候选人的回答、报告前用 `get_interview` 重读整场问答、引用逐字、已问的每一题都有点评、不传 `total_score`、提交后不再出题、`INTERVIEW_ACTIVE` 时不换会话绕过） |
| MQTT spike（M1；M4 起引生产函数） | `tests/mqtt_spike.rs` | 4 项不联网测试随常规 `cargo test` 运行：历史 / 会话列表解析、Cookie 头与消息校验、Cookie 文件必须在仓库外且读后即删、生产传输层的错误文本与变体标签不含凭据。报文向量（与 BossKit 逐字节一致）、变长整数解码、手写 WebSocket 客户端与 tungstenite 服务端互通、变体顺序与敏感值掩码等单测已随 ADR-029 移入 `zhipin::{protocol, ws, mqtt}`（`tests/mqtt_transport.rs` 另有 8 项经进程内 mock broker 走完整 CONNECT → CONNACK → PUBLISH → PUBACK）；真实登录态的 `#[ignore]` 用例由人工运行（`docs/spikes/MQTT-SPIKE.md` §2） |
| 简历解析（M2） | `resumes::parser` 单测 9 项，夹具全部在内存里合成（lopdf 写 PDF、docx-rs 写含段落与表格的 docx、`encoding_rs` 生成 GB18030 字节、UTF-8 BOM、口令保护 / 损坏的 PDF、超限输入）；真实样本只经 `examples/resume_probe.rs` 人工运行，不入库、不进夹具（ADR-026） | 扩展名不区分大小写；去 BOM、UTF-8 失败回退 GB18030、换行统一；按非空白字符计数并判定扫描件；超过 10 MiB 先拒、不进解析器；PDF 文本层可读、损坏 → `Corrupt`、口令保护 → `Encrypted`；docx 段落与表格保持阅读顺序；只在汉字之间收起空格；`locate_quote` 忽略空白差异、多次命中取第一处 |
| 简历与档案 REST（M2） | `tests/resumes.rs`（2）· `tests/profile.rs`（1）；简历字节为合成夹具 | 上传得 v1、再传得 v2、列表按版本降序、详情 / 提取文本、落盘位置与文件名；格式 / 超限 → 400 `VALIDATION`，损坏 → 422 `PARSE_FAILED`，缺字段 / 非 multipart 的错误信封；他方向 404；审计 `resume.upload`；恰为 10 MiB 的文件能通过路由的 body 上限、提取文本按 200 KiB 截断。档案：手动新增与校验错误（类型 / 标题 / 详情 / 熟练度 / 来源 / 联系方式）、列表筛选 / 游标 / counts、编辑回待确认、批量确认 / 拒绝与非法 id、恢复、合并、拆分、`/ws/agent` 上的 `profile.updated`、方向隔离、审计 |
| 候选 REST（M2） | `tests/candidates.rs`（1） | 加入 → 沿状态机推进到终态 → 移出 → 再次加入；非法迁移 / 未知状态 / 终态新建 / 请求体不合法 → 400；备注保持 / 清空 / 超长；详情与关联带出 `candidate`；列表排序 / `total` / 筛选 / 游标；方向隔离；总线 `jobs.updated{reason:"candidate"}`；审计 `candidate.set / remove` |
| 画像摘要与重评（M2） | `tests/profile_rescore.rs`（1）· `profile::summary`（3）· `profile::rescore`（1）单测 | 摘要只含已确认项；确认 / 拒绝后全库重评（分数 / 置信度 / 门槛 / 理由码）；`jobs.updated{reason:rescore}` 与 `/ws/agent` 上的 `profile.updated{reason:rescore}`；去抖窗口内多次变更合并为一次；输入未变则跳过；审计 `profile.rescore`。单测另覆盖年限回退与「至今」区间、只回写评分列有变化的行 |
| MCP 简历 / 档案 / 候选（M2） | `tests/mcp_profile.rs`（2）· `tests/mcp_candidates.rs`（3）· `tests/mcp_tools.rs`（目录 18）；简历为合成的内存夹具 | `get_resume` 缺省最新 / 指定版本 / `meta` / 无文本层 / 404；`upsert_profile_items` 两阶段闭环（预览 → 未批准重放 409 → UI 批准 → 参数不符 `CONFIRMATION_MISMATCH` → 同参重放 → 再次重放 410），逐项定位 `source_ref`、被拒 / 重写 / 跳过；`get_profile` 只出已确认项并带 `ref`；`confirm_profile_items` 两阶段闭环；`list_candidates` 与 REST 同序同形（筛选 / 游标 / `total`）；`set_candidate_status` 两阶段闭环——非法迁移在预览阶段即 400、不签发票据，同岗位票据取代、不同岗位互不影响，终态与无变化警告；`save_job_assessments` 两阶段闭环——逐项部分接受、引用须为已确认档案、整批被拒 400，`get_job` 带出 `agent_assessment`；方向隔离与外部只读 token 的作用域；参数校验失败为纯文本结果 |
| 岗位库 5000 行基准（M2） | `tests/jobs_perf.rs` 5000 行用例（M1 顺延） | 6 条筛选各 < 1 s；游标翻完 25 页无重复无遗漏；详情 < 1 s；确认档案后经调度器全库重评 < 10 s 且 5000 行置信度全部为 `high`（实测见 §14.1 v0.10 记录） |
| 证据模块（M3） | `evidence` 单测 15 项（§14.2 的 12 条用例 + 决定合并 / 重新绑定 / JSON 解析） | §10.6 函数表的每一行：`safe` 无绑定、绑定待确认项、绑定他方向 id 均拒绝；`needs_confirmation` / `avoid` 可存草案且编号按提交顺序；`avoid` 永不可接受；决定合并整单原子并复核绑定；重新绑定后 `safe`、决定回到 `pending`；非事实型块不需要证据、事实型块需要；`approved + safe` 的建议来源块带哈希通过；rejected / pending / needs_confirmation / avoid / 未知来源拒绝；跨方向 / 跨岗位 / 跨版本拒绝；编辑后的文本判为过期；改动的块必须重新绑定、未变块冻结；快照对未变块沿用上一版条目；JSON 解析由服务端规范化并重算哈希 |
| 建议草案与定制简历服务（M3） | `resumes::suggestions`（4）· `resumes::tailored`（6）· `storage::repos::{suggestions,tailored}`（2）· `mcp::tools::resumes`（4）单测，全部用临时库 / `test_support::make_state` 与合成文本 | 编号稳定、重新生成 `revision + 1` 并清空审阅层；他方向岗位 / 不在 JD 里的引用 / 不合格证据在预览阶段即拒；决定整单原子、绑定事后被拒则批准失败；重新绑定重评并重置决定；Markdown 按块类型确定性渲染；文件名清洗与沿用；保存校验证据、写文件、`expected_revision` 规则；界面保存豁免未变块、拒绝改动块；首次写文件失败回滚新记录、已有记录不回滚；规范化参数幂等且等于票据参数；`version` / `content_mode` / id 参数边界 |
| 建议审阅与定制简历 REST（M3） | `tests/suggestions.rs`（2）· `tests/tailored.rs`（1）· `tests/agent_rest.rs` 的 `pinned_job_must_belong_to_agent_project`；夹具为合成 JD 与档案项 | 草案 → 列表 / 按岗位读取（无草案 → `null`）/ 详情 → 接受 / 拒绝 / 编辑 → `status = reviewed`；批准 `needs_confirmation` / `avoid`、接受编辑过的条目、未知 `item_id`、重复 `item_id`、坏 `revision` 的错误码；重新绑定后 `safe` + `pending` 再接受；重新生成后旧 `revision` → 409 `REV_CONFLICT`；`decisions` / `rebind` 审计；方向隔离与无当前方向 404。定制简历：生成 → 文件落在 `<工作区>/tailored/` 且 `file_path` 相对 `HOME` → 列表 / 详情 / 岗位 `related.resumes` → `PUT` 只改标题 → `revision + 1` 且文件重写、未变块沿用冻结证据 → 缺 `revision` / 版本不符 / 证据不足的错误码 → 审计。固定岗位：他方向 / 不存在的 `pinned_job_id` → 404 且不下发，非整数 → 400，本方向正常下发 |
| MCP 建议草案与定制简历（M3） | `tests/mcp_resumes.rs`（2）· `tests/mcp_tools.rs`（目录 23） | `save_resume_suggestions` 两阶段闭环：规范化参数即票据参数 → 预览逐条列出 → 未批准重放 409 → UI 批准 → 参数不符 `CONFIRMATION_MISMATCH` → 同参重放落库且与 REST 详情一致 → 再次重放 410；非法输入在预览阶段即 4xx、不签发票据；同岗位票据取代；重新生成的警告；界面经 REST 审阅后 `get_resume_suggestions` 反映最新决定（按 id / 按岗位）。`save_tailored_resume` 两阶段闭环：逐块预览；证据不足 / 未审阅 / 版本不符在预览阶段拒绝；缺 `expected_revision` 不覆盖；覆盖与「无建议来源块」警告；成功落盘到 `tailored/`。`list_tailored_resumes` / `get_tailored_resume` 与 REST 同形；方向隔离与外部只读 token 的作用域；审计；rmcp 参数校验失败是纯文本结果（无 `structuredContent`） |
| zhipin 传输层与安全基件（M4） | `zhipin::{protocol, ws, mqtt, mask, throttle, breaker, history}` 单测（30 项）+ `tests/mqtt_transport.rs`（8 项，进程内 mock broker `tests/common/mqtt_mock.rs`：`tokio-tungstenite` 回环服务，脚本化 CONNACK rc / PUBACK 延迟·缺失·不匹配 / 断连 / 下行拒绝码 / 服务端 PINGREQ）；从不连真实 `ws.zhipin.com` | 报文与 BossKit 逐字节一致；握手不依赖子协议回显（明文 `ws://` 与回环自签 TLS 都测）；CONNECT 变体按序降级、首个 CONNACK 0 的变体在进程内缓存；只有下行里「非零业务码且不含消息负载」才是 `Rejected`，缺失 / 延迟 / 不匹配的 PUBACK 与断连一律 `Unknown`；错误文本与变体标签不含 Cookie / token / wt2；`mask_text` / `mask_message`（§14.2 用例）与 `validate_outgoing`（1–200 字、单行、无控制字符，拒绝 URL / 裸域名 / Markdown 链接 / 邮箱 / 手机号 / 微信号样式）；好友列表 ≤ 5 页按 `encrypt_job_id` 定位、历史解析与精确核验；节流上限钳制、招呼与消息共享间隔而每日上限只计已尝试的招呼、跨日重置、补录未发送只退还本次；熔断 trip 落库且只有显式 reset 解除、不可读的值按未熔断；另 `tests/mqtt_spike.rs` 的 4 项不联网用例断言生产传输层的错误文本与变体标签不含凭据（真实登录的 `geek_side_mqtt_viability` 仍为 `--ignored`） |
| 会话读取与同步（M4 / M6 未读） | `tests/conversations.rs`（8 项）· `tests/message_mqtt.rs::a_verified_message_marks_the_conversation_read`；BOSS mock 脚本化好友列表 / 历史 / `getUserInfo` | 本地读取不触网、无会话为 `null`；refresh 落库且内容脱敏、响应不含 `boss_remote_id`；平台无会话 → `null`；没有 Cookie 桶 → `COOKIE_NOT_READY` 且零请求；`sync_all` 把好友与本地岗位按 `encrypt_job_id` 配对并报告 `{synced, created, histories, failed, truncated}`；历史同步按 `text_sha256` + 时间认领 `pending` / `already_sent` 外发行并升级原行而不是插副本，`not_sent` / `rejected` 永不认领。会话未读（M6 阶段 B，`unread_counts_new_hr_messages_until_only_a_rest_read_clears_them`，只连 `boss_mock`）：没有会话时未读列表为空且不触网；本地补建的会话行以创建时刻为已读水位，之后同步进来的对方消息计未读（本人的回复不计），列表与岗位详情带未读数且不标记、`last_read_at` 不出库；MCP `get_conversation`（含 `refresh=true`）读取不标记，刷新多出的一条照常计未读；REST 按岗位 / 按 id 读详情、单岗位同步与 `refresh=true` 读取后清零，且水位不低于最新一条消息；全量同步不标记；消息经 MQTT 发送并核验成功后同样清零（`a_verified_message_marks_the_conversation_read`） |
| 平台写预览与票据（M4） | `tests/messaging_preview.rs`（4）· `tests/ticket_rules.rs`（6）· `tests/executor_contention.rs`（1）；夹具 `tests/common/writes.rs`（种子岗位 / 会话 / Cookie 桶 + 注入 mock 的 `make_state`） | 页面招呼预览只调一次 `getUserInfo` 核对账号、不连 MQTT、不占浏览器锁（`try_acquire(PageWritePreview)` 探测即放），批准前零尝试行、零额度；未批准执行 → 409 且票据仍 pending；批准后页面通道没有已登记的 Chrome 实例 → 附加之前 `released + LOGIN_REQUIRED{no_browser_instance}`、不扣额度、不熔断、任务总线 `reserved → released`、审计 `platform.write`（attempt id + `text_sha256`，无正文）；熔断 / 节流 / 账号不一致 / 登录态未就绪 / 岗位关闭的拒绝不发票据且无副作用；浏览器忙 → 预览 409 无票据；消息没有平台会话 → `CONVERSATION_NOT_FOUND` 且提示先发招呼；票据绑定方向 + 岗位 + 动作 + 规范化参数（含通道与文本）及权威 `origin`，换任一维度执行是 409 `CONFIRMATION_MISMATCH`；UI 票只能经 REST execute、Agent 票只能经 Agent 重放，跨来源拒绝且不消费、零 I/O；拒绝后 UI execute 与 Agent 重放都是 410 且零平台 I/O；批准不等于执行；执行时被节流拒绝 → 429 且票据作废；编辑文本重新预览取代旧票据（含已批准）；批准后岗位关闭 → 409 `JOB_CLOSED`、票据已消费；第二次写等待后 409 `WRITE_IN_PROGRESS` 且票据保持 approved |
| MQTT 通道（M4） | `tests/greeting_mqtt.rs`（6）· `tests/message_mqtt.rs`（10） | CONNECT → CONNACK → `attempted` → PUBLISH 固定招呼文本 → PUBACK → 好友列表核验 → `completed + verified`；平台好友里已有 → 点前 `released + already_greeted`；读满 5 页仍有更多且未找到 → `PLATFORM_UNAVAILABLE{reason:"friend_list_truncated"}` + `released`，不 CONNECT、不 PUBLISH、不扣额度，截断部分已找到则仍可继续；岗位缺 HR 平台标识 → `released` 并提示改用页面通道；核验拉取失败 / 未命中 → `unverified`、不熔断；每日上限只拦招呼；消息经历史精确核验（本人 → 目标、文本相同）；PUBACK 迟到 / 下行拒绝码 / 断连 / 服务端 PINGREQ 先到的四种结局；点前失败不写节流键；5 分钟内同文 → `already_sent` 不开尝试；补录后的行被同步认领 |
| 页面通道（M4） | `tests/greeting_page.rs`（8）· `tests/message_page.rs`（5）· `tests/wechat_page.rs`（12）· `tests/identity_mismatch.rs`（5）· `tests/throttle_rules.rs`（1）· `tests/fault_matrix.rs`（3）；全部经 `webdriver_mock` | 页面招呼：点「立即沟通」→ 好友列表核验；按钮已是「继续沟通」→ 不点击、`released + already_greeted`；点击后验证页 → `rejected` 并熔断 `page_write + send`；聊天按钮与弹层发送按钮必须精确文案、唯一结构标记；点击目标缺失 / 不可见 / 出视口 / 被遮挡 / 坐标或字段不可读时零 Actions、零 DOM 点击，点前 `released`、点后 `unverified`；点前失败零点击不熔断；ChromeDriver 不可用 / 浏览器忙 → 任何页面 I/O 之前 `released`；会话失联只在点前重建一次；点击后的结局进审计或待核对；没有 `encrypt_job_id` 不导航。页面消息：写脚本输入并发送 → 历史核验；写脚本没发出去 → `unverified` 并保留预占。换微信：点按钮 → 弹层「确定」→ 只有可靠聊天区域内的结构化交换卡片数增加才算核验，普通“交换微信”文本不计、区域不可读不当 0；已有卡片不点；按钮不可用 → `ACTION_DISABLED` 且会话行 `failed`；验证页只熔断 `page_write`；卡片不出现保持待核对直到补录；不占发送间隔。身份：三种页面动作都在第一次点击前 `released + BOSS_ACCOUNT_MISMATCH` 且只熔断主 scope；探针没有结果按本地错误不熔断；熔断对所有方向的预览生效且先于账号核对与浏览器占用；方向不借用他方向 Cookie 桶；执行时账号核对未完成 → 票据已消费、无尝试行。节流：间隔与每日上限按账号跨方向共享。故障矩阵：五个尝试点前后注入七类故障——点前 `released`、节流键原样、零平台写；点后保留预占、恰好一次平台写、不重试不换通道；任一尝试点后崩溃 → 启动对账转待核对、补录「未发送」逐条关闭 |
| 对账 / 待核对 / 熔断 / 健康（M4） | `tests/messaging_reconcile.rs`（1）· `tests/attempts_rest.rs`（6）· `tests/breaker_reset.rs`（1）· `tests/health.rs`（3） | 上次进程遗留的 `reserved` → `released`、`attempted` → `needs_manual_review + unverified`，关联消息行同步推进，审计 `attempt.reconciled`；待核对列表按方向隔离、只有待核对可补录、`verified` / `not_sent` 两个分支推进会话行与节流；`not_sent` 不得覆盖已被历史核验的消息，旧换微信补录不回退较新交换事实，较新的点前 `released` 行不误阻旧 `unverified` 清理，并发补录只终结与退款一次；熔断跨重启仍 open、只有 `POST /api/settings/breaker/reset` 解除并审计；health 的 `chromedriver` 为真实状态（含接管的外部进程）与 `env` 报告含 chromedriver |
| MCP 沟通工具组（M4） | `tests/mcp_messaging.rs`（2）· `tests/mcp_tools.rs`（目录 28） | 五个工具的注解（读 / 写、`destructiveHint`）；`send_greeting` 首次调用返回 `confirmation_required` 信封（含预览与 `nextStep`），未批准直接带 id 重放 → `CONFIRMATION_NOT_APPROVED`，批准后同参重放成功、再次重放 410；`get_conversation(refresh)` 读回落库结果；`send_message` 把文本全文绑进票据，换文本重放 → `CONFIRMATION_MISMATCH`；非 UUID 的 `confirmation_id` → 410；令牌作用域（外部只读 token 不能调写工具） |
| 只读探针与「在浏览器中查看」（M4） | `tests/page_probe.rs`（10）· `tests/browser_focus.rs`（7）；探针路由只在 `BOSSAGENT_DEV=1` 注册 | 探针：greet 流程只点岗位卡片（可选开详情），不点「立即沟通」；`open_detail=false` 时零点击并尊重 `city_code`；只按文案找到的卡片或未对齐的面板不当作目标；message / exchange 流程的会话文本只记长度；页面守卫在导航前拦下且零点击；卡片点击之后的失败被记录且会话仍关闭；浏览器忙 / 没有已登记实例 / ChromeDriver 不可用都是明确错误且无页面 I/O；mock 驱动断言没有收到任何写脚本与写点击；非 dev 构建没有该路由；非法入参 400。聚焦：已开的聊天标签被置前且不改动其它标签；没有聊天标签时才新开；浏览器忙直接报告且不碰 CDP；同方向页面写进行中可以聚焦但不新开标签；没有已登记实例 → `LOGIN_REQUIRED`；实例不应答 → `LOGIN_REQUIRED{browser_unreachable}`；CDP 失败有界并释放锁 |
| Web 沟通与监督（M4） | Vitest `messaging/write.test.ts`（16）· `dev/probe.test.ts`（4）· `hooks/useTaskStream.test.ts`（breaker / `attempt.update` 事件）· `hooks/useAgentStream.test.ts`（`conversation.update`）· `agent/toolSummary.test.ts` | 发送前即时校验与后端规则一致（长度 / 单行 / 联系方式）；greeting / exchange 的 UI execute 不带 preview 固定或异常文本、message 保留全文；刷新后按票据权威 `origin` 路由并从 preview 恢复参数，未知来源按 Agent；状态 → 语气 / 文案键；可编辑票据的判定；监督横幅的标签；快照里的 `breaker` / `active_attempt`（`undefined` = 保留旧值）、`attempt.update` 按 seq 去重、`breaker.tripped` / `breaker.reset` 合并、未知 scope 的处理；`conversation.update` 按岗位计数触发重载；五个新工具的摘要；探针面板的入参校验 |
| 面试捕获与生命周期（M5） | `tests/interviews.rs`（17 项；mock Pi 按 `mock-replies.json` 回放脚本回复，带标记的回复先发 `bossagent.interview_turn` 条目、再发 assistant `message_end`，条目与重放之间由 `common::copy_interview_extension` 复制的真实 `interview-turn.mjs` 解析）；另有 `interviews::{capture 4 · mod 5 · report 6 · plan 4}` · `storage::repos::interviews`（2）· `mcp::tools::interviews`（4）单测；全程不碰真实 Pi / Chrome | REST：列表（按岗位 / 状态筛选、最新在前、上限 100）/ 详情不出 `outline` / 放弃与 409 `ACTION_DISABLED` / 岗位 `related.interviews` / 审计；领域：创建绑定当前 Pi 会话、完成校验报告后写 Markdown 并置 `completed`。捕获：只对「当前方向 + 当前 Pi 会话」的 active 面试落库——他方向、他会话、已结束的面试都不写；带标记的回合按段拆行、题号取 `max(库内最后题号 + 1, 标记里的 N)`；不带标记的发言记 `summary`；用户回答去掉末尾岗位引用行、首题之前不记。自动中止：新建 / 切换 Pi 会话时先中止当前会话的面试并停止捕获；删除非当前会话时中止其遗留面试（当前会话本就不可删）；切换方向时中止原方向的 active 面试且不跨方向串写。Pi 崩溃重启后面试仍 active、恢复同一会话后继续捕获。快捷动作：`hint` / `skip` 写 `system` 行、`next` / `finish` 不写行；发出的提示以固定前缀开头、不会被记为回答；未出题即用 hint / next / skip → 409；非 active 或绑定在别的会话 → 409；Agent 正在输出 → 409 且刚写的系统行回滚。「转入简历建议」只发带岗位引用行的提示词、不写草案（未完成 / 无建议 → 400）。`interview.update` 经 `/ws/agent` 到达并可在重连后由 `GET /api/agent/state?since=` 重放。MCP：`create_interview` / `finish_interview` 两段确认闭环（未批准重放 409、批准后同参重放成功、再次重放 410、参数不符 `CONFIRMATION_MISMATCH`、同岗位票据取代）；8 题技术面含 1 次追问与 1 次提示，完成后 `asked = 8`、Markdown 含 8 段点评；报告未获批面试保持 active、被拒后旧票据失效；预览阶段拒绝违规报告且不出票（题号集合不符、JD 引用不在 JD 里、回答引用不在回答里、档案引用待确认 / 他方向）；重复 active 面试在预览与 consume 两处都是 409 `INTERVIEW_ACTIVE`；consume 绑定的是 consume 那一刻的 Pi 会话；预览后又问了题 → 409 `REV_CONFLICT`；放弃面试后已获批的报告票据不再生效；档案证据对照库里的真实档案项（引用待确认项 → 422 `EVIDENCE_NOT_CONFIRMED{question_no, profile_item_ids}`，改引用已确认项后通过，`ref` 规范化为 `[P-n]`）；Pi 换方向重启后两个旧 token 均被撤销（401），新方向的 token 看不到本方向的岗位与面试（404），本方向没有运行中的 Pi 会话时 `create_interview` → 503 |
| 回合解析器（M5） | `node --test resources/pi-extensions/interview-turn.test.mjs`（18 项）与 Rust 侧契约测试 `capture::extension_parser_output_is_accepted_by_parse_turn` 共用 `backend/tests/fixtures/interview-turn.json` | 标记出现在任意位置都能识别；四种标记各成一段、首个标记之前的文本是 `summary` 段；`\r\n` 归一、无标记 / 空文本 → `null`；只有 `question` 段带 `question_no`；对规范化全文再解析结果不变（幂等）；JS 解析器的输出必须是 Rust `parse_turn` 接受的形状（`rust_rejects` 用例除外，如题号 0）；条目类型常量两侧一致。Rust 侧另断言：`version ≠ 1`、段落不在全文里、非题目段带题号、空段落一律拒收 |
| Web 面试（M5） | Vitest `hooks/useInterview.test.ts`（4）· `interviews/config.test.ts`（5）· `interviews/progress.test.ts`（9）· `interviews/report.test.ts`（11）· `hooks/useAgentStream.test.ts`（`interview.update`）· `agent/toolSummary.test.ts` | 只认绑定在当前 Pi 会话上的那场面试、方向切换清空、按流事件水合；配置 → 预填提示词与 pinned 岗位一致；横幅的第 n / N 题、计时起点、按钮可用性（未出题 / 非当前会话 / Agent 输出中）、只认本场面试的待确认「提交报告」票据；雷达图顶点、按题号分组、证据标签；同一面试保留最新摘要；四个新工具的摘要 |
| 设置 / 审计 / 诊断 / Pi 配置导入（M6 阶段 A） | `tests/audit.rs`（1）· `tests/diagnostics.rs`（3）· `tests/pi_import.rs`（3）；`tests/workspace.rs` 的 `settings_get_put_and_validation` 扩充到节流、CDP 与 ChromeDriver 五个键；lib 单测 `diagnostics`（4）· `zip_store`（4）· `agent::config_import`（4）· `storage::repos::audit::list_page_filters_escapes_and_pages_by_keyset`（1）；源目录与数据目录都是临时目录，全程不读真实的 `~/.pi/agent`（`pi_import` 只连 mock Pi）；Web 纯逻辑 `settings/{settingInputs, loginRows, auditView, auditRefresh, piImport}.test.ts` · `messaging/write.test.ts`（熔断原因词汇）· `util.test.ts` · `api.test.ts`；`node --test desktop/download-policy.test.mjs` | 审计：按方向 / 动作前缀 / 结果筛选可组合，`%` / `_` 按字面量匹配，键集翻页无重复无遗漏、`next_cursor` 为 `null` 即到底，筛选下的游标只在该筛选内有效，`cursor` < 1 或非整数、`limit` > 500、`action` > 64 字节、`result` > 32 字节 → 400，读取不写审计。诊断：包可被 `zip` crate 回读且全部为 Stored，文件恰为白名单且顺序固定；JSON 行里的 `apiKey` / `token`、畸形 `type=cookies` 事件下 `items[].value`、`Bearer …`、`Authorization: …`、`token=`、单引号敏感键及 pretty JSON 的跨行敏感键值逐行打码，普通上下文的 `value` 与后续普通日志保持；`agent/pi/`、数据库、简历 / 定制简历与非白名单日志不出现在包里；超长文件按尾部截断并标记，任务日志只取最新 50 个、其余只在清单里计数；`settings.json` 不含 `mcp.external_token_hash` 与 `boss.account_id`；审计 `diagnostics.export` 只记文件名 / 字节数（不含 home 路径与敏感值）；空数据目录也能导出；`GET /api/workspace/paths` 给出 6 个数据目录。审计 / 诊断刷新：同数量票据 pending → approved 改变版本且顺序无关，deferred 旧响应不能提交 items / error / loading，显式失效生效；熔断已知原因经真实双语资源解析并正确插值。配置导入：预览只读（源目录与自管目录都不变、不审计、不重启）且只回打码值；凭据分类与 Pi 的解析次序一致（`auth.json` 的 Key 优先于 `models.json`，`$VAR` / `${VAR}` 用凭据自带 env 与后端进程环境解析，`!command` 原样复制、从不执行，OAuth 不可导入，无 Key 的自定义 provider 可导入）；apply 只写自管 `models.json`（节点与模型级字段原样、`apiKey` 为解析后的字面量），已存在的按 `overwrite` 跳过或覆盖，从不写自管 `auth.json` 与源目录；审计只含 provider id、来源类型与计数，Key 不进设置表与响应；全跳过时不写文件也不重启 Pi；空 picks / 重复 / 未知 / 不可导入 → 400 且合法项不落盘；不存在的目录、自管目录、没有两个配置文件的目录 → 400 |
| 对话体验纯逻辑（M6 阶段 B） | lib 单测 `mcp::preview_contract`（7 项）· `storage::repos::conversations::unread_counts_only_incoming_messages_after_the_read_watermark`；Vitest `chat/confirmationPreview.test.ts`（16）· `chat/retryFolding.test.ts`（7）· `chat/connectionBanner.test.ts`（10）· `interviews/resume.test.ts`（9）· `conversations/unread.test.ts`（8）· `onboarding/steps.test.ts`（11）· `hooks/useAgentStream.test.ts` 的重试进度 3 项；`tests/mcp_tools.rs`（目录仍为 32）与 `tests/skills.rs` 随套件回归 | 预览形状：每个通用写动作都有可通过的样例、契约表与 Web 卡片的动作清单一致，未知动作 / 逐层多余或缺失的键 / 票据岗位不符 / 值类型错误一律拒绝。卡片：阶段只由 `pending` / `approved` 票据的 `expires_at` 派生，待确认数只数仍在等用户的票据；各动作的摘要、目标行、关键字段与逐项列表（筛选项编码留在原始参数里，只有服务端掌握的事实保留服务端标题）；未登记的动作回退到原始目标 / 参数；缺键与类型不对时不出错；摘要里没有未解析的 i18n 键。折叠：连续出错后跟正常回复 → 折叠成该回复的 N 次；列表末尾 / 用户插话 / 用户中止之前 → 只留最后一条；多串互不影响；单独一条失败与其后的对话不动；非 user / assistant 消息不输出。横幅：按各家模型的措辞归类，多个词命中时取更具体的一类，不把标识符里的数字当错误码，每类都有标题与建议；只在末尾错误定型时出现（重试中 / Agent 忙 / 正常结束都不出），带折叠次数，Pi 没有重试过的失败同样报告；可重发内容保留完整原文、原空白与原 `pinned_job_id`；原无岗位的请求保持无岗位，不套用当前固定岗位，没有用户消息时不给；界面自己发出的 `[BossAgent …` 提示不重发。恢复：事件合并、别的方向的事件忽略；哪场面试需要恢复（多场取开始时间最新的），没有当前 Pi 会话时为空；按 `pi_session_id` 找会话；Agent 回复中 / 切换会话 / Pi 未运行时「回到面试」不可用。未读：快照整体替换、0 不进表、只清掉读到的那一个岗位、单个岗位的取值、会话相关工具调用结束后触发重取的键。引导清单：没有方向时只有第一步；资料未到为 `unknown` 且此时不提示；只按当前方向的登录态判定；ChromeDriver 可选，只算安装成功且没有提示的（与环境检测的完成规则一致）；下一步指向第一个未完成的必做步骤并跳过可选项；资料未到的步骤计入剩余步数；「不再提示」按方向存取。重试进度：`auto_retry_start` 置、`auto_retry_end` / `agent_settled` 清、快照说不再生成时清掉陈旧状态、载荷缺字段不崩，出错的助手消息始终留在原始列表里 |
| 对话页脚本走查（M6 阶段 B） | `BOSSAGENT_DEV_VERIFY=chat BOSSAGENT_DEV_VERIFY_QUIT=1 npm run dev`（临时 `BOSSAGENT_HOME`；`desktop/main.mjs` 的 `devVerify()`，报告 `<HOME>/logs/dev-verify.json`，截图 18 张）：真实 Pi 1.6.1 + 一个连不上的模型端点；页面内 `window.fetch` 替身只应答少数同源只读 GET（确认票据、面试列表与详情、会话列表、未读数、岗位会话、岗位列表 / 详情 / 关联、岗位筛选项元数据），其余请求照常到达后端；不用 CDP `Fetch.fulfillRequest`（Electron 37 的 header-client 模式下合成的响应没有响应头） | 首启引导清单（没有方向时只有创建卡片 → 建方向后「还差 3 步」→ 去设置页 / 去登录（对话框只看不点，取消）/ 去上传（档案标签）→「不再提示」后隐藏、「尚未配置模型」横幅回来、键按方向记在 localStorage → 清掉键重挂后清单回来 → 配好模型后「还差 2 步」）。重试折叠（实时：「自动重试中（第 1/3 次）」→ 1 条可见错误条目 +「已自动重试 3 次仍未成功」，没有「出错了」气泡；重载后两次失败 2 条、横幅相同、没有重试一行）。失败横幅（分类文案 + 错误原文；「重新发送上一条」后再次出现；可关闭）。确认卡片 7 张（待确认 5 张含平台写卡片、已批准带「重试通知」、已拒绝无按钮）；不在对话页时导航「对话」显示 5；岗位行可点。未读徽标（合成未读 ×2：岗位行与抽屉显示 → 读到详情后清零）。面试恢复横幅与「回到面试 / 放弃这场面试」，面试页标「在别的会话中」并给出「回到面试」。全程不点批准 / 拒绝 / 发送 / 登录 / 回到面试 / 重试通知，不派发按键事件；渲染进程报错、控制台错误、替身错误与报告顶层 `errors` 均为空，渲染进程全局对象与页面源码里没有令牌字面量 |
| 打包 / 退出 / 随包环境检测（M6 阶段 C） | lib 单测 `env_detect`（新增 `all_ok_ignores_python_only_when_the_sidecar_is_bundled` · `worker_report_follows_the_sidecar_lookup_order`）；`tests/health.rs`（3 → 4：新增 `env_recheck_locates_the_sidecar_from_the_resource_dir`）；`tests/shutdown.rs`（4 → 6：新增 `exit_stops_pi_before_waiting_for_the_http_server_to_drain` · `exit_does_not_wait_forever_for_an_open_request`）；`tests/sidecar_contract.rs`（8，含在 `cargo test` 内执行源码 sidecar 的 `--self-test`）；`node --test desktop/asar-files.test.mjs`（2）· `desktop/scripts/make-icon.test.mjs`（8）· `desktop/scripts/sidecar-env.test.mjs`（3，M6 缺陷复核）；Vitest `settings/envRows.test.ts`（10）；`npm --prefix desktop run build:sidecar` 对冻结产物的强制检查 | 环境检测：随包（`exe`）时缺 Python 不影响 `all_ok`，脚本方式下缺 Python 仍不达标；`worker` 报告按 `WorkerTarget::locate` 的次序给出 `exe` / `script` / 缺失，缺失时带安装指引；资源目录里没有 sidecar → `found:false` + 指引 + `all_ok=false`，health 的 `env.worker` 为 `null`；指向仓库 `resources/` → 回退到源码 `worker.py`。退出：有一条「Pi 停下来才断开」的连接时，退出流程仍先走到停 Pi 并自行结束（审计 `pi.stopped` 与 `app.stop` 各 1 条、PID 文件已释放）；有请求始终不结束时等满 `HTTP_DRAIN_TIMEOUT` 就照常结束。随包清单：`build.files` 用通配符收全顶层的非测试模块，且主进程模块的相对引用都落在随包文件里。图标：圆角外透明、每个尺寸都是 size × size 的 RGBA、ICO 头 / 条目目录 / 条目内容彼此一致、两次生成的字节完全一致、入库的 `icon.{png,ico}` 结构有效。环境表：行序、随包时 Python 行为「不需要」、脚本方式仍要求 Python、缺失时显示后端指引、没有 `worker` 字段的旧后端按脚本方式显示、两种语言包都有用到的键 |
| 打包版脚本走查（M6 阶段 C） | 对 `release/win-unpacked/BossAgent.exe` 分别以 `BOSSAGENT_DEV_VERIFY=settings` 与 `=chat` 加 `BOSSAGENT_DEV_VERIFY_QUIT=1` 启动（临时 `BOSSAGENT_HOME` 与 `--user-data-dir`；开发机上装有 Node 与全局 Pi 1.6.1）：30.1 s / 15 张截图与 67.0 s / 19 张截图；另以临时数据目录单独运行随包的 `bossagent-backend.exe`（`BOSSAGENT_RESOURCE_DIR` / `BOSSAGENT_WEB_DIR` 指向安装目录，PATH 上没有 Python）做后端协议冒烟 23 项 | 后端冒烟：`health.sidecar.running = true` 且 sidecar 是随包的 `worker.exe`，协议错误 0、日志无 `preload failed`；`health.env.worker = "exe"`；`all_ok = false`（只因为本机没有 ChromeDriver，Python 缺失不计入）；建方向 → 测试用 Key 的模型 → 显式选择 → Agent `ready` → `/bossagent:health` 为 `handled`、health 条目 32 个工具；诊断包 15,091 字节（`manifest.json` · `health.json` · `env.json` · `settings.json` · `projects.json` · `audit-tail.jsonl` · `logs/app.<日期>.log` · `logs/agent-audit.log`）；`/ws/agent` 与 `/ws/tasks` 升级成功；`GET /` 与带哈希的静态资源由 Rust 同源给出；收到关闭请求后后端 0.37 s 自行退出。界面走查：`errors` 为空，渲染进程全局对象与页面源码里没有令牌字面量，`health_tools = 32`；环境表显示「采集 sidecar ✓ 随包 worker.exe（不需要本机 Python）」与「Python — 不需要（采集 sidecar 已随包）」；对话页走查里到达 Rust 的 `filters/meta` 请求 0 个、BOSS 调用 0 次；应用自行退出。全程不登录真实账号、不调用真实模型、不启动真实 Chrome；「导出诊断包」只经 REST 验证（不点按钮），「打开数据目录」没有点击 |

各里程碑的协议冒烟按当期已注册工具子集断言，不提前要求 32 个；M5 起目录已是规划全量，冒烟断言 **32 = 16 读 + 16 写**（M6 全量冒烟沿用同一数字；M6 阶段 C 收尾以真实 Pi 1.6.1 实跑 `pi_smoke`，health 条目 32）。

**M0 第一天验证清单**（开发启动时逐项打勾，结论回写本节与对应 ADR）：

| # | 验证项 | 通过标准 | 关联 |
|---|---|---|---|
| 1 | `webRequest.onBeforeSendHeaders` 对 `ws://127.0.0.1:<port>/ws/agent` 握手注入 `X-BossAgent-Token` | Rust 侧 WS 鉴权通过；否则启用 IPC 中继回退 | ADR-009 |
| 2 | `--session-dir` 下的实际会话目录布局 | 确认为 `--<cwd>--/<ts>_<id>.jsonl`；`SessionIndex::scan` 递归可见；文件头 `cwd` 等于方向工作区才索引 | ADR-005 |
| 3 | `--approve` 启动前后 `~/.pi/agent/trust.json`（或自管目录下对应文件）无变化 | 进程级信任，不写文件 | ADR-004 |
| 4 | `/bossagent:health` 报告的工具数 | = 当期注册数；`tool_search` 未声明；`getActiveTools()` 结果一致 | ADR-002 |
| 5 | mock Pi 发出包装形状的 `tool_execution_end.result` | 确认卡片正确渲染 | §6.6 |
| 6 | `new_session` 响应后 `get_state` 得到新 `sessionFile` | 不依赖 `new_session` 事件 | ADR-020 |
| 7 | dev 模式 Origin 白名单与 `/mcp` 无 `Origin` 放行 | Vite 页面可连 REST / WS；外部 MCP 客户端无 `Origin` 可连 | §5.4、§9.4 |
| 8 | 子进程 env 中不存在 `BOSSAGENT_RUNTIME_TOKEN` | 见上表"子进程 env" | §6.1、§11.1 |
| 9 | `%APPDATA%\npm\node_modules` 定位 Pi 并读到 `version` 1.6.x | 不依赖 `npm root -g` | ADR-003 |
| 10 | 未显式选择模型时对话页阻断并给指引 | `get_available_models` 为空，或清单非空但没有持久化的 `project.<id>.model`，均为 `NoModel`；恢复失败也不得采用 Pi 自动模型 | ADR-021 |
| 11 | `PI_CODING_AGENT_DIR=<HOME>/agent/pi` 启动后 Pi 不加载 `~/.pi/agent/{extensions,skills}`；设置页表单写入的 `models.json` 被 `get_available_models` 列出并可 `set_model` | 确认隔离与配置链路 | ADR-021 |
| 12 | 对照 Pi 文档核对 `models.json` 对内置 provider 的 `apiKey` 写法（字面值 / `$ENV` / `!command`），决定表单写 `models.json` 还是 `auth.json` | 结论写入 ADR-021"评审修订" | ADR-021 |

**v0.4 历史验证记录**（2026-12-03；实机 Windows 11 · Electron 37.10.3 · Node 24.12.0 · Pi 1.6.0 · Python 3.14.3；当时 `cargo test --no-fail-fast` 84 项通过 + `pi_smoke` 实机 1 项（`--ignored` 单独运行）通过，`worker.py --self-test` 与 `check-pi.mjs` 通过；dev 与 `electron-builder --dir` 打包版各跑一遍完整链路）。以下数字只证明当时版本，不代表 v0.5 修改后的结果：

| # | 结论 | 证据 |
|---|---|---|
| 1 | ✅ `webRequest.onBeforeSendHeaders` 对 `ws://…/ws/agent` 握手注入成功，**无需 IPC 中继回退** | 两版 Rust 日志均有 `GET /ws/agent ws=true token_header=true origin=<渲染源>`；打包版 94/94 请求带头、0 拒绝；渲染进程全局 223 个字符串与页面 + 5 个同源资源源码无令牌字面量。打包版改为 Rust 同源托管（ADR-009 回写） |
| 2 | ✅ 但布局与预期不同：显式 `--session-dir` 下文件**直接**在 `<工作区>/agent/sessions/<ts>_<id>.jsonl`，无 `--<cwd>--/` 子目录；文件首条消息时才创建 | 打包版实测路径 `projects/p_1/agent/sessions/2026-12-02T16-27-27-550Z_01a2….jsonl`，header `cwd` = 工作区；`SessionIndex::scan` 递归 + header 校验两种布局均兼容（§6.7 已修订） |
| 3 | ✅ `--approve` 为进程级决定，前后无 `trust.json` 落盘（自管目录下亦无） | `tests/pi_smoke.rs` 断言；打包版 HOME 内 `find -name trust.json` 为空 |
| 4 | ✅ `/bossagent:health` 报告工具数 = 3，全部 `mcp__bossagent__*`，无 `tool_search` | `pi_smoke`：`disposition:"handled"`、`health_tools == Some(3)` |
| 5 | ✅ Rust 侧契约成立：mock `tool_execution_end.result.content[].text` → 信封 → `confirmation.created`；pending 重放 409、approve 后重放成功、reject 后 410，审计完整 | `tests/pi_lifecycle.rs` · `tests/mcp_tools.rs`。确认卡片的 React 渲染已实现，但**真实模型驱动的端到端卡片**尚未实机验证（验证用 provider 为假端点，Pi 无法发起工具调用）——待用户配置真实 Key 后在 M1 前补一次手工验证 |
| 6 | ✅ `new_session` 响应 `{cancelled:false}` 不产生事件，`get_state` 得到新 `sessionFile` | `tests/new_session.rs`；UI 新建会话实机可用 |
| 7 | ✅ dev 下 Vite 页面（`Origin: http://localhost:<vite>`）可连 REST / WS；打包版同源 `Origin == Host`；`/mcp` 无 `Origin` 的原生客户端可连 | `tests/rest_api.rs` · `tests/mcp_tools.rs`；dev 日志 `origin="http://localhost:<vite>"` |
| 8 | ✅ Pi 子进程 env 无 `BOSSAGENT_RUNTIME_TOKEN`，含 `PI_CODING_AGENT_DIR` / `BOSSAGENT_AGENT_TOKEN` / `BOSSAGENT_PROJECT_ID`，白名单外键为空 | `tests/pi_lifecycle.rs`（mock Pi 回显 env 键名） |
| 9 | ✅ 由 `%APPDATA%\npm\node_modules\@earendil-works\pi-coding-agent` 定位并读到 `version` 1.6.0，不依赖 `npm root -g` | `node scripts/check-pi.mjs`；`GET /api/env` 报告 |
| 10 | ✅ 未配置模型：创建方向 → Pi 拉起 → `no_model`；`POST /api/agent/prompt` → 400 `VALIDATION {no_model:true}`；对话页禁用并给"去设置页"入口 | dev 与打包版两份 `dev-verify.json`；截图 `dev-verify-flow.png` |
| 11 | ✅ Pi 以 `PI_CODING_AGENT_DIR=<HOME>/agent/pi` 启动，`agentDir` 指向自管目录；表单写入 `models.json` 后重启 → `get_available_models` 列出 `verify-dummy/dummy-model` → `set_model` 200 → `prompt` 200 `started`；Key 只出现在 `models.json`，DB（含 `-wal`）/ 日志 / 审计 / 所有响应均无 | `pi_smoke` 断言 `agentDir`；`dev-verify.json` 的 `privacy` 段：`models_json_has_key:true`，其余全 false |
| 12 | ✅ 结论：表单写 **`models.json`**。`providers` 为对象（按 provider id 键），内置 provider 也可用 `apiKey` 覆盖（字面值 / `$ENV` / `!command`），优先级 `--api-key` > `auth.json` > `models.json` > 环境变量；无需写 `auth.json` | Pi `models-configuration.md` + 实测自定义 provider `apiKey` 被 `get_available_models` 列出（ADR-021 回写） |

M0 退出标准对照：Electron 聊天 → Pi 流式回复并调用 `get_project`——流式链路实机打通（假端点下 Pi 返回 `Connection error`，UI 正确渲染用户消息、4 次重试错误与自动会话标题）；**真实模型下的流式文本与 `get_project` 工具卡片待用户配置真实 Key 后验证**。无模型阻断 → 设置页配置 → 可对话：实机闭环。`create_project` pending / approve / replay / consumed 与 reject 留审计：契约测试闭环。

**v0.5 审核修复验证记录**（2026-12-03）：`cargo clippy --all-targets -- -D warnings` 通过；`cargo test --no-fail-fast` **94 项通过、0 失败、1 项 ignored**；另显式执行 `pi_smoke --ignored`，真实 Pi 1.6.0 扩展 / MCP / 显式选模型流程 **1 项通过**。`npm --prefix web test`（Vitest）**4 项通过**，直接覆盖 resolved 先于旧 GET、迟到 Created、水合期间 WS 新票据与旧 seq；`npm --prefix web run build`、根 `npm run build`、`npm run check:pi`、`python crawler/worker.py --self-test` 均通过；中英文 locale JSON 与 161 个键对齐检查通过。新增回归还覆盖 available 非空但未显式选择仍为 `NoModel`、新 / 切会话不泄漏自动模型、可控 gate 下 start/start、start/restart、restart/switch、stop/restart、不同 provider 并发写、fresh 与模拟 legacy V1 → V2、confirmations GET 过滤。非请求退出的旧 monitor 被精确延迟到新 Ready 之后的交错时序尚无确定性测试，不以有序退出用例冒充该覆盖。

`cargo fmt --check` **未通过**：输出同时包含本轮文件与 `agent/events.rs`、`agent/locate.rs` 等未改文件的历史格式差异；本轮未对全仓做无关重排，因此格式门禁仍待单独整理。Windows 手工仍需覆盖 pending / approved 分别刷新恢复、通知失败重试、streaming 取消 / 确认 / abort 失败、快速重启切换，以及真实 V1 文件升级。**真实 provider 的 NoModel → 显式选模型 → 流式 + `get_project` → create_project 批准重放 / 拒绝仍是最终签核前置条件。**

**v0.6 M1 开发中记录**（2026-12-03，ADR-023）：
- 上段「真实 provider 端到端」前置条件（即 v0.4 清单 #5）**并入 M1 人工验收**：M1 演示链路（对话发起采集 → `start_collection` 确认卡 → 批准重放 → 任务面板 → `search_jobs` / `get_job` 推荐卡片）在真实模型下天然覆盖流式文本、工具卡与确认卡，结论随 M1 收尾记入 §14.2，不再单独补测。
- 新增契约测试（已通过，数字仅属当次执行）：`tests/shutdown.rs`（`POST /api/system/shutdown` 触发关闭信号并审计 `app.stop.request`；`POST /api/tasks/current/stop` 在空闲 / 运行中 / 终态下均不触发关闭）、`tests/tasks_ws.rs`（见上表 `/ws/tasks` 行）、`tests/tasks_rest.rs`（当前 / 历史 / 日志增量 / 事件补偿 / 启动孤儿对账 / 停止幂等与 409 `TASK_RUNNING`）。
- 上条「待补」的各项（登录 / 采集 / 断点续采任务的 sidecar 事件循环、`with_read_retry` 的重试计数与风控码不重试、CDP 预检、入库 upsert 与粗评分、`jobs_perf`）已随 S4–S7 落地，见下方「v0.7 M1 验证记录」与 §14.2 M1 验收表。

**v0.7 M1 验证记录**（2026-12-04；实机 Windows 11；数字为当次执行，命令均从 `backend/` 运行）：

- `CARGO_INCREMENTAL=0 cargo clippy --all-targets -j 3` 无警告；`CARGO_INCREMENTAL=0 cargo test -j 3 --no-fail-fast`：lib 单测 **143 通过**，集成 **28 个测试二进制 147 通过、0 失败、2 ignored**（`mqtt_spike` 的真实登录态用例与 `pi_smoke` 需人工 / 实机单独运行）。
- `python crawler/worker.py --self-test` → `self-test ok: 6 commands, 8 event types, 20 replay events`（`tests/sidecar_contract.rs::worker_self_test_passes` 在 `cargo test` 内再跑一遍）。`npm --prefix web test`（Vitest）**40 通过（4 个文件）**。
- `tests/jobs_perf.rs` 当次实测（AC-06-1 要求 1000 行下筛选 < 300 ms）：入库 1000 行 294 ms；关键词 + 评分排序 50 条 29 ms；城市 + 薪资区间 + 薪资排序 19 ms；经验 + 学历 + 时间区间满页 200 条 62 ms；最新排序满页 200 条 61 ms；无结果 8 ms；仅新岗位计数 5 ms；游标翻完 1000 行（5 页）合计 382 ms；详情 3 ms。
- 安全自查：`grep -rn "acquire().await" backend/src` 为空（所有浏览器锁均为 `try_acquire`）；`tests/zhipin_http.rs` 与 `tests/task_login.rs` 断言 Cookie 值不出现在 `Debug` 输出与任务日志；测试夹具把 `cdp.port` 绑到空闲端口、关闭器为 fake，从不启动也不结束真实 Chrome；`--self-test` 不导入 DrissionPage；`pi_smoke` 使用临时 `PI_CODING_AGENT_DIR`，不读写 `~/.pi/agent/`。
- **仍待人工**（需用户本人 BOSS 登录态与真实模型）：真实 Chrome 全链路、真实模型端到端（含 v0.4 清单 #5）、MQTT spike 实跑——见 §14.2 M1 验收表 #14–#16。

**v0.8 M1 缺陷复核验证记录**（2026-12-04；实机 Windows 11；以下为修复后的完整执行结果，不沿用上方历史数字）：

- 从 `backend/` 执行 `CARGO_INCREMENTAL=0 cargo clippy --all-targets -j 3`：通过、无警告；`CARGO_INCREMENTAL=0 cargo test -j 3 --no-fail-fast`：lib **145 通过**，集成 **28 个测试二进制 153 通过、0 失败、2 ignored**。ignored 仍是真实登录态 MQTT 用例与需本机 Pi 的 `pi_smoke`，未计入通过数。
- 从仓库根目录执行 `python crawler/worker.py --self-test`：`self-test ok: 6 commands, 8 event types, 20 replay events`；`npm --prefix web run typecheck`、`npm --prefix web test`、`npm --prefix web run build` 均通过，Vitest **4 个文件 47 项通过**。
- 新增回归覆盖：账号设置非法值 / DB 解码错误不得换绑；sidecar drain `Lagged` → `SIDECAR_EVENT_LOST`；任务 reservation 的退出等待与有界超时；活动任务 / 页面写期间删除方向均 409 且资源保留；WorkerError partial 入库后任务仍 failed 且暴露续采 stats；跨组合计数、EOF 停止、Cookie 域边界；Web 旧水位补偿、首快照低 seq 重置、连接代际与日志分页。
- 覆盖边界：`Lagged` 为确定性单元测试，未新增完整 fake-sidecar 事件洪水集成测试；Jobs 的 loading 修复经代码审查与 Web 全量检查验证，未引入组件交互测试框架。真实 Chrome / 真实模型 / MQTT 三项仍为 ⏳ 待人工，fake sidecar 不能替代。

**v0.10 M2 验证记录**（2026-12-05；实机 Windows 11；数字为当次执行，命令均从仓库根目录以 `CARGO_INCREMENTAL=0 … -j 3` 运行，测试构建目录与开发运行中的 `backend/target` 分开）：

- `cargo clippy --manifest-path backend/Cargo.toml --all-targets -- -D warnings`：通过、无警告；`cargo test --manifest-path backend/Cargo.toml --no-fail-fast`：lib **192 通过**，集成 **34 个测试二进制 172 通过、0 失败、2 ignored**（仍是 `mqtt_spike` 的真实登录态用例与需本机 Pi 的 `pi_smoke`，未计入通过数）。
- `python crawler/worker.py --self-test` → `self-test ok: 7 commands, 8 event types, 26 replay events`；`node --test desktop/boss-login.test.mjs` 6 项通过；`npm --prefix web run typecheck` / `test` / `build` 均通过，Vitest **13 个文件 105 项通过**。
- `examples/resume_probe.rs` 对用户提供的真实中文简历样本（样本目录不入库，这里只记统计量）：PDF 151,684 字节 → 2,916 个非空白字符、CJK 占 62.0%、U+FFFD 0 个、解析 179 ms；Markdown 6,873 字节 → 2,791 个非空白字符、CJK 占 53.8%、U+FFFD 0 个（ADR-026）。DOCX 没有真实样本，只有合成夹具覆盖。
- `tests/jobs_perf.rs` 当次实测（debug 构建）。5000 行：入库 1568 ms；关键词 + 评分排序 68 ms；城市 + 薪资区间 + 薪资排序 32 ms；经验 + 学历 + 时间区间满页 70 ms；最新排序满页 54 ms；无结果 49 ms；仅新岗位计数 6 ms；游标翻完 5000 行（25 页）合计 2163 ms；详情 9 ms；确认档案后经调度器全库重评 1131 ms（5000 行全部变化、`with_profile: true`）；重评后评分排序首页 47 ms、首条置信度 `high`。1000 行：入库 272 ms；六条查询 22 / 17 / 53 / 55 / 8 / 5 ms；游标翻完（5 页）333 ms；详情 5 ms。
- **仍待人工**（需真实模型与真实样本）：上传 → 自动 `/skill:resume-match` → 档案确认 → 画像 → 匹配分析的端到端，见 §14.2 M2 验收表 #8–#10；M1 的 #14–#16 不变。

**v0.11 M3 验证记录**（2026-12-05；实机 Windows 11；数字为当次执行，命令均从仓库根目录以 `CARGO_INCREMENTAL=0 … -j 3` 运行，`cargo test` 的构建目录用 `CARGO_TARGET_DIR` 指到仓库外的临时目录——开发运行中的 `npm run dev` 占着 `backend/target/debug/bossagent-backend.exe`，不停止用户进程）：

- `cargo clippy --manifest-path backend/Cargo.toml --all-targets -j 3 -- -D warnings`：通过、无警告；`cargo test --manifest-path backend/Cargo.toml -j 3 --no-fail-fast`：lib **223 通过**，集成 **37 个测试二进制 179 通过、0 失败、2 ignored**（`mqtt_spike.rs` 的真实登录态用例与需本机 Pi 的 `pi_smoke.rs`，未计入通过数），doc-tests 0。M3 新增的 `tests/suggestions.rs`（2）· `tests/tailored.rs`（1）· `tests/mcp_resumes.rs`（2）与 `tests/agent_rest.rs` 的固定岗位用例均在内；lib 比 v0.10 多 31 项（`evidence` 15 · `resumes::suggestions` 4 · `resumes::tailored` 6 · `storage::repos::{suggestions,tailored}` 2 · `mcp::tools::resumes` 4）。
- `cargo test --manifest-path backend/Cargo.toml --test pi_smoke -- --ignored`（本机 Pi 1.6.x，同一临时构建目录）：**1 项通过**——真实 Pi 加载扩展，`health` 条目恰为 23 个 `mcp__bossagent__*`，三个随包技能都被识别。
- `python crawler/worker.py --self-test` → `self-test ok: 7 commands, 8 event types, 26 replay events`（sidecar 本里程碑未改动）；`node --test desktop/boss-login.test.mjs` 6 项通过。
- `npm --prefix web run typecheck` / `test` / `build` 均通过，Vitest **17 个文件 145 项通过**（M3 新增 `resumes/suggestions` · `resumes/tailored` · `chat/pinned` · `i18n/locales` 四个文件，并扩充 `agent/toolSummary`）。
- 覆盖边界：Web 没有组件交互测试框架，建议审阅页、定制简历编辑器、固定岗位面板与「查看来源消息」跳转只经 typecheck、纯逻辑单测与构建验证，页面交互待人工走查（§14.2 M3 验收表）。真实模型驱动 `/skill:tailor-resume` 的两段流程、`EVIDENCE_*` 在真实对话里的呈现同样未经自动化验证——契约测试用 mock Pi / rmcp 客户端，不替代真实模型。
- **仍待人工**（需真实模型）：建议草案 → 审阅 → 定制简历的端到端、固定岗位对话、来源消息跳转、编辑器版本冲突，见 §14.2 M3 验收表 #8–#11；M1 的 #14–#16 与 M2 的 #8–#10 不变。

**v0.12 M4 验证记录**（2026-12-06；实机 Windows 11；数字为当次执行，命令均从仓库根目录以 `CARGO_INCREMENTAL=0 … -j 3` 运行，`cargo test` / `clippy` 的构建目录用 `CARGO_TARGET_DIR` 指到仓库外的临时目录——开发运行中的 `npm run dev` 占着 `backend/target/debug/bossagent-backend.exe`，不停止用户进程）：

- `cargo clippy --manifest-path backend/Cargo.toml --all-targets -j 3 -- -D warnings`：通过、无警告；`cargo test --manifest-path backend/Cargo.toml -j 3 --no-fail-fast`：lib **297 通过**，集成 **57 个测试二进制 271 通过、0 失败、2 ignored**（`mqtt_spike.rs` 的真实登录态用例与需本机 Pi 的 `pi_smoke.rs`，未计入通过数），合计 568，doc-tests 0。lib 比 v0.11 多 74 项，主要是 `zhipin` 的 protocol 4 · ws 3 · mqtt 5 · mask 4 · throttle 5 · breaker 3 · history 6 · user 2，`messaging` 6，`browser` 的 webdriver 7 · driver 7 · page 3 · greet 2 · wechat 2 · message 1 · scripts 2 · probe 2 · focus 3，`conversations` 2，`storage::repos::{conversations,attempts}` 3，`mcp::confirm` 的 `consume_ui` 1，`env_detect` 的 chromedriver 报告 1（其中 3 项是从 `tests/mqtt_spike.rs` 并入 lib 的原 spike 单测：报文字节向量、变长整数解码、与 tungstenite 服务端互通）。
- M4 新增 20 个集成测试文件：`conversations`（6）· `messaging_preview`（4）· `mcp_messaging`（2）· `greeting_mqtt`（5）· `message_mqtt`（8）· `greeting_page`（8）· `message_page`（5）· `wechat_page`（11）· `executor_contention`（1）· `messaging_reconcile`（1）· `attempts_rest`（1）· `breaker_reset`（1）· `ticket_rules`（5）· `identity_mismatch`（5）· `throttle_rules`（1）· `fault_matrix`（3）· `page_probe`（10）· `browser_focus`（7）· `health`（3）· `mqtt_transport`（8）；另扩充 `mcp_tools`（目录 28）· `skills`（四个技能）· `tasks_ws`（快照 `breaker` / `active_attempt`）· `task_collection`（页面写持锁时登录 / 采集入口同样立即 409）· `pi_smoke`（28 个工具），以及 `browser_lock` / `cdp_preflight` / `sidecar_contract` / `zhipin_http` 的夹具适配；夹具新增 `common/{mqtt_mock, webdriver_mock, writes}.rs` 并扩充 `boss_mock`（按路径脚本化好友列表 / 历史 / `getUserInfo` / `get/wt` 与命中计数）与 `cdp_mock`；`tests/mqtt_spike.rs` 由 7 项减为 4 项不联网用例 + 1 项 `--ignored`（3 项单测并入 lib，见上）。全部只连进程内 `boss_mock` / `mqtt_mock` / `webdriver_mock` / `cdp_mock`，不启动、不结束任何真实 Chrome，不触碰真实的 9515 / 9333 端口，`DriverManager` 的启停用例注入假的进程操作。
- `cargo test --manifest-path backend/Cargo.toml --test pi_smoke -- --ignored`（本机 Pi 1.6.x，同一临时构建目录）：**1 项通过**——真实 Pi 加载扩展，`health` 条目恰为 **28** 个 `mcp__bossagent__*`，四个随包技能都被识别。
- `python crawler/worker.py --self-test` → `self-test ok: 7 commands, 8 event types, 26 replay events`（sidecar 本里程碑未改动）；`node --test desktop/boss-login.test.mjs` 6 项通过。
- `npm --prefix web run typecheck` / `test` / `build` 均通过，Vitest **19 个文件 175 项通过**（M4 新增 `messaging/write` · `dev/probe` 两个文件，并扩充 `hooks/useTaskStream` · `hooks/useAgentStream` · `agent/toolSummary` · `i18n/locales`）。
- 覆盖边界：全部平台写只对 mock 验证。**MQTT 握手变体、PUBLISH 的真实 PUBACK / 拒绝报文形态、页面选择器与「交换卡片」的报文标记都还没有在真实平台上看过**（spike 未实跑，见 §16 与附录 D 的 ✱ 项）；真实 chromedriver 进程的拉起、附加与窗口置前同样未经自动化验证。Web 没有组件交互测试框架，沟通小节、平台写卡片、横幅、熔断面板与待核对列表只经 typecheck、纯逻辑单测与构建验证。
- **仍待人工**（需真实 ChromeDriver / 登录态 / 平台）：ChromeDriver 实机、只读探针、真实链路（招呼 → 起草 → 消息 → 换微信）、故障演练，见 §14.2 M4 验收表 #10–#13；M1 的 #14–#16、M2 的 #8–#10 与 M3 的 #8–#11 不变。

**M4 缺陷复核与修复验证记录**（2026-12-06；基于 `65dc7c8` 的工作区修复，不覆盖上方 v0.12 的历史数字）：

- 静态审查确认并修复 11 组缺陷：页面按钮精确文案 / 唯一标记与点击目标 fail-closed、结构化交换卡片、截断好友列表按未知处理、UI 招呼执行参数、权威票据 `origin` 与刷新恢复、人工补录保护权威 / 较新事实、T2 同事务读回、`already_sent` 历史认领、ChromeDriver 端口切换。独立复核再补两项边界：较新的点前 `released` 换微信行不阻碍旧 `unverified` 清理；owned 驱动的进程查询失败不等于已退出，保留登记且不启新实例。
- `cargo clippy --manifest-path backend/Cargo.toml --all-targets -j 3 -- -D warnings`：通过、无警告；`cargo test --manifest-path backend/Cargo.toml -j 3 --no-fail-fast`：lib **305 通过**，集成 **58 个测试二进制 281 通过、0 失败、2 ignored**（真实 Pi 与真实 BOSS MQTT），合计 **586**，doc-tests 0。Rust 构建继续使用仓库外独立 `CARGO_TARGET_DIR`，未停止开发进程。
- `npm --prefix web run typecheck` / `test` / `build` 均通过，Vitest **19 个文件 178 项通过**；`python crawler/worker.py --self-test` → `self-test ok: 7 commands, 8 event types, 26 replay events`；`node --test desktop/boss-login.test.mjs` 6 项通过；17 个页面脚本均通过 `node --check`。
- 文档检查提取 31 个 ARCH + 2 个 PRD Mermaid 块，37 个锚点、0 断链、0 未闭合代码围栏；改动的消息状态图已用 Mermaid CLI + 系统 Chrome 渲染。`cargo fmt --manifest-path backend/Cargo.toml -- --check` **仍有全库格式差异**（输出包含多处本轮未触及的 `agent/*` 等文件）；按仓库约束未把全库格式化混入本轮行为修复。
- 所有 MQTT / WebDriver / BOSS 交互仍只打进程内 mock，mock 不求值 JavaScript，未启动真实 Chrome / ChromeDriver、未探测真实 9515 / 9333、未运行真实 MQTT spike。真实页面 DOM、平台报文与真实链路仍须完成 #10–#13 的人工验收，本轮结果不能替代。

**v0.13 M5 验证记录**（2026-12-06；实机 Windows 11；数字为当次执行，命令均从仓库根目录以 `CARGO_INCREMENTAL=0 … -j 3` 运行，`cargo test` / `clippy` 的构建目录用 `CARGO_TARGET_DIR` 指到仓库外的临时目录——不停止用户的开发进程）：

- `cargo clippy --manifest-path backend/Cargo.toml --all-targets -j 3 -- -D warnings`：通过、无警告；`cargo test --manifest-path backend/Cargo.toml -j 3 --no-fail-fast`：lib **332 通过**，集成 **58 个测试二进制 298 通过、0 失败、2 ignored**（`mqtt_spike.rs` 的真实登录态用例与需本机 Pi 的 `pi_smoke.rs`，未计入通过数），合计 **630**，doc-tests 0。lib 比 M4 缺陷复核时多 27 项：`interviews::{capture 4 · mod 5 · report 6 · plan 4}`、`storage::repos::interviews` 2、`mcp::tools::interviews` 4、`agent::events` 2（条目上膛与回退、用户消息成为回答）。
- M5 只新增一个集成测试文件 `tests/interviews.rs`（17 项，见上表「面试捕获与生命周期」行）；另扩充 `mcp_tools`（目录 32 与四个工具的注解 / schema）· `skills`（五个技能）· `pi_smoke`（32 个工具）。mock Pi 新增按 `mock-replies.json` 回放脚本回复与「条目先于 `message_end`」的顺序；夹具新增 `tests/fixtures/interview-turn.json`（与 Node 测试共用）。全程只连 mock Pi 与 rmcp 客户端，不启动任何真实浏览器或驱动。
- `cargo test --manifest-path backend/Cargo.toml --test pi_smoke -- --ignored`（本机 Pi 1.6.1，同一临时构建目录）：**1 项通过**——真实 Pi 加载带相对导入 `.mjs` 的随包扩展（无 `extension_error`），`health` 条目恰为 **32** 个 `mcp__bossagent__*`，五个随包技能都被识别。`npm run check:pi` → 1.6.1。
- `node --test resources/pi-extensions/interview-turn.test.mjs` **18 项通过**；`python crawler/worker.py --self-test` → `self-test ok: 7 commands, 8 event types, 26 replay events`（sidecar 本里程碑未改动）；`node --test desktop/boss-login.test.mjs` 6 项通过。
- `npm --prefix web run typecheck` / `test` / `build` 均通过，Vitest **23 个文件 210 项通过**（M5 新增 `hooks/useInterview` · `interviews/config` · `interviews/progress` · `interviews/report` 四个文件，并扩充 `hooks/useAgentStream` · `agent/toolSummary` · `i18n/locales`）。
- 覆盖边界：面试流程全部打 mock Pi——**真实模型是否遵守标记协议（一条消息一题、追问上限、不带标记不夹带题目）、方案与报告 JSON 的真实生成质量、8 题端到端体验都未经自动化验证**；mock 的脚本是按规则写的，不替代真实模型。Web 没有组件交互测试框架，面试横幅、配置弹窗与面试页只经 typecheck、纯逻辑单测与构建验证。P1 中断恢复的界面随 M6 阶段 B 补齐（§5.4），M5 只验证了「Pi 崩溃重启后面试仍 active、恢复同一会话后继续捕获」这一基础；界面的纯逻辑另有 Vitest（`interviews/resume.test.ts`），横幅与面试页按钮的走查仍是人工项。
- **仍待人工**（需真实模型）：真实模型驱动的 8 题技术面 → 报告端到端、界面走查（横幅 / 快捷动作 / 面试页 / 雷达图）、面试进行中切换方向，见 §14.2 M5 验收表；M1 的 #14–#16、M2 的 #8–#10、M3 的 #8–#11 与 M4 的 #10–#13 不变。

**v0.14 M5 缺陷复核验证记录**（2026-12-07；实机 Windows 11；数字为当次执行，命令均从仓库根目录运行，不覆盖上方历史记录）：

- `CARGO_INCREMENTAL=0 cargo clippy --manifest-path backend/Cargo.toml --all-targets -j 3 -- -D warnings`：通过、无警告；`CARGO_INCREMENTAL=0 cargo test --manifest-path backend/Cargo.toml -j 3 --no-fail-fast`：lib **334 通过**，集成 **58 个测试二进制 302 通过、0 失败、2 ignored**，合计 **636**，doc-tests 0。ignored 仍是 `mqtt_spike` 的真实登录态用例与需本机 Pi 的 `pi_smoke`，本轮未运行它们。
- `tests/interviews.rs` 由 17 增至 **21 项**：新增 new-session / switch-session RPC 门闩竞态、旧 Pi 快照下的方向隔离、finish 预览与 consume 的会话所有权回归，并扩充 to-suggestions 防污染；lib 新增 `agent::events` 的 aborted / error 与多文本块两项。门闩由 mock Pi 在会话状态改变前等待，测试不靠任意 sleep 碰概率。
- `npm --prefix web run typecheck` / `test` / `build` 均通过，Vitest **23 个文件 212 项通过**；`node --test resources/pi-extensions/interview-turn.test.mjs` **18 项通过**；`git diff --check` 通过。
- 覆盖边界不变：所有面试流程仍打 mock Pi，未做真实模型 8 题面试或界面手工走查；本轮未运行真实 MQTT spike、真实 Chrome / ChromeDriver，也未把 mock 结果当作真实平台或真实模型验证。

**v0.15 M6 阶段 A 验证记录**（2026-12-07；实机 Windows 11；数字为当次执行，命令均从仓库根目录运行，不覆盖上方历史记录）：

- `cargo fmt --check`：仍报全库既有差异（仓库自 M3 起手工排版），本段未单独格式化；`cargo clippy --all-targets -D warnings`：0 警告。
- `cargo test`：lib 346 passed；集成 61 个二进制 309 passed、0 failed、2 ignored（`mqtt_spike` 真实登录用例与 `pi_smoke`，按约定不随套件运行）；合计 655。本段新增：`tests/audit.rs` 1 · `tests/diagnostics.rs` 3 · `tests/pi_import.rs` 3，lib 单测 12。
- Web：`typecheck` 通过；Vitest 28 个文件 / 255 项通过；`build` 通过。`python crawler/worker.py --self-test`：ok。`node --test desktop/boss-login.test.mjs desktop/download-policy.test.mjs resources/pi-extensions/interview-turn.test.mjs`：29 项通过。
- `npm run dev` 走查（`BOSSAGENT_DEV_VERIFY=settings`，临时 `BOSSAGENT_HOME`）：REST 路径全部走一遍（设置写入含越界值、按方向的登录状态、审计筛选 / 翻页 / 非法游标、数据目录、诊断包的响应头与字节数、配置导入的预览 / 导入 / 再次导入 / 拒绝 OAuth / 空选择，以及「任何响应里都没有明文 Key」）；界面路径：「沟通与浏览器」经真实表单完成「越界值就地提示且「保存」禁用 → 合法值保存 → REST 回读」，导入对话框经真实界面以临时假配置完成一次覆盖导入，其余分区截图核对。脚本能到达但未点击的只有系统「另存为」对话框。
- 走查发现并修正 1 个缺陷：`ImportCandidate.missing_env` 为空时被省略序列化，而前端类型要求它恒为数组，候选列表整棵渲染为空——改为恒序列化，并在契约测试里加断言。
- 覆盖边界：全程不读真实的 `~/.pi/agent`，不启动真实 Chrome，不探测真实端口；`mqtt_spike` 与 `pi_smoke` 未运行。
- **仍待人工**：用真实 `~/.pi/agent` 导入一次并确认导入后真实模型可用；打包版里「导出诊断包」的「另存为」对话框（阶段 C）；M1–M5 的待人工项不变（§14.2）。

**v0.16 M6 阶段 B 验证记录**（2026-12-08；实机 Windows 11；数字为当次执行，命令均从仓库根目录运行，不覆盖上方历史记录）：

- `cargo fmt --check`：仍报全库既有差异（本段未单独格式化，与行为改动分开）；`cargo clippy --all-targets -D warnings`：0 警告。
- `cargo test`：lib 354 passed；集成 61 个二进制 311 passed、0 failed、2 ignored（`mqtt_spike` 与 `pi_smoke`，按约定不随套件运行）；合计 665（阶段 A 为 655）。本段新增：lib 单测 `mcp::preview_contract` 7 项与 `storage::repos::conversations` 的未读水位 1 项；集成 `tests/conversations.rs` 的未读用例 1 项（7 → 8）与 `tests/message_mqtt.rs` 的发送后标记已读 1 项（9 → 10）。
- Web：`typecheck` 通过；Vitest 34 个文件 / 318 项通过（阶段 A 为 28 / 255）；`build` 通过。`python crawler/worker.py --self-test`：ok（7 个命令、8 种事件、26 条回放事件）。`node --test desktop/boss-login.test.mjs desktop/download-policy.test.mjs resources/pi-extensions/interview-turn.test.mjs`：29 项通过。语言包 zh-CN / en 各 1277 个键、占位符一致。`git diff --check` 无空白问题。
- `BOSSAGENT_DEV_VERIFY=chat` 脚本走查（临时 `BOSSAGENT_HOME`，真实 Pi 1.6.1 + 连不上的模型端点）：§14.1「对话页脚本走查」行列出的各项全部成立，18 张截图；渲染进程报错、控制台错误、替身错误与报告顶层 `errors` 均为空，渲染进程全局对象与页面源码里没有令牌字面量。
- 走查中发现并修正 1 个既有缺陷：岗位抽屉里候选状态与沟通小节两个面板用了相同的 React key（M4 起即如此），改为 `candidate-<id>` / `conversation-<id>`。
- 两个实机确认的事实：（1）Electron 37 下 CDP `Fetch.fulfillRequest` 合成的响应没有响应头，脚本走查改用页面内 `window.fetch` 替身；（2）Pi 1.6.1 的 `get_messages` 返回模型上下文投影，被自动重试替代的失败尝试不在其中，所以重载后没有「已自动重试 N 次」一行、可见错误条目数与实时流一致（一次失败的提问 → 实时 1 条；两次 → 重载后 2 条）。
- 开发中的一次失误（已修正）：未读集成测试的夹具一度在 `serve()` 之后才替换 BOSS 客户端，用例向真实 BOSS 域名发出过 1 次 HTTPS GET（只带合成的测试 Cookie，没有用户数据）；已改为在 `serve()` 之前安装 `boss_mock`，`test_support` 默认指向已关闭的回环端口，之后未再触网。
- 覆盖边界：走查不连真实模型、不登录真实账号、不启动真实 Chrome，全程不批准 / 拒绝票据、不发送消息；`mqtt_spike` 与 `pi_smoke` 未运行。
- **仍待人工**：真实模型下各类失败的横幅文案与「重新发送上一条」；真实 HR 消息到达后的未读徽标；真实模型下面试中途重启 Pi 后「回到面试」的端到端；真实模型产出的确认卡片；阶段 C 的打包验收；M1–M5 的待人工项不变（§14.2）。

**v0.17 M6 阶段 C 验证记录**（2026-12-08；实机 Windows 11；数字为当次执行，命令均从仓库根目录运行，不覆盖上方历史记录）：

- `cargo fmt --check`：仍报全库既有差异（13,163 处 / 210 个文件；本段未单独格式化，与行为改动分开）；`cargo clippy --all-targets -D warnings`：0 警告；`git diff --check` 无空白问题。
- `cargo test`：lib 356 passed；集成 61 个二进制 314 passed、0 failed、2 ignored（`mqtt_spike` 与 `pi_smoke`，按约定不随套件运行）；合计 670（阶段 B 为 665）。本段新增：lib 单测 `env_detect` 2 项；集成 `tests/shutdown.rs` 2 项（4 → 6）与 `tests/health.rs` 1 项（3 → 4）。`cargo test --test pi_smoke -- --ignored` 单独运行通过（真实 Pi 1.6.1，health 条目 32 个工具）。
- Web：`typecheck` 通过；Vitest 35 个文件 / 328 项通过（阶段 B 为 34 / 318）；`build` 通过。`python crawler/worker.py --self-test`：ok（7 个命令、8 种事件、26 条回放事件）。`node --test`：`boss-login` · `download-policy` · `interview-turn` 共 29 项，加 `desktop/asar-files.test.mjs` 2 项与 `desktop/scripts/make-icon.test.mjs` 8 项，合计 39 项通过。语言包 zh-CN / en 各 1281 个键、占位符一致。
- 构建：`.venv-sidecar/` 为 Python 3.14.3 · PyInstaller 6.22.3 · DrissionPage 4.1.1.4（开发态为 4.1.1.2，`requirements.txt` 只锁 `>=4.1,<5`）；`build:sidecar` 的三项强制检查通过（PyInstaller 有一条 `discover_hook_directories` 警告，指向 DrissionPage 里一个不存在的可选 hook 目录 `DrissionRecord.__pyinstaller`，不影响产物）；`dist:dir` 与 `dist:win` 均成功。体积：后端 30.65 MB、随包 sidecar 35.49 MB / 152 个文件、免安装目录 343.26 MB / 197 个文件、NSIS 安装包约 112 MiB。随包的后端 exe 与 `backend/target/release` 下的逐字节一致；安装包、随包的后端 exe 与 `app.asar` 都不早于任何打进包里的源文件（文档不进包）。两个实测细节：`extraResources` 的 `to` 相对于 `<安装目录>/resources/`（所以随包 sidecar 落在 `resources/resources/crawler/`，即 `<资源目录>/crawler/`）；`worker.exe --self-test` 与 `--import-check` 在 PATH 上没有 Python 时照常通过。
- 打包版验收：随包后端协议冒烟 23 项与 `settings` / `chat` 两种脚本走查的结论见 §14.1 对应两行与下方 M6 阶段 C 表。
- 走查中发现并修正 2 个既有缺陷：（1）应用退出时后端被 Pi 在 `/mcp` 上的长连接卡住，从不自行退出（ADR-032；变异检查：恢复旧次序则回归测试失败）；（2）打包版漏带 `download-policy.mjs`，启动即报「A JavaScript error occurred in the main process」（`build.files` 改为通配符并由 `asar-files.test.mjs` 守住）。两者此前未被发现：前者被 Electron 8 s 兜底的 `taskkill` 掩盖，后者因为阶段 C 之前从未启动过打包版。
- 覆盖边界：验收全部在本开发机完成（装有 Node 与全局 Pi），不是干净机器；安装包未签名；`mqtt_spike` 未运行；全程不登录真实账号、不调用真实模型、不启动真实 Chrome。
- **仍待人工**：干净机器 / 虚拟机上的安装（含 SmartScreen 提示）与首启；打包版的真实登录与采集；「导出诊断包」的系统「另存为」对话框与「打开数据目录」；窗口与托盘图标的目检；真实模型下的对话 → 确认卡片 → 采集 / 面试全链路；M1–M5 与 M6 阶段 A / B 的待人工项不变（§14.2）。

**v0.18 M6 缺陷复核验证记录**（2026-12-08；实机 Windows 11；数字为当次执行，命令均从仓库根目录运行，不覆盖上方历史记录）：

- `CARGO_INCREMENTAL=0 cargo clippy --manifest-path backend/Cargo.toml --all-targets -j 3 -- -D warnings`：通过、无警告；`CARGO_INCREMENTAL=0 cargo test --manifest-path backend/Cargo.toml -j 3 --no-fail-fast`：lib **360 通过**，集成 **61 个测试二进制 314 通过、0 失败、2 ignored**，合计 **674**，doc-tests 0。ignored 仍为 `mqtt_spike` 真实登录用例与需本机 Pi 的 `pi_smoke`，本轮未运行。新增 lib 回归 4 项：诊断脱敏 1、sidecar 畸形 Cookie 事件日志 1、shutdown 提前 Err / task panic 2；诊断 REST 用例扩充合成秘密与跨行值断言。
- Web：`typecheck` 通过；Vitest **36 个文件 / 331 项通过**；`build` 通过（仍有主 chunk 约 504.70 kB 的既有体积提示）。新增 `auditRefresh` 2 项，`connectionBanner` 增至 10 项；熔断文案测试改用真实双语资源。`node --test` 全量 **43 项通过**，其中新增 sidecar 环境 3 项、登录临时 session 下载 1 项。`python crawler/worker.py --self-test`：ok（7 个命令、8 种事件、26 条回放事件）。
- 构建：三次 `build:sidecar`（独立构建及 `dist:dir` / `dist:win` 前置步骤）均通过 `--self-test`、`--import-check` 与白名单环境协议 ping；Windows 冒烟环境实际包含 `SystemRoot`，PATH 为 System32。`dist:dir` / `dist:win` 均成功；`app.asar` 实查含 `download-policy.mjs`，随包后端与 `backend/target/release` 逐字节一致。产物约：后端 **30.64 MiB**、sidecar **35.49 MiB / 152 个文件**、免安装目录 **343.26 MiB / 197 个文件**、NSIS 安装包 **111.95 MiB**；未签名。
- 打包版 `settings` 走查：退出码 0，**14 张截图**，`health_tools = 32`，顶层及各页面错误数组均为空；设置、审计、诊断与配置导入均只操作临时数据。打包版 `chat` 走查：第二次完整运行退出码 0，**18 张截图**，所有布尔检查为真，顶层 / renderer / console / shim 错误均为空；首次运行曾在重载截图时遇到 `Current display surface not available for capture` 而中断，未改产品代码，原配置重跑后完整通过。
- 覆盖边界：走查均使用独立临时 `BOSSAGENT_HOME` 与临时 Electron `--user-data-dir`，报告读取后删除；不读真实 `~/.pi/agent`，不启动真实 Chrome / ChromeDriver，不登录真实账号，不批准或拒绝真实票据，不调用真实模型，不运行 MQTT spike。混合 RFC3339 offset 的时间比较仍是 §16 记录的单列后续项，本轮未以局部 SQL 改动冒充完整修复。

### 14.2 证据校验单测

`evidence` 模块（§10.6；**M3 已实现**，见 ADR-028）：下表是设计期的 12 条用例，第三列是 v0.11 对应的单元测试（`backend/src/evidence/mod.rs`，共 15 项，另 3 项覆盖决定合并、重新绑定与 JSON 解析）：

| 用例 | 期望 | 单测 |
|---|---|---|
| 事实型 `add` 且 `risk=safe` 无绑定 | 拒绝（`EVIDENCE_MISSING`）；`emphasize` 等其他 action 同样校验 | `case_01_safe_item_without_binding_is_rejected` |
| 事实型绑定 `pending` 项 | 拒绝（`EVIDENCE_NOT_CONFIRMED`） | `case_02_binding_to_pending_item_is_rejected` |
| 绑定他方向 id | 拒绝（`EVIDENCE_CROSS_PROJECT`） | `case_03_binding_across_projects_is_rejected` |
| 块 `content_hash` 变化且未重绑 | 拒绝（`EVIDENCE_STALE` / `EVIDENCE_MISSING`，AC-07-5）；与上一版完全相同的块跳过校验（AC-07-6） | `case_04_edited_blocks_must_be_rebound_and_unchanged_ones_are_frozen` |
| 非事实型（heading / layout）无绑定 | 允许；事实型块无绑定拒绝 | `case_05_non_factual_blocks_need_no_evidence_but_factual_do` |
| `avoid` 项标记 `approved` | 拒绝（400 `avoid_not_approvable`） | `case_06_avoid_items_can_never_be_approved` |
| 建议 `risk=needs_confirmation` 且无绑定 | 允许保存为草案，但不出现在正文；编号按提交顺序分配 | `case_07_unconfirmed_items_may_be_saved_and_ids_follow_order` |
| 建议来源块 `approved + safe` | 同方向 / 岗位 / revision 且批准文本哈希一致时允许 | `case_08_approved_safe_suggestion_block_is_accepted_with_its_hash` |
| 建议来源块 rejected / needs_confirmation / avoid / 未知 item | 拒绝（`EVIDENCE_NOT_CONFIRMED` / `EVIDENCE_MISSING`） | `case_09_suggestion_sources_must_be_approved_and_safe` |
| 建议来源块跨方向 / 跨岗位 / 跨 revision | 拒绝（`EVIDENCE_CROSS_PROJECT` / `EVIDENCE_STALE`） | `case_10_suggestion_must_match_project_job_and_revision` |
| 批准后修改建议文本但未重新审阅 | 文本哈希不符，拒绝（`EVIDENCE_STALE`） | `case_11_edited_suggestion_text_is_stale` |
| 快照冻结 | 修改档案项或建议后，历史简历的档案证据与建议来源 / 文本哈希不变（AC-07-6） | `case_12_snapshot_freezes_evidence_for_unchanged_blocks` |

`zhipin::mask`（**M4 已实现**，`backend/src/zhipin/mask.rs`，单测 4 项）：外发校验 `validate_outgoing` 对手机号样式、邮箱、URL、裸域名（`www.` / `github.com/`）、Markdown 链接、微信号样式、换行、制表与其它控制字符、空白、201 字符逐一拒绝，通过时裁掉首尾空白（`validate_outgoing_rejects_links_contacts_and_multiline`，AC-10-2）；展示与入库前的脱敏 `mask_text` 覆盖同一组样式外加 ≥ 7 位数字串，并且不误伤版本号、短数字与常见技术词（`mask_text_redacts_contacts_urls_and_long_digit_runs`）；`mask_message` 按消息类型脱敏，交换卡片整体替换为占位符、非文本消息只留类型（`messages_are_masked_by_type_before_storage`）；检测器逐字节扫描并给出首个命中的字节区间（`detectors_report_the_first_match_with_byte_spans`）。

**M1 验收表**（v0.8 缺陷复核，2026-12-04）。「自动化」= v0.8 记录的完整 `cargo test` / Vitest / `--self-test` 实际结果；标「待人工」的三行需要用户本人的 BOSS 登录态或真实模型，尚未执行，结论回写本表。

| # | 验收项 | PRD | 证据 | 结果 |
|---|---|---|---|---|
| 1 | 方向采集配置：六个已知键字段级校验（关键词 ≤ 10 个、城市 ≤ 10 个且须在码表、上限各有范围）、PATCH 合并、`null` 复位、未知键保留；`AGENTS.md`「采集方向」段幂等渲染；Pi 运行中推迟到下次启动 | F-02-02 | `tests/projects_config.rs`（5）· `tests/mcp_collection.rs` update 两例 | ✅ 自动化 |
| 2 | 登录任务：成功即绑定统一账号并持久化到期时间；账号一致只校验不换绑；设置读取失败 / 持久化值损坏 fail-closed，原绑定不被覆盖；不一致 → `BOSS_ACCOUNT_MISMATCH` + 作废登录态 + 丢桶 + 审计；sidecar 错误码原样落任务；10 分钟硬上限到点 → `LOGIN_TIMEOUT` 并向 sidecar 发 stop；stop → `stopping` → `stopped` 且运行中续租；停止无应答 → `STOP_TIMEOUT` 并重启 sidecar；sidecar 退出 → `SIDECAR_EXITED`；sidecar 重启失败 → 503 且不占队列与锁；槽位 / 锁 / 端口三种争用均 409 且逆序释放；重启后凭持久化到期时间派生登录态；日志不含 Cookie 值 | F-02-01 · AC-02-8 · AC-02-9 · AC-02-11 · AC-09-3 | `tests/task_login.rs`（14）· `tests/zhipin_http.rs`（9） | ✅ 自动化 |
| 3 | 采集任务：批次即时入库并发 `jobs.updated`；停止后已入库保留，下次采集按库刷新既有岗位；停止留下的快照被入库并提示可续采；`WorkerError` 的 detail 快照经 Rust 校验后入库，任务仍 failed 且 stats 暴露 `partial_file / pending_details`；工作区外的 `partial_file` 忽略并告警；`COOKIE_EXPIRED` → failed + 作废登录态 + 再启动 409；`VERIFY_PAGE` 失败但保留岗位 / 浏览器 / 登录态；协议错误 ≥ 100 行 → `SIDECAR_PROTOCOL` + 重启；`STOP_TIMEOUT`；6 小时上限到点 → `TIMEOUT` 并发 stop；启动门禁（配置 / 登录态 / 槽位 / 锁 / 端口）；收尾时账号不一致 → failed 但保留岗位；`getUserInfo` 非过期失败不影响成功 | F-02-03 · F-02-04 · AC-02-3 · AC-02-5 · AC-02-8 | `tests/task_collection.rs`（13）· `tests/browser_lock.rs`（2） | ✅ 自动化 |
| 4 | 断点续采：完整岗位与补回的详情入库后删除快照；被停止或仍待补 → 保留快照等下次续完；启动校验快照 / 登录态 / 资源争用（404 / 400 / 409）；失败保留快照 | F-02-05 · AC-02-7（P1） | `tests/process_partial.rs`（4）· `--self-test` 11b | ✅ 自动化 |
| 5 | 浏览器锁与 CDP 预检：登录持锁时采集立即 409、释放时通知 `/ws/tasks`；实例按端口登记、按方向移除；预检全部分支（§14.1） | F-02-03 · AC-02-5 · AC-02-12 | `tests/browser_lock.rs`（2）· `tests/cdp_preflight.rs`（15） | ✅ 自动化（关闭器为 fake） |
| 6 | 岗位库：upsert 保留 `first_seen_at` / `is_new`、同公司 + 职位 + 城市不同 `boss_job_id` 分别入库；全部筛选 / 排序 / 游标；看详情清零 `is_new`；REST 与 MCP 逐条一致、MCP `limit` ≤ 50；作用域与方向隔离；1000 行性能（数字见 §14.1） | F-06-01 · AC-02-6 · AC-06-1 · AC-06-2 | `tests/jobs_repo.rs`（1）· `tests/jobs_query.rs`（5）· `tests/mcp_jobs.rs`（4）· `tests/jobs_perf.rs`（1） | ✅ 自动化 |
| 7 | 粗评分 v2：每条入库岗位带 1–5 分、理由、理由码、置信度、匹配级别；未配置档案时置信度为 low | F-02-08 · AC-02-4 | `scoring::coarse` / `jobs::normalize` 单测（lib 145 的一部分）· `tests/jobs_repo.rs` | ✅ 自动化 |
| 8 | 筛选项元数据：在线拉取与内置表合并并缓存 12 小时；部分失败与回退路径永远 200 | F-02-10 | `tests/filters_meta.rs`（2） | ✅ 自动化 |
| 9 | MCP 11 个工具（§9.4）：两阶段确认的每条分支；`reject` / `supersede` 阻断；`request_login` / `start_collection` 批准后任务真的启动，`get_login_state` / `get_task_status` / `stop_collection` 如实跟随；`stop_collection` 免确认并按方向与采集类任务限定范围；重放时槽位已占 → `TASK_RUNNING` 且票据已消费 | F-02-11 · AC-04-2 | `tests/mcp_tools.rs`（4）· `tests/mcp_collection.rs`（12）· `tests/mcp_jobs.rs`（4）· `tests/skills.rs`（1） | ✅ 自动化 |
| 10 | 任务查询 / 事件流 / 关闭与删除守卫：当前 / 历史 / 日志增量 / 事件补偿；`/ws/tasks` 快照首帧、有序增量、`Lagged` 重同步；孤儿对账；stop 只停任务，`POST /api/system/shutdown` 才关应用；退出先停止并等待任务终态且有界超时；活动任务 / 页面写期间删除方向均 409 且 DB 与目录保留 | F-02-04 · AC-02-9 · AC-02-10 | `tests/tasks_rest.rs`（3）· `tests/tasks_ws.rs`（3）· `tests/shutdown.rs`（4）· `tests/workspace.rs`（6） | ✅ 自动化 |
| 11 | sidecar 契约与线程模型（§14.1 sidecar 行）；sidecar env 无 `BOSSAGENT_RUNTIME_TOKEN` | — | `tests/sidecar_contract.rs`（8）· `--self-test` 13 段剧本 | ✅ 自动化 |
| 12 | Chrome 环境检测：缺失时标红并给出安装指引，存在时报版本；`/api/health` 的 `chrome` 段 | F-09-01 · AC-09-1 | `env_detect` 单测（`chrome_report_missing_and_found` 等）· `tests/cdp_preflight.rs` 的 health 例 · `tests/sidecar_contract.rs`（Chrome 拉不起来 → `CHROME_LAUNCH_FAILED`，用被文件占用的 profile 目录模拟，不开真实浏览器） | ✅ 自动化 |
| 13 | Web：任务流 hook（快照优先、旧水位重连补偿去重、`lagged` → resync、新连接首快照低 seq 重置、连接代际隔离、日志分页）、岗位查询参数构造、采集配置表单校验；Agent 流与确认卡（M0）。Jobs 空方向 / 非法筛选清 loading 已修复，尚无专门组件交互测试 | F-02-04 · F-06-01 | Vitest 47 项：`useTaskStream` · `jobsQuery` · `configForm` · `useAgentStream` | ✅ 自动化（边界见 §14.1） |
| 14 | **真实 Chrome 全链路**：设置页环境行显示 Chrome → 默认只打开应用内扫码窗口 → 扫码后无可见临时 Chrome、新起实例被关闭（复用实例保留）→ 尚未采集就重启应用仍可采集 → 配置 2 关键词 × 2 城市、上限 60 → 采集 ≤ 60 条且每条含 JD → 中途停止不丢 → 断点续采 → 登录中启动采集 409 `BROWSER_BUSY` → 外部占用 `cdp.port` 时 409 `CDP_PORT_IN_USE` → 外部 Chrome 备用登录可用 → 关闭 Electron 后 Rust 8 s 内退出 | AC-02-1 · AC-02-2 · AC-02-3 · AC-02-5 · AC-02-11 · AC-02-12 · AC-09-1 | 人工（PRD 限额内，遇验证页只验证 `VERIFY_PAGE` 路径） | ⏳ 待人工 |
| 15 | **真实模型端到端**（含 v0.4 清单 #5）：对话「帮我采集上海的后端岗位」→ `start_collection` 预览确认卡 → 批准 → Pi 重放 → 任务面板进度 / 日志 → 「推荐几个岗位」→ `search_jobs` / `get_job` 卡片；未启用 `read` / `bash` 时 `job-search` 技能被内联进系统提示 | AC-04-1 · AC-04-2 · F-06-03 | 人工 | ⏳ 待人工 |
| 16 | **MQTT spike 实跑**：A / B / C 三问与 go / no-go，结论回写 ADR-011 修订与 §16 | — | `docs/spikes/MQTT-SPIKE.md` §2 运行、§5 记录 | ⏳ 待人工 |

M1 未做、按计划顺延：PyInstaller 随包（M6）；岗位详情里的简历 / 面试 / 沟通区（M3–M5；候选 / 评估区已随 M2 加入）；5000 行基准（已随 M2 完成，见下表 #4）；Chrome 指纹一致性复核（ADR-012，随 M4 页面动作实测）。

**M2 验收表**（v0.10，2026-12-05）。「自动化」= v0.10 记录的完整执行结果；标「待人工」的三行需要真实模型与真实简历样本，尚未执行，结论回写本表。

| # | 验收项 | PRD | 证据 | 结果 |
|---|---|---|---|---|
| 1 | 简历上传与版本：`.md .txt .pdf .docx` 且 ≤ 10 MiB；上传即解析、版本自增、列表 / 详情 / 提取文本（≤ 200 KiB）；扫描件或空文档仍入库并标 `needs_ocr`、不自动解析；不支持的格式 / 超限 → 400，加密 / 损坏 PDF → 422 `PARSE_FAILED`；文件只落在 `<工作区>/resume/`、数据库存相对 `HOME` 的路径；方向隔离；审计 `resume.upload` | F-03-01 · F-03-05 | `tests/resumes.rs`（2）· `resumes::parser`（9）· `resumes::service`（4）单测 | ✅ 自动化 |
| 2 | 档案项：Agent 抽取的项逐条在简历原文定位 `source_ref`，定位不到 / 批内重复 / 含联系方式的项被拒且不影响其余项，写入一律待确认；手动新增 / 编辑 / 拆分 / 合并 / 拒绝 / 恢复 /「全部确认」；编辑已确认或已拒绝项回到待确认，只有用户能确认；类型 / 标题 / 详情 / 熟练度 / 来源校验；每项带 `[P-n]`、来源与原文引用 | F-03-02 · F-03-03 · F-03-06 · AC-03-3 | `tests/profile.rs`（1）· `profile::items`（9）单测 · `tests/mcp_profile.rs` 的 upsert / confirm 例 | ✅ 自动化 |
| 3 | 求职画像：摘要只含已确认项——技能、年限（基本信息优先，否则按经历月份求和）、学历；画像写入方向采集配置仍走 `update_project_config` 两阶段确认 | F-03-07 · AC-03-4 | `profile::summary`（3）单测 · `tests/profile_rescore.rs` 的摘要断言 · `tests/mcp_collection.rs` 的 update 例 | ✅ 自动化（模型给的建议是否合理待人工，#9） |
| 4 | 岗位重评分：入库即带已确认画像的评分；档案任何变更后 500 ms 去抖、分块全库重评，只回写评分列有变化的行；发 `jobs.updated{reason:rescore}` 与 `profile.updated{reason:rescore}`、审计 `profile.rescore`；输入未变不重评；应用退出前冲刷。5000 行基准（M1 顺延）：6 条筛选各 < 1 s、游标翻完 25 页、全库重评 < 10 s 且全部 `high`（实测见 §14.1 v0.10） | F-02-08 · AC-02-4 · AC-06-1 | `tests/profile_rescore.rs`（1）· `profile::rescore` 单测 · `tests/jobs_perf.rs` 5000 行例 | ✅ 自动化 |
| 5 | 匹配分析持久化：一批 ≤ 20 条、一次确认；`covered` 只认已确认档案的 `[P-n]`，岗位须属于本方向，不合格的条目被拒且不影响其余条，整批被拒 → 400；评估带结论 / 理由 / 缺口 / 风险 / 模型 / 时间，随岗位详情带出；不影响粗评分与排序 | F-05-02 · F-05-04 · AC-05-1 · AC-05-2 | `tests/mcp_candidates.rs` 的 save 例 · `jobs::assessment`（2）单测 | ✅ 自动化 |
| 6 | 候选：`set_candidate_status` 两阶段确认、一次一个岗位、非法迁移在预览即拒；REST `PUT / DELETE /api/jobs/:id/candidate` 与 `GET /api/candidates`；状态机同 §10.7；详情与关联带出候选；MCP `list_candidates` 与 REST 同序同形 | F-05-03 · AC-05-3 | `tests/candidates.rs`（1）· `tests/mcp_candidates.rs`（3）· `jobs::candidates`（3）单测 | ✅ 自动化 |
| 7 | Web：简历页（拖拽 / 点选上传与前置校验、版本历史、查看原文、手动新增、编辑 / 合并 / 拆分 / 拒绝 / 恢复 / 全部确认、`[P-n]` 点击定位原文）；上传后 Pi 就绪即自动发送 `/skill:resume-match`，否则保留「开始解析」；岗位抽屉的候选区与「Agent 评估」区；岗位页「分析新增」预填；对话消息里的 `[P-n]` 可点击；`jobs.updated{reason:rescore}` 提示 | F-03-01 ~ F-03-07 · F-06-02 | Vitest 13 个文件 105 项（M2 新增 `agent/{ready, profileRefs, toolSummary}` · `jobs/candidates` · `profile/{upload, autoParse, batch, display}` 八个文件，并扩充 `useAgentStream` 与 `api`）· typecheck · build | ✅ 自动化（无组件交互测试框架，页面交互待人工走查） |
| 8 | **真实模型：解析档案**——档案页上传真实 PDF → 版本历史出现 v1、「查看原文」中文正常 → Pi 就绪后自动出现 `/skill:resume-match` 消息 → 工具卡「解析简历档案 → 新增 N 项」→ 批准 → 待确认 Tab 出现带 `[P-n]` 的项，点击引用能在原文高亮；文本型 PDF 上传后 1 分钟内出档案项 | AC-03-1 · AC-03-3 | 人工 | ⏳ 待人工 |
| 9 | **真实模型：求职画像**——「生成求职画像」→ 对话给出关键词 / 城市 / 薪资 / 学历建议 → `update_project_config` 卡片批准后配置页可见 | AC-03-4 | 人工 | ⏳ 待人工 |
| 10 | **真实模型：匹配分析**——岗位页「分析新增」→ 每条按模板输出并带 `[P-n]` → `save_job_assessments` 卡片批准 → 抽屉显示「Agent 评估」→「加入候选」→ 状态沿链路推进 | AC-05-1 · AC-05-3 | 人工 | ⏳ 待人工 |

M2 未做、按计划顺延：`evidence` 快照与定制简历（**已随 M3 完成**，见下表）；对话里确认档案项的界面入口（**已随 M3 完成**）；抽屉的「与 Agent 讨论 / 生成定制简历」按钮与「定制简历」小节（**已随 M3 完成**），「模拟面试 / 与 HR 沟通」（**已随 M4 / M5 完成**）；扫描件 OCR（P1）。`/skill:` 前缀在 RPC 模式下是否被 Pi 展开未经自动化验证（§16）：技能正文已内联进系统提示，未展开时把 Web 里的常量换成自然语言提示即可。

**M3 验收表**（v0.11，2026-12-05）。「自动化」= v0.11 记录的完整执行结果；标「待人工」的四行需要真实模型，尚未执行，结论回写本表。

| # | 验收项 | PRD | 证据 | 结果 |
|---|---|---|---|---|
| 1 | 建议草案：`save_resume_suggestions` 两阶段确认，每岗位一份，重新生成即新版本并清空审阅决定；JD 引用须逐字出自岗位 JD；`risk=safe` 须绑定已确认档案项，`needs_confirmation` / `avoid` 可不绑定；全部校验在预览阶段完成、非法输入不出票；预览逐条列出并把将丢弃的决定与旧定制简历列为警告；`suggestion_item_id` 版本内稳定（界面显示 `S<n>`） | F-07-01 · AC-07-1 · AC-07-7 | `tests/mcp_resumes.rs` 的 save_resume_suggestions 例 · `resumes::suggestions`（4）单测 · `mcp::tools::resumes`（4）单测 | ✅ 自动化 |
| 2 | 建议审阅（REST）：列表 / 按岗位读取 / 详情；接受 / 拒绝 / 编辑逐条保存、整单原子；`approved` 要求生效风险为 `safe`、绑定仍全部已确认，`avoid` 与编辑后未重新绑定的条目不可接受；重新绑定换上已确认档案项后风险变为 `safe`、决定回到待定；`status` 在有任一决定后为 `reviewed`；`revision` 不符 → 409；方向隔离；审计 `suggestion.decide` / `suggestion.rebind` | F-07-02 · F-07-03 · AC-07-2 · AC-07-7 | `tests/suggestions.rs`（2）· `evidence`（15）单测 | ✅ 自动化 |
| 3 | 定制简历生成：`save_tailored_resume` 两阶段确认；建议须已审阅、`suggestion_revision` 须等于当前版本；建议来源块只能是 `approved + safe` 且文本逐字等于 `edited_text ?? suggestion` 的条目，其余事实型块必须绑定已确认档案项；该岗位已有简历时须带 `expected_revision`；按块渲染 Markdown 写入 `<工作区>/tailored/`，`file_path` 相对 `HOME`；证据快照在保存时冻结；`list_tailored_resumes` / `get_tailored_resume` 与 REST 同形 | F-07-04 · AC-07-1 · AC-07-2 · AC-07-6 · AC-07-8 | `tests/mcp_resumes.rs` 的 save_tailored_resume 例 · `tests/tailored.rs`（1）· `resumes::tailored`（6）单测 | ✅ 自动化 |
| 4 | 定制简历编辑（REST）：`PUT /api/tailored/:id` 带版本号，保存后 `revision + 1` 并重写文件；与上一版完全相同的块豁免校验（证据已冻结），改动的事实型块须重新绑定，建议来源块改了文本即判为过期（界面自动转为档案绑定块）；缺版本号 / 版本不符 → 400 / 409，证据不足 → 422 并带 `block_id`；岗位详情 `related.resumes` 与列表带出摘要；审计 `tailored.save` / `tailored.update` | F-07-05 · AC-07-3 · AC-07-4 · AC-07-5 · AC-07-6 | `tests/tailored.rs`（1）· `evidence::case_04` · `resumes::tailored::update_exempts_unchanged_blocks_and_rejects_changed_ones` | ✅ 自动化 |
| 5 | 固定岗位上下文：消息末尾追加「[岗位 #id] 公司 · 职位 · 城市 · 薪资」（空字段跳过）并以结构化参数 `pinned_job_id` 调用 `POST /api/agent/prompt`；岗位不属于 Agent 当前方向或不存在 → 404 且不下发 | F-04-08 | `tests/agent_rest.rs::pinned_job_must_belong_to_agent_project` · Vitest `chat/pinned.test.ts` | ✅ 自动化 |
| 6 | `tailor-resume` 技能随包：两段流程之间必须停下等用户审阅；保存草案后提示去审阅；生成前重新读取审阅结果；JD 引用逐字；只用已接受且文本未变的建议；覆盖带 `expected_revision`；`resume-match` 收尾指向它；声明的工具名全部在目录中 | F-07-01 · F-07-04 · AC-07-7 | `tests/skills.rs`（1）· `pi_smoke` 实机（技能被真实 Pi 识别） | ✅ 自动化 |
| 7 | Web：简历页三个标签（档案 / 建议审阅 / 定制简历）；建议卡片的接受 / 拒绝 / 编辑 / 重新绑定 /「我确认这段经历属实」（建档 → 确认 → 重新绑定 → 可接受）；保存草案成功后在聊天页自动切到审阅、其他页面出提示；对话来源档案项（`source_ref` 指向保存建议的那条消息）与「查看来源消息」跳转；定制简历编辑器（增删改排序、类型、绑定、来源徽标、Markdown 预览、保存、打开文件位置、409 / 422 提示）；岗位抽屉的「与 Agent 讨论 / 生成定制简历 / 建议审阅」入口与「定制简历」小节；聊天固定岗位面板（404 时提示并取消固定） | F-04-08 · F-07-02 · F-07-05 · F-06-02 | Vitest 17 个文件 145 项（M3 新增 `resumes/{suggestions,tailored}` · `chat/pinned` · `i18n/locales`，扩充 `agent/toolSummary`）· typecheck · build | ✅ 自动化（无组件交互测试框架，页面交互待人工走查） |
| 8 | **真实模型：建议草案**——岗位抽屉「生成定制简历」→ 聊天出现固定岗位面板 → 发送后 Agent 取 JD 与档案、弹出「保存建议草案 × N」确认卡片，`items` 逐条带类型 / 风险 / JD 引用 / 绑定 → 批准 → 自动进入「建议审阅」；没有已确认档案支撑的建议只标 `needs_confirmation`，Agent 保存后停下提示去审阅 | AC-07-1 · AC-07-7 | 人工 | ⏳ 待人工 |
| 9 | **真实模型：审阅到定制简历**——接受 / 拒绝 / 编辑各一条并保存 → 标 `needs_confirmation` 的条目点「我确认这段经历属实」→ 建档并变为可接受 →「继续：让 Agent 生成定制简历」→ Agent 重新读取审阅结果（编辑后的文本原样进入正文）→ 确认卡片 → 「定制简历」标签出现该文件、「打开文件位置」打开 `tailored/` 目录 | AC-07-2 · AC-07-3 · AC-07-7 | 人工 | ⏳ 待人工 |
| 10 | **界面走查**——编辑器改标题保存成功（版本 +1）；改动事实型块并清空绑定 → 保存被拒并提示重新绑定；第二次保存制造版本冲突 → 提示重新载入；档案卡片「查看来源消息」跳回保存建议的那条消息；固定岗位对话里 Agent 的回答确实围绕该岗位 | AC-07-4 · AC-07-5 · F-04-08 | 人工 | ⏳ 待人工 |
| 11 | **真实样本下的证据口径**——用用户自己的简历与真实 JD 检查：`safe` 的建议确实有已确认档案支撑、`jd_quote` 逐字成立、生成的定制简历没有编造内容；模型是否按技能规则标注风险 | AC-07-1 | 人工（真实简历样本不入库） | ⏳ 待人工 |

M3 未做、按计划顺延（P1，PRD §8）：PDF / DOCX 导出；打招呼话术 F-07-06；扫描件 OCR。模拟面试与 HR 沟通的入口已随 M5 / M4 加入。

**M4 验收表**（v0.12 + 2026-12-06 缺陷复核，2026-12-06）。「自动化」= 上方 v0.12 与缺陷复核记录的实际执行结果（全部只连进程内 mock）；标「待人工」的四行需要真实的 ChromeDriver、真实登录态或真实平台，尚未执行，结论回写本表与附录 D。

| # | 验收项 | PRD | 证据 | 结果 |
|---|---|---|---|---|
| 1 | 传输层与安全基件：MQTT / Protobuf 报文与 BossKit 逐字节一致；wss 握手不依赖子协议回显；只有「下行非零业务码且不含消息负载」判 `rejected`，其余未知一律 `unverified`；错误文本不含凭据；外发校验与脱敏（见上）；节流（间隔 / 每日上限 / 换微信不占 / 跨日 / 精确退还）；熔断 trip / reset / 重读 | F-10-03 · F-10-05 · F-10-06 · F-10-10 | `zhipin::{protocol, ws, mqtt, mask, throttle, breaker, history}` 单测 30 项 · `tests/mqtt_transport.rs`（8）· `tests/mqtt_spike.rs`（不联网 4 项） | ✅ 自动化 |
| 2 | 会话读取与同步：`get_conversation` 默认只读本地；`refresh` 经 HTTPS 拉好友列表与历史、脱敏后落库、按 `text_sha256` + 时间认领本地外发行；无 Cookie 桶 → `COOKIE_NOT_READY` 且零请求；交换卡片为占位符；`boss_remote_id` 不出现在响应与 Debug 输出 | F-10-01 · F-10-09 · AC-10-25 | `tests/conversations.rs`（7）· `tests/mcp_messaging.rs`（2）· `repos/conversations` 单测（2） | ✅ 自动化 |
| 3 | 预览 → 确认 → 执行链路（REST 与 MCP 同一实现）：未批准零平台 I/O；票据绑定方向 + 岗位 + 动作 + 规范化参数（含通道与文本全文）+ 权威 `origin`，跨 UI / Agent 来源执行拒绝且不消费；拒绝 / 取代 / 关闭岗位后的票据失效；多岗位逐个重新确认；执行器串行（409 `WRITE_IN_PROGRESS` 时票据保持 approved）；目录 28 = 14 读 + 14 写 | F-10-02 · F-10-04 · F-10-06 · AC-10-1 · AC-10-16 · AC-10-17 · AC-10-18 · AC-10-23 | `tests/messaging_preview.rs`（4）· `tests/ticket_rules.rs`（6）· `tests/mcp_messaging.rs`（2）· `tests/executor_contention.rs`（1）· `tests/mcp_tools.rs`（目录）· `mcp::confirm` 单测（`consume_ui`） | ✅ 自动化 |
| 4 | MQTT 通道招呼与消息：CONNECT → CONNACK → 尝试点 → PUBLISH → PUBACK → 好友列表 / 历史核验；已是好友 / 截断列表未找到按未知释放 / 缺 HR 平台标识 / 建连失败 / PUBACK 未知 / 下行拒绝码 / 核验失败各分支；5 分钟同文 `already_sent` | F-10-02 · F-10-03 · F-10-05 | `tests/greeting_mqtt.rs`（6）· `tests/message_mqtt.rs`（9；M6 阶段 B 新增 1 项「发送并核验成功后标记已读」，现为 10） | ✅ 自动化 · 真实平台握手待人工（#12） |
| 5 | 页面通道招呼 / 消息 / 换微信：WebDriver 客户端只连回环、新会话只带 `debuggerAddress`；点前失败零点击、节流键不动；按钮已「继续沟通」不点；面板 / 会话项未对齐不点；验证页按矩阵熔断；会话失联只在点前重建一次；点击目标必须可见、在视口内、未遮挡且字段与坐标有效，聊天 / 发送按钮按精确文案与唯一标记定位；换微信只以可靠区域内的结构化交换卡片数增加为核验、普通文本不计；按钮不可用 `ACTION_DISABLED`；页面身份不一致在点击前停下 | F-10-02 · F-10-03 · F-10-07 · F-10-11 · AC-10-6 · AC-10-7 · AC-10-9 · AC-10-10 · AC-10-20 · AC-10-22 · AC-10-24 | `browser::{webdriver, driver, page, scripts, greet, message, wechat}` 单测 · `tests/greeting_page.rs`（8）· `tests/message_page.rs`（5）· `tests/wechat_page.rs`（12）· `tests/identity_mismatch.rs`（5） | ✅ 自动化 · 真实页面待人工（#10–#12） |
| 6 | 节流、对账、待核对、熔断、健康与环境：间隔与每日上限按账号跨方向共享；启动对账释放 `reserved`、把 `attempted` 转待核对；补录 `verified` / `not_sent`；熔断跨重启保持、只有 reset 端点解除并审计；五个尝试点 × 七类故障；health 的 `chromedriver` / `breaker` 与 `GET /api/env` 的 chromedriver 报告 | F-10-06 · F-10-10 · AC-09-5 · AC-10-4 · AC-10-8 · AC-10-12 ~ AC-10-15 · AC-10-19 · AC-10-21 | `tests/throttle_rules.rs`（1）· `tests/fault_matrix.rs`（3）· `tests/messaging_reconcile.rs`（1）· `tests/attempts_rest.rs`（6）· `tests/breaker_reset.rs`（1）· `tests/health.rs`（3）· `env_detect` 单测 | ✅ 自动化 |
| 7 | `hr-communication` 技能随包：读岗位与会话 → 无会话先 `send_greeting` → 起草 ≤ 200 字单条单问、展示全文 → `send_message` → 如实回传核验状态 → 用户要求时 `exchange_wechat`；多岗位逐个重新预览；声明的工具名全部在目录中 | F-10-04 | `tests/skills.rs`（1）· `pi_smoke` 实机（28 个工具 + 四个技能被真实 Pi 识别） | ✅ 自动化 · 模型是否照做待人工（#12） |
| 8 | 只读探针与「在浏览器中查看」：探针只点岗位卡片、不点任何平台写按钮、报告不含 Cookie 与消息文本、路由只在 dev 构建注册；聚焦只调用 `Target.getTargets` / `createTarget` / `activateTarget`，同方向页面写进行中不新开标签 | F-10-11 | `tests/page_probe.rs`（10）· `tests/browser_focus.rs`（7）· `browser::{probe, focus}` 单测 | ✅ 自动化 · 实机探针待人工（#11） |
| 9 | Web：岗位抽屉「与 HR 沟通」小节（对话视图、刷新、发送默认招呼、换微信、让 Agent 起草）；平台写确认卡片（全文可编辑、目标 / 通道 / 真实发送提示、编辑并重新预览、核验状态、`unverified` 黄色提示、在浏览器中查看）；顶部「正在执行」横幅与熔断横幅；设置页熔断面板、待核对列表、环境行 ChromeDriver、开发期探针面板 | F-10-08 · AC-10-5 · AC-10-21 | Vitest 19 个文件 178 项（M4 新增 `messaging/write` · `dev/probe`，扩充 `hooks/useTaskStream` · `hooks/useAgentStream` · `agent/toolSummary` · `i18n/locales`）· typecheck · build | ✅ 自动化（无组件交互测试框架，页面交互待人工走查 #12） |
| 10 | **ChromeDriver 实机**：安装与本机 Chrome 大版本一致的 `chromedriver.exe`（当前机器 Chrome `158.0.8127.88`，`<HOME>/driver` 与 PATH 均没有）后，`GET /api/env` 的 `chromedriver` 不再标红、`GET /api/health` 的 `chromedriver` 为真实进程状态；应用退出后自有的 chromedriver 不残留，接管的外部实例不被结束 | F-09-01 · F-10-11 · AC-10-7 | 人工 | ⏳ 待人工 |
| 11 | **只读探针实机**：真实登录态下依次运行 greet / message / exchange 三个流程并回传 JSON；据此把附录 D 的 ✱ 选择器与「交换卡片」的标记固化为实测结论。探针不点「立即沟通 / 发送 / 换微信」 | F-10-11 | 人工（设置 →「页面探针（开发期）」） | ⏳ 待人工 |
| 12 | **真实链路**：岗位抽屉「发送默认招呼」（页面通道，可见浏览器真实点击）→ 核验 →「让 Agent 起草」→ 卡片里编辑 → 发送（默认 MQTT 通道）→ 核验 → 刷新对话看到回复 →「换微信」→ 交换卡片出现；全程逐条批准，Agent 不自行追加；窗口是否升到 Electron 之前取决于 Windows 前台规则 | F-10-02 ~ F-10-08 · AC-10-5 · AC-10-6 · AC-10-20 | 人工 | ⏳ 待人工 |
| 13 | **故障演练**：采集进行中点招呼预览 → 409 且无票据；执行中断网 → `unverified` 进「待核对」→ 分别补录「已发送 / 未发送」；尝试点之后结束 Rust 进程 → 重启 → 待核对且预占保留 → 补录「未发送」后可再次发送；制造一次熔断 → 重启仍 open → 设置中解除 → 审计出现 `breaker.reset` | F-10-06 · F-10-10 · AC-10-11 · AC-10-12 · AC-10-14 · AC-10-21 | 人工 | ⏳ 待人工 |

M4 未做、按计划顺延：自定义招呼话术（F-07-06，P1）；Selenium Manager 自动下载 ChromeDriver（P1）——当前需手动放置与 Chrome 大版本一致的 `chromedriver.exe` 或设置 `chromedriver.path`；完整设置 UI（F-09-08，随 M6）——M4 只提供熔断面板、待核对列表、ChromeDriver 环境行与开发期探针面板，节流与 ChromeDriver 的设置键目前只经 REST `PUT /api/settings` 写入。

**M5 验收表**（v0.13，2026-12-06）。「自动化」= 上方 v0.13 记录的完整执行结果（全部只连 mock Pi 与 rmcp 客户端，不碰真实模型）；标「待人工」的三行需要真实模型或界面操作，尚未执行，结论回写本表。

| # | 验收项 | PRD | 证据 | 结果 |
|---|---|---|---|---|
| 1 | **里程碑退出标准**：经 `/mcp` 两段确认创建 8 题技术面 → mock Pi 回放 8 题问答（含一次提示、一次追问）→ 两段确认提交报告；`asked == 8`、25 行消息顺序正确、总分由 Rust 计算、Markdown 含 8 段点评并落在 `<工作区>/interviews/`、`report_path` 相对 `<HOME>`；完成后同一会话可以再开一场 | PRD §8 · F-08-02 ~ F-08-05 · AC-08-1 | `tests/interviews.rs::eight_question_technical_interview_yields_report` | ✅ 自动化 · 真实模型端到端待人工（#12） |
| 2 | 创建：预览只签发 pending 票据、不落库，`params` 不含 `outline`；未批准 / 改参重放 409；批准后同参重放 → `active`、`started_at`、绑定 **consume 时**的 Pi 会话；同一会话重复创建在预览与 consume 各查一次 `INTERVIEW_ACTIVE`（票据一次性消费、不落库、不写创建审计）；绑定在别的 Pi 会话上的 active 面试不挡当前会话；预览警告（该岗位已有 N 场已完成的面试、`based_on_resume = false`）与同键取代 | F-08-02 · AC-08-7 | 同上 · `tests/interviews.rs::duplicate_active_interview_rejected_before_and_at_consume` · `create_interview_binds_the_session_current_at_consume` · `create_binds_session_and_finish_validates_report_then_writes_markdown` · `interviews::plan` 单测 | ✅ 自动化 |
| 3 | 捕获：只写 `(project_id, pi_session_id)` 匹配的 active 面试（同方向别的会话、别的方向里同一个会话 id 都不写）；多段回合（点评 + 追问、题目 + 追问）逐段落库；题号只前进不后退（标记写回「第1题」时取库内题号 + 1）；无标记消息记为题号 0 或当前题的总评；首题之前的用户消息不记；回答末尾的岗位引用行剥离；空白回复与 `[BossAgent …]` 系统类消息不记；每次写入发一条 `interview.update`；完成后停止捕获 | F-08-03 · F-08-04 · AC-08-1 | `tests/interviews.rs::turns_are_recorded_only_for_the_active_interview_of_the_current_session` · `interviews::capture` 单测 4 · `agent::events` 单测 2 | ✅ 自动化 · 模型是否守标记协议待人工（#12） |
| 4 | 自动中止：新建会话（`session_new`）、切到别的会话（`session_switch`）、删除残留 active 面试的非当前会话（`session_delete`）、切换方向（`project_switch`）→ `aborted`、问答保留、不出报告、审计带原因；切到当前会话本身无事发生；中止后旧会话 / 新方向上的对话不再写入，别的方向里绑定同一 Pi 会话 id 的面试不受影响 | F-08-04 · AC-08-8 | `tests/interviews.rs::leaving_a_session_aborts_its_interview_and_stops_capture` · `deleting_a_stale_session_aborts_its_leftover_interview` · `switching_project_aborts_active_interviews_and_never_writes_across_projects` | ✅ 自动化 · 界面上面试中切换待人工（#14） |
| 5 | 中断恢复的基础（P1）：Pi 崩溃 → 面试保持 `active`、没有中止审计；重启回到同一会话后题号接着往下编 | F-08-07 | `tests/interviews.rs::pi_crash_keeps_the_interview_active_and_capture_resumes_after_restart` | ✅ 自动化；恢复界面随 M6 阶段 B 交付（§5.4） |
| 6 | 快捷动作：`hint` / `skip` 各写一行 `role = system`（`hint_count` / `skip_count` 只数这两类行，面试官随后的【提示】不重复计数）；`next` 不写行、直接下一题、不增加 skip 计数；`finish` 只发提示词、面试保持 `active`；非 active / 绑定别的会话 / 未出题 → 409 `ACTION_DISABLED`；`kind` 不合法 400；Agent 正在输出 → 409 `WRITE_IN_PROGRESS` 且系统行被撤回；审计只记成功的动作 | F-08-03 · AC-08-5 · AC-08-8 | `tests/interviews.rs::quick_actions_prompt_the_interviewer_and_record_system_rows` | ✅ 自动化 · 横幅按钮走查待人工（#13） |
| 7 | 报告校验与完成：未批准重放 409、面试保持 `active`、不写文件；用户拒绝 → 410 且原因随错误返回；新报告获批后才 `completed`（AC-08-4）。非法报告在预览即拒绝、不出票：`not_applicable` 缺原因、维度与方案不一致、逐题点评少一题 / 多一题、`jd_quote` 不在岗位 JD（AC-08-3）、`answer` 证据不在回答原文（422 `EVIDENCE_MISSING`，带题号）、`profile` 证据不在本方向（422 `EVIDENCE_CROSS_PROJECT`）或尚未确认（422 `EVIDENCE_NOT_CONFIRMED`，带档案项 id）；预览到重放之间又问了题 → consume 时 409 `REV_CONFLICT{asked_changed}`；批准后、重放前用户放弃 → `ACTION_DISABLED` 且不写报告 | F-08-05 · AC-08-2 ~ AC-08-4 | `tests/interviews.rs::finish_without_approval_keeps_active_until_a_new_ticket_is_approved` · `finish_preview_rejects_reports_that_break_the_rules_and_issues_no_ticket` · `profile_evidence_is_checked_against_the_confirmed_items_of_the_project` · `aborting_the_interview_invalidates_an_approved_report_ticket` · `create_binds_session_and_finish_validates_report_then_writes_markdown` · `interviews::plan` / `interviews::report` 单测 | ✅ 自动化 |
| 8 | REST 只读与放弃：列表（最新在前、状态 / 岗位筛选、他方向为空、摘要不带方案 / 报告 / 消息）、详情（与领域函数一致、不出 `outline`、未完成 `report = null`）、Agent 视图只多一个 `outline`、他方向 / 不存在 404、参数错误 400；放弃进行中的 → `aborted` + `ended_at` + 事件 + 审计，非 active → 409 `ACTION_DISABLED`；岗位 `related.interviews`（REST 详情、`/related` 与 MCP `get_job` 同一份数据）；报告写盘失败时面试仍是 `active`、不残留临时文件 | F-08-06 | `tests/interviews.rs::rest_lists_details_aborts_and_relates_interviews` · `create_binds_session_and_finish_validates_report_then_writes_markdown` | ✅ 自动化 |
| 9 | 事件：`interview.update` 经 `/ws/agent` 推送（载荷是整份摘要），重连后由 `GET /api/agent/state?since=` 补偿 | F-08-03 · F-08-04 | `tests/interviews.rs::interview_update_reaches_the_agent_stream_and_replays_after_reconnect` | ✅ 自动化 |
| 10 | 转入简历建议：未完成 / 报告没有简历建议 → 400；Agent 不在该方向的会话上 → 503 `PI_UNAVAILABLE`；通过 → 一条带岗位引用行的提示词，建议表零行，审计 `interview.to_suggestions` | F-08-06 | `tests/interviews.rs::to_suggestions_dispatches_a_pinned_prompt_and_writes_no_draft` | ✅ 自动化 · 模型是否照做待人工（#12） |
| 11 | 作用域、目录与技能：他方向 token 调 `create_interview` / `get_interview` / `finish_interview` → 404（Pi 不在该方向 → 503，先于岗位查找）；Pi 换方向重启后两个方向的旧 token 一律 401；`mock-interview` 技能随包，`## 使用的工具` 与正文一致、`## 共用规则` 在最后；目录 32 = 16 读 + 16 写；真实 Pi 1.6.1 加载带相对导入 `.mjs` 的扩展并识别全部工具与五个技能 | F-08-02 · F-08-05 | `tests/interviews.rs::create_interview_binds_the_session_current_at_consume` · `tests/skills.rs` · `tests/mcp_tools.rs` · `tests/pi_smoke.rs --ignored` | ✅ 自动化 |
| 12 | **真实模型 8 题端到端**：岗位抽屉「模拟面试」（技术面 · auto · 8 题 · 基于简历）→ 发送预填提示词 → 确认方案 → 答完 8 题（中途试一次提示、下一题、跳过）→ 结束面试 → 确认报告；看模型是否守标记协议（一条一题、追问单独成条、提示不直接给答案）、是否先 `get_interview` 重读再出报告、证据引用是否逐字、转入简历建议后是否真的调 `save_resume_suggestions` | PRD §8 · F-08-01 ~ F-08-06 | 人工 | ⏳ 待人工 |
| 13 | **界面走查**：对话页面试横幅（岗位 · 模式 · 第 n/N 题 · 用时 · 四个动作，完成后出现「查看报告」）；面试页历史 / 筛选 / 详情、报告（总分、维度表、雷达图、逐题点评与证据标签、JD 缺口、建议）、放弃、重新面试、转入简历建议后跳到对话页 | F-08-01 · F-08-03 · F-08-06 | 人工（Vitest 只覆盖纯逻辑：`hooks/useInterview` · `interviews/{config,progress,report}` · `useAgentStream` / `toolSummary`） | 纯逻辑 ✅ · 界面走查待人工 |
| 14 | **面试中切换**：同一会话再发起 → `INTERVIEW_ACTIVE`；面试进行中切到别的方向再发消息 → 原面试已中止、问答不串写；面试中关掉应用再打开 → 面试仍是进行中，回到同一会话继续问答后题号接着编（M6：Pi 没有回到原会话时，对话页出现「另一场模拟面试还在进行」的恢复横幅，「回到面试」切回去后面试横幅照常出现；面试页该条目带「在别的会话中」） | AC-08-7 · AC-08-8 · F-08-07 | 人工 | ⏳ 待人工 |

M5 未做、按计划顺延：中断恢复界面（F-08-07 / AC-08-6，P1——重启不中止、回到同一会话即继续捕获已具备，M5 缺的是把用户带回原会话的界面；**已随 M6 阶段 B 交付**，§5.4）；`agent::extension_ui` 桥（随包扩展没有发起 `extension_ui_request` 的场景，ADR-030）；语音面试（F-08-08，P2）；会话未读数 `conversations.unread_count`（未随 M5 加入；**已随 M6 阶段 B 交付**，§10.2）。

**M6 阶段 A 验收表**（v0.15，2026-12-07；阶段 A 只涉及设置页与其只读 / 辅助接口，平台写、面试与简历流程的回归由既有自动化覆盖，本表不重复）：

| # | 验收项 | PRD | 证据 | 结果 |
|---|---|---|---|---|
| 1 | 设置页「沟通与浏览器」：最小发送间隔、每日新招呼上限、Chrome 调试端口、ChromeDriver 调试端口四个数字输入与 ChromeDriver 路径；越界值就地提示且「保存」禁用；合法值保存后 `GET /api/settings` 回读一致；注明「按 BOSS 账号共享，对所有方向生效」 | F-09-08 | `tests/workspace.rs::settings_get_put_and_validation` · Vitest `settings/settingInputs.test.ts` · 脚本走查（越界提示 / 保存禁用 / 经界面保存后 REST 回读） | ✅ 自动化 + 脚本走查 |
| 2 | 分方向登录状态表：说明各方向共用同一个 BOSS 账号，每个方向一行（状态 · Cookie 到期 · 建议刷新时间 · Chrome 实例）并带该方向的「登录」；当前方向取实时登录态，其余方向各自查询 | F-09-03 · AC-09-3 | Vitest `settings/loginRows.test.ts` · 脚本走查（REST 按方向查询 + 截图） | 纯逻辑 ✅ · 有登录态的实机走查待人工 |
| 3 | 审计日志查看器：方向 / 动作前缀 / 结果筛选，「加载更早」键集翻页直到没有更早，每条可展开 detail | F-09-06 | `tests/audit.rs::filters_and_pages_by_keyset` · `storage::repos::audit` 单测 · Vitest `settings/auditView.test.ts` · 脚本走查（REST 翻页与非法游标 + 截图） | ✅ 自动化 + 脚本走查 |
| 4 | 熔断面板：并列 `send` 与 `page_write`，显示开 / 闭、触发时间、原因与影响；解除前二次确认 | F-09-08 | Vitest `messaging/write.test.ts` · `tests/breaker_reset.rs` · 脚本走查截图（未熔断状态） | 纯逻辑 ✅ · 熔断触发后的界面走查待人工 |
| 5 | 数据目录与备份：显示数据根目录、数据库、方向工作区、日志、模型配置目录与随包资源目录；「打开数据目录」；备份提示 | F-09-05 | `tests/diagnostics.rs::workspace_paths_report_every_data_directory` · 脚本走查截图 | ✅ 自动化 + 脚本走查 |
| 6 | 诊断包：`GET /api/diagnostics` 返回可回读的 zip，白名单文件、逐行打码、不含 `agent/pi/` / 数据库 / 简历，审计只记文件名与字节数 | F-09-05 | `tests/diagnostics.rs`（3 项）· `diagnostics` / `zip_store` 单测 · 脚本走查（响应头与字节数） | ✅ 自动化 + 脚本走查 |
| 7 | 桌面端点「导出诊断包」弹出系统「另存为」对话框并落到用户选择的位置；非本应用来源的下载被取消 | F-09-05 | `node --test desktop/download-policy.test.mjs` | 策略纯逻辑 ✅ · 打包版的诊断包导出（响应头与字节数，经 REST）✅（M6 阶段 C）· 系统「另存为」对话框与落盘位置待人工 |
| 8 | 「从我的 Pi 配置导入」：预览列出凭据类型、打码 Key 与不可导入原因；勾选导入后只写自管 `models.json`，已存在的按选择覆盖或跳过；从不写 `auth.json` 与源目录 | F-09-02 · AC-09-4 | `tests/pi_import.rs`（3 项）· `agent::config_import` 单测 · Vitest `settings/piImport.test.ts` · 脚本走查（临时假配置：预览 → 导入 → 全部跳过 → 拒绝 OAuth → 空选择；对话框经界面完成一次覆盖导入；响应里没有明文 Key） | ✅ 自动化 + 脚本走查 |
| 9 | **真实配置导入**：用本机真实的 `~/.pi/agent` 导入一次，确认 Pi 实际写出的 `models.json` / `auth.json` 形态与凭据分类一致，导入后真实模型可用 | F-09-02 · AC-09-4 | 人工（自动化与走查只用临时目录，不读真实配置） | ⏳ 待人工 |

**M6 阶段 B 验收表**（v0.16，2026-12-08；界面核对以合成数据由脚本走查完成，全程不连真实模型与真实账号）：

| # | 验收项 | PRD | 证据 | 结果 |
|---|---|---|---|---|
| 1 | 确认卡片：一句本地化摘要 → 目标行 → 关键字段 → 逐项列表，其余参数折叠；岗位可点击回到抽屉；批准后显示「已批准，等待 Agent 执行…」；过期与用户拒绝各有说明；不在对话页时导航「对话」显示待确认数量 | F-04-03 · AC-04-8 | `mcp::preview_contract` 单测（含 `web_card_lists_the_same_actions`）· Vitest `chat/confirmationPreview.test.ts` · 脚本走查（7 张卡片 + 导航徽标 + 岗位行可点） | ✅ 自动化 + 脚本走查 · 真实模型产出的预览待人工 |
| 2 | 重试折叠与失败横幅：自动重试中显示进度，连续出错只留一条可见错误（或一条带「已自动重试 N 次」的回复）；结束后仍失败 → 按原因分类的横幅 +「重新发送上一条」「检查模型配置」；实时与重载的可见错误条目数一致 | F-04-07 · F-04-11 · AC-04-8 | Vitest `chat/{retryFolding,connectionBanner}.test.ts` · `hooks/useAgentStream.test.ts` · 脚本走查（真实 Pi 自动重试 3 次：实时 1 条 + 重试一行；重载后 2 次失败 2 条、横幅相同） | ✅ 自动化 + 脚本走查 · 真实模型的失败形态待人工 |
| 3 | 面试中断恢复界面：面试绑定在别的 Pi 会话上时对话页出现恢复横幅，「回到面试」只切会话，「放弃这场面试」中止；面试页标「在别的会话中」并给出「回到面试」；所在会话已删除时只能放弃 | F-08-07 · AC-08-6 | Vitest `interviews/resume.test.ts` · 脚本走查（合成绑定在别的会话上的进行中面试：横幅、两个按钮、面试页标签与按钮，都只看不点） | ✅ 自动化 + 脚本走查 · 真实模型下重启 Pi 后「回到面试」的端到端待人工（M5 表 #14） |
| 4 | 会话未读数：同步后对方的新消息计未读，岗位列表行与抽屉显示「HR 新消息 ×N」，界面读到详情 / 本人发送成功后清零，Agent 经 MCP 读取不推进 | F-06-02 · F-10-01 | `tests/conversations.rs::unread_counts_new_hr_messages_until_only_a_rest_read_clears_them` · `tests/message_mqtt.rs::a_verified_message_marks_the_conversation_read` · `storage::repos::conversations` 单测 · Vitest `conversations/unread.test.ts` · 脚本走查（合成未读 ×2 → 徽标 → 清零） | ✅ 自动化 + 脚本走查 · 真实 HR 消息到达后的徽标待人工 |
| 5 | 首启引导清单：创建方向 → 选择模型 → 登录 BOSS → 上传简历，ChromeDriver 可选且不计入；「去处理」直达；必做步骤完成后自动隐藏；「不再提示」按方向记住 | §2.4 · F-09-01 · AC-09-6 | Vitest `onboarding/steps.test.ts` · 脚本走查（还差 3 步 → 去设置页 / 去登录 / 去上传 → 不再提示 → 配好模型后还差 2 步） | ✅ 自动化 + 脚本走查（全部完成后的自动隐藏只有纯逻辑覆盖） |
| 6 | 工具与技能不变：MCP 目录仍为 32 = 16 读 + 16 写，五个技能的「使用的工具」不变 | §8 | `tests/mcp_tools.rs` · `tests/skills.rs` | ✅ 自动化 |

**M6 阶段 C 验收表**（2026-12-08；自动化与脚本走查在本开发机执行，人工项待用户完成）：

| # | 验收项 | PRD | 证据 | 结果 |
|---|---|---|---|---|
| 1 | 随包采集 sidecar：安装目录里的 `worker.exe` 不依赖本机 Python 即可启动并应答协议；后端优先用它，源码 `worker.py` 仅作开发期与回退 | F-09-01 · §6.7 | `build:sidecar` 对产物的 `--self-test` / `--import-check` / `ping` 冒烟 · `tests/sidecar_contract.rs` · `env_detect` 的定位次序单测 · 打包版后端冒烟（PATH 上没有 Python，`health.sidecar.running = true`） | ✅ 自动化 + 打包版后端冒烟 · 随包版的真实登录与采集待人工 |
| 2 | 随包模式的环境检测：设置页显示「采集 sidecar」，随包时 Python 行为「不需要」且不计入达标；缺失时标红并给出指引 | F-09-01 · AC-09-1 | `env_detect` 单测 · `tests/health.rs` · Vitest `settings/envRows.test.ts` · 打包版 `settings` 走查的环境表文字 | ✅ 自动化 + 脚本走查 |
| 3 | 应用图标：exe、安装包与 `worker.exe` 使用脚本生成的图标，生成物入库且字节确定 | §7 | `desktop/scripts/make-icon.test.mjs` · 打包后从 `BossAgent.exe`、安装包与 `worker.exe` 提取出的图标已核对 | ✅ 自动化 + 产物检查 · 打包版窗口与托盘图标的目检待人工 |
| 4 | 安装包与免安装目录可构建：`dist:dir` / `dist:win` 一步完成 sidecar、Web、后端与 electron-builder；主进程模块齐全，打包版能启动到健康页 | §6.7 | `dist:dir` / `dist:win` 构建日志 · `node --test desktop/asar-files.test.mjs` · `app.asar` 清单 · 打包版两种脚本走查（`errors` 为空、`health_tools = 32`） | ✅ 自动化 + 脚本走查 · 干净机器安装待人工 |
| 5 | 退出：关闭应用后后端自行有序退出（先停 Pi 再等排空），Pi 在线时不再依赖 `taskkill` | §6.8 | `tests/shutdown.rs`（6 项，含 2 项退出次序回归）· 打包版后端收到关闭请求后 0.37 s 退出（Pi 挂着 `/mcp`、两条 WebSocket 在线） | ✅ 自动化 + 打包版后端冒烟 |
| 6 | 工具与技能不变：MCP 目录仍为 32 = 16 读 + 16 写，五个技能不变；最终冒烟断言 32 | §8 | `tests/mcp_tools.rs` · `tests/skills.rs` · `cargo test --test pi_smoke -- --ignored`（真实 Pi 1.6.1）· 打包版 `health_tools = 32` | ✅ 自动化 |

### 14.3 集成测试

| 场景 | 步骤 | 断言 |
|---|---|---|
| 锁冲突 | 采集任务运行中调用 `send_greeting(execute)` | 409 `BROWSER_BUSY`；mock ChromeDriver 调用计数 = 0（AC-10-11） |
| 全部锁入口非阻塞 | 持锁时分别请求登录、采集、页面写预览 / 执行 | 均立即 409；无等待队列；预览无可执行票据；执行无平台 I/O（AC-02-5）。登录 / 采集两个入口 M1 已覆盖：`tests/browser_lock.rs` · `tests/task_login.rs`；页面写两个入口随 M4 |
| 登录租约与长轮询（M1 已覆盖；时限经 `TaskLimits` 注入缩短） | 假 sidecar 登录运行中持续等待；再分别完成 / 取消 / 超时 | 存活时续租不提前释放；终结后锁同步释放；超时 `failed(LOGIN_TIMEOUT)` 并发 stop（`tests/task_login.rs`）；扫码后自动识别、无需"已登录"按钮（探针间隔 3 s 在 sidecar 内，真实时序待人工）（AC-02-11） |
| 应用内扫码登录（fake sidecar + BOSS mock） | 启动后尚未提交 Cookie；分别提交跨方向 / 坏域 / 缺 `wt2` / 失效候选，再重试有效 Cookie；成功后重复提交；等待期间停止或超时；最终账号网络复核分别被人为延迟后停止或拖到总截止；持住 SQLite 连接后在本地提交期间取消 | 提交前无 sidecar 浏览器命令；非法 / 失效候选不终结任务且可重试；有效命令含 `headless:true` 与白名单元数据，再导出后复用统一账号绑定；重复提交拒绝；任务参数 / 日志 / 审计 / 响应不含 Cookie 值；取消与超时释放槽位和锁且不重启健康 sidecar；最终网络复核响应停止并共享绝对截止，已开始的本地提交完整落库后报告 `done`（`tests/task_login.rs` 7 项，AC-02-9 / 11；真实扫码、临时实例关闭与复用保留待人工） |
| CDP 端口冲突 | 外部进程占用 9333 时发起登录 / 采集；另一方向的已登记实例占用时发起 | 外部 → 409 `CDP_PORT_IN_USE` 且不下发；已登记 → 先 `Browser.close` 再下发（AC-02-12）。M1：`tests/cdp_preflight.rs` 15 项用假 `/json/version` 与注入的 fake 关闭器覆盖全部分支、`tests/task_login.rs` 覆盖任务入口；真实 Chrome 下的两分支待人工 |
| 熔断持久化与分 scope | 触发 send → 重启 → 查 health / WS → reset(send) | send 仍为 open，page_write 不受影响；reason / tripped_at 不串 scope；reset 写审计（AC-10-12） |
| 熔断矩阵 | 对每种动作 · 通道分别注入验证页（尝试点前 / 后）、MQTT 下行非零业务码（测试用 37）、`unverified`、`/web/user`、页面身份不一致 | 触发的 scope 与 §11.6 矩阵逐项一致；`unverified` 与 `/web/user` 不熔断；MQTT 通道不涉及页面，永远不因验证页熔断 |
| 节流 | A 方向 execute 后立即在 B 方向 execute；分别覆盖 greeting → message 与 message → greeting | 第二次 `THROTTLED`（全账号、跨动作合并，AC-10-4）；message 不占每日招呼额度，换微信既不占每日额度也不改变该间隔 |
| 每日上限 | 10 次已尝试招呼（含 unknown）后第 11 次 | `DAILY_LIMIT`；已尝试数不因 unknown / 崩溃回减 |
| 确认状态 | Agent pending 重放；UI approve 后重放；reject 后再重放；consumed 重放 | 依次拒绝 / 成功 / 410 / 410；未批准与拒绝时 DB 和平台无变化（AC-04-2、AC-10-1） |
| 票据取代 | approve 后用户编辑文本 / 改通道，再以旧票据 + 旧参数重放；以旧票据 + 新参数重放；以 A 方向票据在 B 方向重放 | 旧票据 `rejected(superseded)` → 410；参数不符 → 409 `CONFIRMATION_MISMATCH`；跨方向 → 409 `CONFIRMATION_MISMATCH`；审计含 `superseded`（AC-10-17） |
| 执行器争用 | 持锁的页面写运行中（mock 阻塞）发起 MQTT 消息 execute | 等待至互斥量释放后执行；超过 MCP timeout → 409 `WRITE_IN_PROGRESS`，票据仍为 approved 可重试 |
| 尝试点前失败 | 锁 / 页面准备 / CONNECT 在 PUBLISH 前失败；already_* | attempt=`released`；间隔和招呼额度不占用；无自动重试 |
| 尝试点后崩溃 | 在 attempted 落库后 kill Rust，模拟点击 / PUBLISH 结果未知并重启 | 转 `needs_manual_review`；保留该动作适用的预占；无自动重发 / 通道切换；关联 `chat_messages.pending` 置 `unverified` |
| 核验结果映射 | 分别返回 verified / rejected / unverified（含换微信）；尝试点后历史拉取返回 401 / 429 | verified / rejected → `completed + result`；unverified → `needs_manual_review + result=unverified`；历史拉取失败 → `unverified` 而非 `rejected`、不熔断（AC-10-5、AC-10-6） |
| 人工核对 | 对 `needs_manual_review` 的 attempt 分别 `resolve(verified)` / `resolve(not_sent)` | `verified` → `completed + 实际结果`；`not_sent` → `completed + not_sent` 并释放预占；列表移除；审计记录（AC-09-5、AC-10-21） |
| `already_sent` 窗口 | 发送一条消息并核验后把发送间隔拨回 100 s 前（间隔已过、仍在 5 分钟窗口内）再次预览同文本；再预览不同文本；另：窗口内有一条补录为 `not_sent` / 平台 `rejected` 的同文行 | 同文本：预览直接返回 `requires_confirmation = false` 与 `outcome.status = already_sent`（`attempt = null`，附警告），不发票据、不开尝试行，原外发行标 `already_sent` 而不是再插一行；不同文本照常发票据。`not_sent` / `rejected` 的行不算发送过、执行路径在 T1 之前做同一判定——均已实现，未单独自动化（`tests/message_mqtt.rs::the_same_text_within_five_minutes_is_already_sent_without_a_new_attempt`，AC-10-19） |
| `already_greeted` 建会话 | mock `getGeekFriendList` 含该岗位但本地无 `conversations` 行，再 `send_message` | 招呼返回 `already_greeted` 并 upsert 会话行；随后 `send_message` 预览通过（AC-10-3） |
| 页面身份探针 | mock 页面 `getUserInfo` 返回另一账号；另：探针请求本身超时 | 前者 `BOSS_ACCOUNT_MISMATCH`、mock ChromeDriver 点击计数 = 0、attempt `released`、主 scope 熔断且重置前所有方向的平台写预览均被拒（AC-10-22）；后者本地错误、不熔断 |
| 预检身份不一致 | mock 权威 `getUserInfo` 返回另一账号后调用 `send_greeting` 预览 | `BOSS_ACCOUNT_MISMATCH`、不创建票据、`send` 熔断；无 attempt 行 |
| 招呼通道 | `channel=page` 与 `channel=mqtt` 各走一遍；以 page 批准的票据用 mqtt 重放 | page 记录 `greeting_click`、mqtt 记录 `greeting_publish`；跨通道重放 409 `CONFIRMATION_MISMATCH`（AC-10-18） |
| 页面消息通道 | `send_message(channel=page)` 走 WebDriver 输入 + 点击 | 记录 `message_send_click`；与 mqtt 共用节流 / 熔断 / 确认 |
| reserved 崩溃 | reserved 落库后、尝试点前 kill Rust 并重启 | 转 `released`；不占额度，可由用户重新预览 |
| closed 岗位 | preview 后把 live_status 改为 closed，再 execute | preview / execute 均拒绝 `JOB_CLOSED`；历史读取仍可用 |
| Cookie 与账号 | A 桶空但 B 桶有 Cookie；B 登录另一 BOSS 账号 | A 返回 `COOKIE_NOT_READY` 且不回退 / 不熔断；B `BOSS_ACCOUNT_MISMATCH`，不换绑、不发送 |
| 换微信三分支 | mock `read_exchange_state` 分别返回 cards>0、按钮 disabled、点击后 cards 增加 | `already_exchanged` / `ACTION_DISABLED · released` / `exchange_verified`；三分支均 upsert `wechat_exchange_state`；第二次点击计数 = 1 |
| 会话同步 | `get_conversation` 默认；`refresh:true`；无 Cookie 桶时 `refresh:true` | 默认不发起网络；`refresh` 经 HTTPS 并 upsert；无桶 → `COOKIE_NOT_READY` |
| 任务全局事件 | A 采集时切到 B；断开 `/ws/tasks` 后重连 | B 仍收到 A 进度；全局 seq 补偿 + current / history 校准，不与 Agent seq 混用；`breaker.tripped` 只出现在 `/ws/tasks`。`/ws/tasks` 的快照首帧、有序增量、重连补偿与 `Lagged` 重同步 M1 已覆盖（`tests/tasks_ws.rs` 3 项、`tests/tasks_rest.rs` 3 项）；`breaker.tripped` 随 M4 |
| 孤儿任务 | DB 留 queued / running / stopping 后重启 | 全部 `failed(TASK_ORPHANED)`；不自动续跑；全局任务事件可见（`tests/tasks_rest.rs`，M1） |
| 面试生命周期与自动中止（M5） | 创建后出题 / 作答 / 提示 / 跳过；active 面试中新建或切换到别的 Pi 会话、删除残留 active 面试的会话、跨方向切换；Pi 崩溃后重启 | 创建即 active 并绑定当前 Pi 会话；问答逐条落库、每次写入发 `interview.update`；`aborted` 且问答保留、不出报告、审计带原因（`session_new` / `session_switch` / `session_delete` / `project_switch`）；崩溃与重启不中止，回到同一会话后题号接着编 |

**M4 场景的实现对照**（v0.12，2026-12-06）。上表 M4 各行均已实现，全部只连进程内 mock（「面试自动中止」一行已按 M5 的实现改写）：

| 场景 | 实现位置 | 与设计口径的差异 |
|---|---|---|
| 锁冲突 · 全部锁入口非阻塞 | `tests/message_page.rs::page_failures_before_the_attempt_point_release_without_typing_or_tripping` · `tests/task_collection.rs`（页面写持锁时登录 / 采集立即 409）· `tests/greeting_page.rs::unavailable_chromedriver_and_a_busy_browser_release_before_any_page_io` · `tests/wechat_page.rs::a_busy_browser_or_a_missing_conversation_never_attaches` | 预览 409 无票据；已批准票据执行 409 `BROWSER_BUSY{browser_busy}` 并落一条点前 `released` 尝试行（审计可见），不占额度 |
| 熔断持久化与分 scope · 熔断矩阵 | `tests/breaker_reset.rs` · `tests/greeting_page.rs::a_verify_page_after_the_click_is_rejected_and_trips_both_scopes` · `tests/wechat_page.rs::page_guards_trip_only_the_scopes_the_matrix_names_for_exchange` / `a_verify_page_after_the_click_is_rejected_and_trips_only_page_write` · `tests/message_page.rs::a_verify_page_after_sending_is_rejected_and_trips_both_scopes` · `tests/message_mqtt.rs::a_downstream_rejection_code_completes_as_rejected_and_trips_the_send_breaker` · `tests/identity_mismatch.rs` | 见上表 |
| 节流 · 每日上限 | `tests/throttle_rules.rs` · `tests/greeting_mqtt.rs::greetings_share_the_daily_limit_while_messages_and_exchange_only_use_the_interval` · `tests/wechat_page.rs::exchange_without_throttle_keys_never_touches_the_send_interval` · `throttle` 单测 | `DAILY_LIMIT{count, limit}`；节流键在 T2 才写入，所以点前失败不需要回退 |
| 确认状态 · 票据取代 | `tests/mcp_messaging.rs` · `tests/messaging_preview.rs` · `tests/ticket_rules.rs` | 票据绑定「方向 + 岗位 + 动作 + 规范化参数（含通道与文本全文）」；编辑文本重新预览会取代旧票据（含已批准） |
| 执行器争用 | `tests/executor_contention.rs` | 第一次写持锁期间第二次写只等 200 ms → 409 `WRITE_IN_PROGRESS`，票据不消费、不开尝试行、平台零请求；第一次结束后同一张票据可执行。生产等待上限 110 s 小于 Pi 的 MCP 超时 |
| 尝试点前失败 · 点后崩溃 · reserved 崩溃 | `tests/fault_matrix.rs`（3）· `tests/messaging_reconcile.rs` · 各通道文件的「点前失败」用例 | 五个尝试点 × 七类故障逐项注入；对账把遗留的 `reserved` 转 `released`（名下消息行若有则 `not_sent`）、`attempted` 转待核对（名下 `pending` 消息行置 `unverified`） |
| 核验结果映射 · 人工核对 | `tests/greeting_mqtt.rs` · `tests/message_mqtt.rs` · `tests/wechat_page.rs::cards_that_never_appear_stay_unverified_until_the_user_resolves` · `tests/attempts_rest.rs` | 补录为已发送是用户的判断，服务端不再二次核验，只推进会话行、消息行并审计 |
| `already_sent` 窗口 · `already_greeted` 建会话 | `tests/message_mqtt.rs` · `tests/greeting_mqtt.rs::an_existing_friend_is_already_greeted_before_the_attempt_point` · `tests/greeting_page.rs::a_chat_button_that_already_reads_continue_chat_is_already_greeted_without_clicking_it` · `tests/conversations.rs` | 两者都在 T1 之前判定、不开尝试行；判定后的写接口直接返回 `already_*`，调用方随后 `get_conversation(refresh)` 即可读到会话 |
| 页面身份探针 · 预检身份不一致 | `tests/identity_mismatch.rs`（5） | 身份只在尝试点之前核对；点击之后没有身份核对 |
| 招呼通道 · 页面消息通道 | `tests/greeting_mqtt.rs` · `tests/greeting_page.rs` · `tests/message_mqtt.rs` · `tests/message_page.rs` · `tests/mcp_messaging.rs` | 页面消息的写脚本返回「没有发送」时按 `unverified` 处理（预占保留） |
| closed 岗位 · Cookie 与账号 | `tests/ticket_rules.rs::a_job_closed_after_approval_voids_the_ticket_and_its_history_stays_readable` · `tests/messaging_preview.rs::refusals_issue_no_ticket_and_leave_no_side_effects` · `tests/identity_mismatch.rs::a_project_without_its_own_login_state_never_borrows_another_projects_cookies` · `tests/conversations.rs::sync_without_a_cookie_bucket_is_cookie_not_ready_and_touches_nothing` | — |
| 换微信三分支 | `tests/wechat_page.rs`（12） | 按钮不可用：`ACTION_DISABLED`、尝试行 `released`、会话行 `wechat_exchange_state = failed` |
| 会话同步 | `tests/conversations.rs`（7）· `tests/mcp_messaging.rs` | 好友列表超过 5 页且未找到 → `CONVERSATION_NOT_FOUND`；`sync_all` 报告 `{synced, created, histories, failed, truncated}` |
| 任务全局事件 | `tests/tasks_ws.rs`（快照 `breaker` / `active_attempt`）· `tests/greeting_page.rs` / `tests/message_mqtt.rs` / `tests/attempts_rest.rs`（`attempt.update`）· `tests/messaging_preview.rs` / `tests/message_mqtt.rs`（`breaker.tripped` / `breaker.reset`，均在 `/ws/tasks`）· `tests/greeting_page.rs` / `tests/message_mqtt.rs` / `tests/mcp_messaging.rs`（`conversation.update` 在 `/ws/agent`） | 快照与增量里的 `active_attempt` 在没有进行中的写时为 `null` |
| Pi 崩溃恢复 | kill Pi → 重连 | `crashed` 5 s 内；`--session` 恢复；`get_messages` 可渲染（AC-04-5） |
| 方向切换 | 切换 A → B | 旧 Pi 退出、新 Pi 启动；MCP 调用只返回 B（AC-01-3） |
| 采集停止 | 运行中 `stop` | `stopped`；已入库 > 0（AC-02-3） |
| 去重 | 同岗位两次采集 | `first_seen_at` 不变，`last_seen_at` 更新（`tests/jobs_repo.rs` · `tests/task_collection.rs`，M1） |
| 登录任务（M1） | 假 sidecar 按 `login_state` / `cookies` / `done` 剧本运行，BOSS mock 应答 `getUserInfo`；逐例注入账号不一致、账号设置非法值 / DB 读取错误、无 Cookie、用户信息过期、各类 sidecar 错误码、停止无应答、sidecar 退出、三种资源争用、重启失败 | 首次登录绑定统一账号并持久化到期时间；账号一致不换绑；设置异常 fail-closed 且原值不变；不一致 → `BOSS_ACCOUNT_MISMATCH` + 作废登录态 + 丢桶 + 审计；sidecar 错误码原样落任务；`LOGIN_TIMEOUT` / `STOP_TIMEOUT` / `SIDECAR_EXITED`；409 / 503 且槽位、锁、实例逆序释放；重启后凭持久化到期时间派生登录态；日志与审计无 Cookie 值（`tests/task_login.rs` 14 项，AC-02-8 · AC-02-9 · AC-02-11） |
| 采集任务（M1） | 假 sidecar 按剧本发出 log / progress / jobs_batch / done；逐例注入停止无应答、协议错误 ≥ 100 行、`COOKIE_EXPIRED`、`VERIFY_PAGE`（含携带 partial 的 WorkerError）、6 小时上限、启动门禁、收尾账号不一致、`getUserInfo` 非过期失败 | 批次即时入库并发 `jobs.updated`；停止保留已入库、下次采集按库刷新既有岗位；停止留下的快照被入库；WorkerError 快照入库后仍 failed 且 stats 提供续采入口；工作区外的快照忽略并告警；失效 → failed + 登录态作废 + 再启动 409；验证页保留岗位 / 浏览器 / 登录态；`STOP_TIMEOUT` / `SIDECAR_PROTOCOL` / `TIMEOUT` 各自并发 stop 或重启 sidecar；门禁 400 / 409；收尾账号不一致 failed 但保留岗位；`getUserInfo` 其他失败不影响成功（`tests/task_collection.rs` 13 项，AC-02-3 · AC-02-5 · AC-02-8 · AC-09-3） |
| 断点续采（M1） | 写入快照后启动 `process_partial`：全部补全 / 被停止或仍待补 / 快照不存在 / 登录态失效 / 资源争用 / sidecar 报错 | 全部补全后快照被删；否则保留供下次续完；404 / 400 / 409；失败保留快照（`tests/process_partial.rs` 4 项，AC-02-7） |
| 岗位查询与 MCP 读工具（M1） | 同一入库样本集经 REST 与 MCP 各查一遍（全部筛选 / 排序 / 游标 / 详情 / 关联）；他方向与外部只读 token | 结果逐条一致；MCP `limit` ≤ 50；看详情清零 `is_new`；方向隔离（`tests/jobs_query.rs` 5 · `tests/mcp_jobs.rs` 4 · `tests/jobs_repo.rs` 1，AC-02-6 · AC-06-2） |
| MCP 写工具两阶段（M1） | `update_project_config` / `request_login` / `start_collection` 的预览 → approve → 重放 → consume；reject / supersede；槽位已占时重放；Pi 运行中改配置 | 预览与拒绝从不启动任务 / Chrome；批准后任务真的入队，`get_login_state` / `get_task_status` / `stop_collection` 如实跟随；`TASK_RUNNING` 时票据已消费；Pi 运行中配置推迟到下次启动（`tests/mcp_collection.rs` 12 项，AC-04-2） |
| BOSS HTTPS 读重试（M1） | mock 服务端依次返回 5xx / 429 / 超时后成功；`code≠0` 与风控码；超大响应；重定向 | 500 ms / 1 s / 2 s 退避且次数有界；风控码与 4xx 不重试；不跟随重定向；1 MiB 截断（`tests/zhipin_http.rs` 9 项，ADR-023） |
| 筛选项元数据（M1） | mock 三个公共 URL 成功 / 部分失败 / 全部失败 | `boss` / `partial` / `fallback` 三种来源都返回 200，前两者才写缓存（`tests/filters_meta.rs` 2 项，F-02-10） |
| 删除方向 | 正常删除；分别预占活动 `TaskSlot`、持 `PageWrite` 浏览器锁后删除 | 正常删除后 DB 记录与 `p_<id>` 目录不存在，路径越界返回 400；活动任务 → `TASK_RUNNING`、页面写 → `BROWSER_BUSY`，两种失败时 DB 与目录均保留；守卫释放后可删除（`tests/workspace.rs` 6 项，AC-01-2） |
| 退出前任务收尾（v0.8） | 活动假任务上运行 `stop_for_shutdown`；另让假任务拒绝收尾并注入零停止期限 | 先收到 cancel，未收尾时 helper 不返回；落终态并释放槽位后成功；不收尾时有界超时返回 false，不无限等待（`tests/shutdown.rs` 4 项；队列 reservation 覆盖另有 lib 单测） |
| sidecar 订阅溢出（v0.8） | 容量 2 的 broadcast 预发 4 条日志，再调用真实 `drain_events` | 确定丢失 2 条并返回 `SIDECAR_EVENT_LOST`，不得静默继续；登录 / 采集重启分支由同一错误码纳入。此项为 lib 确定性单测，尚无完整 fake-sidecar 洪水集成场景 |
| Web 任务流（v0.8） | 对纯逻辑注入 lagged 快照、普通 / REST 快照、新连接低 seq、分页游标不前进与连接失效 | lagged 从旧水位补偿；普通路径单调；只有首快照允许重置；游标必须前进且分页至 EOF；代际失效中止（`useTaskStream.test.ts`，Vitest 总 47 项） |
| 简历上传与档案项（M2） | 同一方向先传 md 再传第二个版本；逐个发送格式不支持 / 超限 / 损坏 / 缺字段 / 非 multipart 的请求；用他方向 token 读取；手动新增后走编辑 / 确认 / 拒绝 / 恢复 / 合并 / 拆分，并混入非法类型 / 空标题 / 非法熟练度 / 非对象详情 / REST 不接受的简历来源 / 含联系方式（手机 / 邮箱 / 微信）/ 跨方向 id | 版本 1 → 2、列表降序、详情与提取文本一致、原件与文本落在 `<工作区>/resume/`；错误信封的 `code` 与 `details.{field, reason}` 如 §9.2；他方向一律 404；审计含 `resume.upload` 与 `profile.item.*`；`/ws/agent` 收到 `profile.updated` 且 `counts` 随之变化（`tests/resumes.rs` 2 项 · `tests/profile.rs` 1 项，AC-03-3 · F-03-05 · F-03-06） |
| 候选状态与评估（M2） | 加入 → 逐级推进到终态 → 移出 → 再次加入；非法迁移 / 未知状态 / 终态新建；备注省略 / 清空 / 超长；按状态筛选并翻页；MCP 侧走完 `set_candidate_status` 与 `save_job_assessments` 的两阶段闭环，含同岗位票据取代、不同岗位并存、非法迁移、引用未确认档案、整批被拒 | 状态机违规 → 400 `VALIDATION`；详情 `related.candidate` 与列表 `{items, next_cursor, total}` 一致；总线 `jobs.updated{reason:"candidate"}`；审计 `candidate.set / remove`；两阶段各分支的错误码同 M1 写工具；评估随 `get_job` 与 `GET /api/jobs/:id` 带出，列表与详情的粗评分不变；审计 `agent.assessment.save` 只记岗位 id、条数、被拒下标与模型名，不含评估正文（`tests/candidates.rs` 1 项 · `tests/mcp_candidates.rs` 3 项，AC-05-1 ~ AC-05-3） |
| 档案重评（M2） | 入库 6 条岗位（无画像基线）→ 只建待确认项后冲刷调度器 → 去抖窗口内连续确认 4 项（技能 × 2、经历、硕士）→ 等窗口过去 → 经真实去抖路径拒绝「硕士」，同时监听总线与 `/ws/agent` → 再确认一个不贡献画像的证书项 | 待确认项不进画像：重评无变化、不审计、不发事件；4 次确认合并为一次重评，摘要 = 技能两项 / 年限 5.0 / 硕士，6 条岗位置信度 low → medium、门槛与理由码跟上；`jobs.updated{reason:rescore, updated:6}` 与 `profile.updated{reason:rescore}` 各一条；拒绝后 `updated: 5`（学历「不限」的岗位评分四列都没变，不写回），`/ws/agent` 依次收到 `profile.updated{reason:reject}` → `profile.updated{reason:rescore}` → `jobs.updated`；输入未变的确认 → 跳过、不审计；审计 `profile.rescore` 三条；没有档案的方向摘要为 `null`、不存在的方向 404（`tests/profile_rescore.rs` 1 项，AC-02-4 · F-03-07） |
| Web 档案页与对话引用（M2） | 纯逻辑单测：`waitForReady` 的就绪 / 可等待状态 / 不可等待状态 / 超时 / 请求失败；是否自动发送的判定与顺序；`disposition` 受理判定；`[P-n]` 改写（裸引用、围栏与行内代码、已是链接）；`parseProfileRef` 严格匹配；批量操作的分批与沿游标收集 id；档案详情的展示行、字节偏移 → JS 下标换算与引用区间；候选可达表 / 迁移 / 备注规范化 / 文案 key；新工具卡摘要；上传前置校验与错误 key | 只有待解析、同方向、`ready` 且连接打开时自动发送，`started / queued` 才算受理；代码与已有链接里的引用不改写；可达表与 Rust 迁移表一致、终态不可迁出、同状态只改备注；分批不超过服务端 ids 上限、游标不前进即停；偏移换算正确处理代理对与越界（Vitest 新增 8 个文件） |
| 建议审阅闭环（M3 已覆盖） | Agent 持旧草案，UI 改 decisions / rebind 后再生成 | `get_resume_suggestions` 返回最新 revision / decisions；非 approved + safe 项保存正文失败（`tests/mcp_resumes.rs::save_resume_suggestions_two_phase_flow_and_reads_reflect_rest_review`） |
| 建议草案与审阅（M3） | rmcp 客户端以规范化参数调 `save_resume_suggestions` → 预览 → 未批准重放 → UI 批准 → 改参重放 → 同参重放；逐例注入 JD 引用不在原文、`safe` 无绑定、绑定待确认项、他方向岗位；同岗位再预览；重新生成。REST 侧：列表 / 按岗位读取 / 详情 → 接受 / 拒绝 / 编辑 → `rebind` → 再接受；逐例注入批准 `needs_confirmation` / `avoid`、接受编辑过的条目、未知 / 重复 `item_id`、过期 `revision`；用他方向 token 读取 | 两阶段各分支的错误码同 M1 / M2 写工具，非法输入在预览阶段即 4xx 且无票据；重放落库的结果与 REST 详情一致；被取代的旧票据 410；重新生成 `revision + 1`、审阅层清空、警告列出丢弃的决定数；审阅后 `get_resume_suggestions`（按 id / 按岗位）反映最新 `decision` / `effective_text` / `approvable`；`status` 在首个决定后为 `reviewed`；错误信封的 `code` 与 `details.{item_id, reason}` 如 §9.2；`REV_CONFLICT{expected_revision, current_revision}`；他方向一律 404；审计 `suggestion.save / decide / rebind` 与 `confirmation.*`（`tests/mcp_resumes.rs` 2 项 · `tests/suggestions.rs` 2 项，AC-07-1 · AC-07-2 · AC-07-7） |
| 定制简历生成与编辑（M3） | rmcp 客户端调 `save_tailored_resume` → 逐块预览 → 批准 → 重放；逐例注入建议未审阅、`suggestion_revision` 过期、来源条目未接受、来源块文本被改、事实型块无绑定、缺 `expected_revision`；无建议来源块的警告。REST 侧：列表 / 详情 / 岗位 `related.resumes` → `PUT` 只改标题 → 再 `PUT` 旧版本号 / 改动事实型块不绑定 / 改动建议来源块文本；用他方向 token 读取 | 未审阅 → 422 `EVIDENCE_NOT_CONFIRMED{not_reviewed}`，版本过期 → 422 `EVIDENCE_STALE{revision}`，来源与绑定问题 → 422 `EVIDENCE_MISSING / NOT_CONFIRMED / STALE` 并带 `block_id`，缺 `expected_revision` → 400、不符 → 409 `REV_CONFLICT`；成功后文件落在 `<工作区>/tailored/<id>-<公司>-<职位>-resume.md`、`content_md` 等于按块渲染的结果、`evidence_snapshot.version = 1`；`PUT` 后 `revision + 1`、文件重写、未变块沿用上一版快照条目；`list_tailored_resumes` / `get_tailored_resume` 与 REST 同形；审计 `tailored.save / update` 只记岗位 id、建议 id 与版本、版本号、块数、文件名，不含正文（`tests/mcp_resumes.rs` 2 项 · `tests/tailored.rs` 1 项，AC-07-3 ~ AC-07-8） |
| 固定岗位（M3） | mock Pi 就绪后，Agent 当前方向为 A：分别以他方向岗位 / 不存在的 id / 0 / 非整数 / 小数作为 `pinned_job_id` 调 `POST /api/agent/prompt`；再以本方向岗位调用 | 前三者 404 `NOT_FOUND` 且不区分「他方向」与「不存在」，非整数 400，被拒的 prompt 不下发（消息数不变）；本方向正常 `started` 并完成一轮（`tests/agent_rest.rs::pinned_job_must_belong_to_agent_project`，F-04-08） |
| Web 建议审阅 / 定制简历 / 固定岗位（M3） | 纯逻辑单测：建议引用 `S<n>` 与风险色调、可接受判定（风险 / 决定 / 评估是否过期）、编辑条目的构造与「编辑过即回到待定」、批量保存的决定列表、409 判定与按 `item_id` 取错误、从工具运行结果里找到保存建议的那次调用、对话来源 `source_ref`、定制简历提示词；内容块是否改动（绑定按集合比较、位置不计）、客户端预检（改动的事实型块才要求绑定、格式问题同服务端）、改了文本的建议来源块自动转为档案绑定块、新块 id 不冲突、与 Rust 一致的 Markdown 预览渲染、从 `file_path` 推导目录、服务端拒绝到文案 key 的映射；固定岗位行格式与消息末尾岗位行的拆分、404 判定；三个新工具的摘要；语言包 zh-CN 与 en 键集合、占位符一致，键名不含 `.`、没有 `count`、没有空文案 | 只有评估有效的 `approved + safe` 条目可接受；编辑后的条目回到待定且需重新绑定；预检结论与服务端错误码对应；预览渲染与 `render_markdown` 规则一致；空字段不出现在岗位行；两份语言包可互换（Vitest 新增 4 个文件，总 17 个文件 145 项） |
| 面试生命周期（M5） | `tests/interviews.rs::rest_lists_details_aborts_and_relates_interviews` · `create_binds_session_and_finish_validates_report_then_writes_markdown` · `duplicate_active_interview_rejected_before_and_at_consume` · `create_interview_binds_the_session_current_at_consume` · `eight_question_technical_interview_yields_report` | 创建即 active、绑定 consume 时的当前 Pi 会话；同一会话重复创建在预览与 consume 各查一次 `INTERVIEW_ACTIVE`（consume 失败也算一次性消费）；REST 不提供创建 / 完成端点；REST 详情与创建 / 完成的结果都不出 `outline`，只有 MCP `get_interview` 带（AC-08-7） |
| 面试捕获（M5） | `tests/interviews.rs::turns_are_recorded_only_for_the_active_interview_of_the_current_session` · `pi_crash_keeps_the_interview_active_and_capture_resumes_after_restart` · `interviews::capture` 单测 · `agent::events` 单测 · `tests/fixtures/interview-turn.json`（与 Node 测试共用的解析用例） | 只写 `(project_id, pi_session_id)` 匹配的 active 面试；回合条目先于 assistant `message_end` 到达是顺序前提；多段回合逐段落库，题号取「库内题号 + 1」与标记题号中较大者；无标记消息记为总评；首题之前的用户消息不记；Pi 崩溃 / 重启不中止 |
| 面试自动中止（M5） | `tests/interviews.rs::leaving_a_session_aborts_its_interview_and_stops_capture` · `deleting_a_stale_session_aborts_its_leftover_interview` · `switching_project_aborts_active_interviews_and_never_writes_across_projects` | 四个触发点各写一个审计原因；`aborted` 不出报告（问答保留）；Pi 重启、关闭应用、启动对账都不中止（AC-08-8） |
| 快捷动作与转入简历建议（M5） | `tests/interviews.rs::quick_actions_prompt_the_interviewer_and_record_system_rows` · `to_suggestions_dispatches_a_pinned_prompt_and_writes_no_draft` | 「提示」「跳过」写 `role = system` 行，「下一题」「结束面试」只发提示词；`interview_lock` 持有到 Pi 收下提示为止，发送失败则删掉刚写的系统行；转入简历建议只发提示词、不写草案 |
| 报告校验与确认（M5） | `tests/interviews.rs::finish_without_approval_keeps_active_until_a_new_ticket_is_approved` · `finish_preview_rejects_reports_that_break_the_rules_and_issues_no_ticket` · `profile_evidence_is_checked_against_the_confirmed_items_of_the_project` · `aborting_the_interview_invalidates_an_approved_report_ticket` · `interviews::{plan,report}` 单测 | 预览与 consume 用同一套库内事实核对；总分由 Rust 按方案权重计算、读取时重算、不入库；Markdown 先写临时文件再改名，最后才在一个事务里置 `completed`（AC-08-4） |
| 面试事件（M5） | `tests/interviews.rs::interview_update_reaches_the_agent_stream_and_replays_after_reconnect` | `interview.update` 在 `/ws/agent`（方向级），重连由 `GET /api/agent/state?since=` 补偿 |
| 审计筛选与翻页（M6） | `tests/audit.rs::filters_and_pages_by_keyset` · `storage::repos::audit::tests::list_page_filters_escapes_and_pages_by_keyset` | 缺省按 id 倒序、没有更早记录时 `next_cursor` 为 `null`；方向 / 动作前缀 / 结果可组合，空白筛选 = 不过滤，前缀按字面量匹配（首尾空格不裁剪）；`limit=3` 逐页走完无重复无遗漏，筛选下的游标只在该筛选内有效；`cursor` 不是 ≥ 1 的整数、`limit` > 500、超长的 `action` / `result` → 400；读取不写审计 |
| 诊断包与数据目录（M6） | `tests/diagnostics.rs::export_whitelists_scrubs_and_audits` · `export_without_projects_or_logs_still_produces_a_bundle` · `workspace_paths_report_every_data_directory`；`diagnostics` / `zip_store` 单测 | 见 §14.1「设置 / 审计 / 诊断 / Pi 配置导入」行：白名单 + 逐行打码 + 尾部截断 + 审计只记元数据；空数据目录也能导出；6 个数据目录都回报 |
| Pi 配置导入（M6） | `tests/pi_import.rs::preview_is_read_only_and_returns_masked_keys_only` · `apply_writes_only_managed_models_json_restarts_pi_and_audits_without_keys` · `invalid_sources_and_picks_are_rejected_without_writing`；`agent::config_import` 单测 | 见 §14.1「设置 / 审计 / 诊断 / Pi 配置导入」行；源目录始终是临时目录，绝不读取真实的 `~/.pi/agent` |
| 设置键校验（M6 阶段 A 扩充） | `tests/workspace.rs::settings_get_put_and_validation` | 节流两项、`cdp.port`、`chromedriver.port`、`chromedriver.path` 一起 PUT 后回读一致（路径两端的空白被裁剪，清空路径回到自动检测）；越界的值 → 400 `VALIDATION` |
| Web 设置页纯逻辑（M6） | `settings/{settingInputs, loginRows, auditView, auditRefresh, piImport}.test.ts` · `messaging/write.test.ts` · `util.test.ts` · `api.test.ts`；`node --test desktop/download-policy.test.mjs` | 数字草稿（空 / 非整数 / 越界）各有文案，默认值与范围对照附录 F，补丁只含改动的键、任一输入非法时不产出补丁，ChromeDriver 路径裁剪两端空白；登录态按当前方向与查询结果合并、建议刷新时间 = Cookie 到期减去后端的刷新窗口；审计动作词汇（按前缀分组、未知动作显示原名）与行呈现（文案键 / 色调 / 摘要）；同数量票据状态变化会改变刷新版本、deferred 旧响应与卸载前请求失效；导入的默认勾选（可导入且不与已配置 provider 冲突的候选、已存在的按覆盖）、被拒绝的候选不提交；熔断原因词汇 → 文案键与参数；`Content-Disposition` 文件名解析与本地时间戳；下载策略只认本应用来源（仿冒域名不信）并清洗文件名 |
| 会话未读（M6 阶段 B） | `tests/conversations.rs::unread_counts_new_hr_messages_until_only_a_rest_read_clears_them` · `tests/message_mqtt.rs::a_verified_message_marks_the_conversation_read`；`storage::repos::conversations::unread_counts_only_incoming_messages_after_the_read_watermark` | 见 §14.1「会话读取与同步」行；全程只连 `boss_mock` 与 `mqtt_mock` |
| 写工具预览形状（M6 阶段 B） | `mcp::preview_contract` 单测（7） | 出票前（`tools::preview_action` 第一步）核对每个通用写动作的预览键：未知动作、多余或缺失的键（逐层）、票据岗位不符、值类型错误一律拒绝；测试与 debug 构建是 `debug_assert!`，release 只记只含键名的 `warn`；平台写走 `messaging::preview`，不在此表内 |
| Web 对话页纯逻辑（M6 阶段 B） | `chat/{confirmationPreview,retryFolding,connectionBanner}.test.ts` · `interviews/resume.test.ts` · `conversations/unread.test.ts` · `onboarding/steps.test.ts` · `hooks/useAgentStream.test.ts`（重试进度） | 见 §14.1「对话体验纯逻辑」行；语言包 zh-CN / en 各 1281 个键、占位符一致（`i18n/locales.test.ts`） |
| 随包环境检测（M6 阶段 C） | `tests/health.rs::env_report_includes_chromedriver_and_sidecar` · `env_recheck_locates_the_sidecar_from_the_resource_dir`；lib 单测 `env_detect`（`all_ok_ignores_python_only_when_the_sidecar_is_bundled` · `worker_report_follows_the_sidecar_lookup_order`） | 报告键为 `all_ok, checked_at, chrome, chromedriver, node, pi, python, worker`；随包时 `all_ok` 不看 Python；`worker` 按资源目录定位，缺失时带指引；health 的 `env.worker` 取自同一份报告 |
| 退出次序与错误路径（M6 阶段 C / 缺陷复核） | `tests/shutdown.rs::exit_stops_pi_before_waiting_for_the_http_server_to_drain` · `exit_does_not_wait_forever_for_an_open_request`；lib `shutdown::tests::{server_error_still_runs_cleanup_and_returns_the_original_error,server_task_panic_still_runs_cleanup_and_returns_join_error}` | 先停 Pi 再等 HTTP 服务器排空；排空上限 `HTTP_DRAIN_TIMEOUT`；退出后写 `app.stop` 并释放 PID 文件；server Err / panic 同样完整收尾后返回原错误 |
| 打包清单与图标（M6 阶段 C） | `node --test desktop/asar-files.test.mjs`（2）· `desktop/scripts/make-icon.test.mjs`（8）· `desktop/scripts/sidecar-env.test.mjs`（3，M6 缺陷复核）；Vitest `settings/envRows.test.ts`（10） | `build.files` 覆盖顶层的非测试模块且相对引用自洽；图标各尺寸结构与字节确定性；环境表的行序与随包 / 脚本 / 缺失三种呈现 |

### 14.4 AC → 测试映射（P0 抽样）

「状态」列截至 2026-12-08（M6 阶段 C 收尾）：✅ 已有自动化覆盖；「待人工」= 需真实 Chrome / 真实模型 / 界面操作的剩余部分，见 §14.2 的各里程碑验收表。

| AC | 测试类型 | 位置 | 状态 |
|---|---|---|---|
| AC-01-1 · AC-01-3 | 集成 | `tests/workspace.rs`（创建 / 切换 / 删除）· `tests/pi_lifecycle.rs`（切换重启 Pi 并撤销旧令牌）· `tests/mcp_tools.rs`（目录与作用域规则） | ✅ |
| AC-01-2 | 集成 + 单测 | `tests/workspace.rs::switch_rename_and_delete`（删除后目录不存在）· `workspace::safe_delete_rejects_paths_outside_projects`（路径越界拒绝） | ✅ |
| AC-02-1 | 集成 + 人工 | `tests/task_login.rs::login_state_uses_persisted_expiry_after_restart_and_validates_project`；真实 Chrome 重启免登录；应用内扫码后尚未采集就重启再采集 | 自动化 ✅ · 真机待人工 |
| AC-02-2 · AC-02-3 | 集成（假 sidecar）+ 人工 | `tests/task_collection.rs`（入库 / 停止保留 / 快照）；「≤ 60 条且每条含 JD」 | 同上 |
| AC-02-4 | 单测 + 集成 | `scoring::coarse` · `jobs::normalize`；M2 已补：已确认画像下的入库评分与档案变更后的全库重评（`tests/profile_rescore.rs`） | ✅ |
| AC-02-5 | 集成 | `tests/browser_lock.rs` · `tests/task_login.rs`（登录 / 采集入口立即 409）；M4：`tests/message_page.rs::page_failures_before_the_attempt_point_release_without_typing_or_tripping`（页面写预览 / 执行入口）· `tests/task_collection.rs`（页面写持锁时启动登录 / 采集立即 409） | ✅ |
| AC-02-6 | 单测 + 集成 | `tests/jobs_repo.rs`（同公司 + 职位 + 城市不同 id 分别入库）；M4：写预览 `target` 带 `boss_job_id` 与 `aligned`（`tests/messaging_preview.rs`），详情面板 / 会话列表项与目标岗位未对齐时拒绝点击（`tests/greeting_page.rs` 的 `detail_panel_misaligned` · `tests/message_page.rs` 的 `chat_item_not_found` / `chat_header_misaligned`） | ✅ |
| AC-02-7（P1） | 集成 | `tests/process_partial.rs` | ✅ |
| AC-02-8 | 集成 | `tests/task_login.rs`（不一致 → 拒绝、不换绑、丢桶）· `tests/task_collection.rs`（收尾不一致） | ✅ |
| AC-02-9 | 集成 | `tests/task_login.rs`（续租 / stop / 超时释放锁）· `tests/tasks_rest.rs`（孤儿对账） | ✅ |
| AC-02-10 | 集成 | `tests/tasks_ws.rs` · `tests/tasks_rest.rs` · `tests/shutdown.rs`（stop 只停任务） | ✅ |
| AC-02-11 | 集成 + 人工 | `tests/task_login.rs`（应用内提交 / 重试 / 绑定、最终网络复核与超时 / 取消后锁释放）· `desktop/boss-login.test.mjs`（域与 Cookie 转换、启动请求不中途 abort、导航 stalled 时轮询 / 停止 / 有界退出）；真实应用内扫码、无可见临时 Chrome、临时实例关闭 / 复用保留、外部 Chrome 备用入口 | 自动化 ✅ · 真机待人工 |
| AC-02-12 | 集成 + 人工 | `tests/cdp_preflight.rs`（两分支，fake 关闭器）；真实 Chrome 占用 | 同上 |
| AC-04-1 · AC-04-2 · AC-04-4 ~ AC-04-6 | 集成（mock Pi）+ 人工 | `tests/pi_lifecycle.rs` · `tests/mcp_tools.rs` · `tests/mcp_collection.rs`（M1 三个写工具的两阶段） | 契约 ✅ · 真实模型待人工 |
| AC-06-1 | 基准 | `tests/jobs_perf.rs`（1000 行 + M2 的 5000 行与全库重评；实测见 §14.1） | ✅ |
| AC-06-2 | 集成 | `tests/mcp_jobs.rs::search_jobs_matches_rest_for_every_filter_and_sort` | ✅ |
| AC-03-1 | 集成 + 人工 | `resumes::parser` 的 PDF 文本层单测与真实样本探针（§14.1 v0.10）；真实模型下「上传 → 1 分钟内出档案项」 | 自动化 ✅ · 真实模型待人工（§14.2 M2 #8） |
| AC-03-2 | 集成 | M2：`get_profile` 只出已确认项、评估 `covered` 只认已确认档案（`tests/mcp_profile.rs` · `tests/mcp_candidates.rs`）；M3：`save_tailored_resume` 的事实校验（`tests/mcp_resumes.rs` · `tests/tailored.rs` · `evidence` 单测） | ✅ |
| AC-03-3 | 集成 | `tests/mcp_profile.rs`（`source_ref` 由服务端逐项定位，定位不到即拒）· `tests/profile.rs`（手动 / 对话来源与录入信息） | ✅ |
| AC-03-4 | 集成 + 人工 | `tests/profile_rescore.rs`（摘要）· `tests/mcp_collection.rs`（`update_project_config` 两阶段）；真实模型给出的画像建议 | 自动化 ✅ · 真实模型待人工（§14.2 M2 #9） |
| AC-05-1 · AC-05-2 | 集成 | `tests/mcp_candidates.rs::save_job_assessments_runs_the_two_phase_flow_and_get_job_shows_it` | ✅（输出模板由技能约定，真实模型待人工 #10） |
| AC-05-3 | 集成 + 人工 | `tests/candidates.rs` · `tests/mcp_candidates.rs::set_candidate_status_runs_the_two_phase_flow`；对话里点名「加入候选」后的卡片 | 自动化 ✅ · 真实模型待人工 #10 |
| AC-07-1 · AC-07-2 · AC-07-8 | 单测 + 集成 | `evidence`（§14.2 的 case_01 ~ 03、06 ~ 11）· `tests/mcp_resumes.rs`（两阶段闭环、预览阶段拒绝）· `tests/tailored.rs`（来源块与事实型块的 422） | ✅ 自动化 · 真实模型的标注口径待人工（§14.2 M3 #8、#11） |
| AC-07-3 · AC-07-4 | 集成 + 人工 | `tests/tailored.rs::tailored_rest_list_detail_edit_and_related`（岗位关联带出、`PUT` 版本规则与 409）· `resumes::tailored` 的 `expected_revision` 单测；抽屉与编辑器的实际操作 | 自动化 ✅ · 界面走查待人工（§14.2 M3 #10） |
| AC-07-5 · AC-07-6 | 单测 + 集成 | `evidence::case_04` / `case_11` / `case_12`（改动块须重绑、来源块改文即过期、快照冻结）· `resumes::tailored::update_exempts_unchanged_blocks_and_rejects_changed_ones` | ✅ |
| AC-07-7 | 集成 + 单测 | `tests/mcp_resumes.rs`（REST 审阅后重读反映最新决定，未重读则服务端拒绝）· `tests/suggestions.rs`（按稳定 `item_id` 的决定与 rebind）· `resumes::suggestions`（编号按提交顺序、重新生成换编号）· `tests/skills.rs`（技能要求生成前重新读取） | ✅ 自动化 · 真实模型是否照做待人工（§14.2 M3 #9） |
| F-04-08（固定岗位） | 集成 + 单测 | `tests/agent_rest.rs::pinned_job_must_belong_to_agent_project` · Vitest `chat/pinned.test.ts` | ✅ 自动化 · 界面走查待人工（§14.2 M3 #10） |
| AC-04-8（M6） | 单测 + 脚本走查 | `mcp::preview_contract`（含 `web_card_lists_the_same_actions`）· Vitest `chat/{confirmationPreview,retryFolding,connectionBanner}.test.ts` · `hooks/useAgentStream.test.ts` · `BOSSAGENT_DEV_VERIFY=chat` 走查（§14.1） | ✅ 自动化 + 脚本走查 · 真实模型下的卡片与失败形态待人工（§14.2 M6 阶段 B 表 #1、#2） |
| AC-08-1 · AC-08-2 | 集成 + 单测 | `tests/interviews.rs::eight_question_technical_interview_yields_report`（`asked == 8`、逐题点评 8 条）· `interviews::{plan,report}` 单测（维度 5–12 个、权重合计 100、逐题点评覆盖已问集合） | ✅ 自动化 · 真实模型的题量与报告质量待人工（§14.2 M5 #12） |
| AC-08-3 · AC-08-4 | 集成 | `tests/interviews.rs::finish_preview_rejects_reports_that_break_the_rules_and_issues_no_ticket`（JD 引用逐字、`not_applicable` 必须给原因）· `finish_without_approval_keeps_active_until_a_new_ticket_is_approved` · `aborting_the_interview_invalidates_an_approved_report_ticket` | ✅ |
| AC-08-5 · AC-08-8 | 集成 | `tests/interviews.rs::quick_actions_prompt_the_interviewer_and_record_system_rows`（跳过记 `skip`、下一题不增计数且立即进入下一题）· `leaving_a_session_aborts_its_interview_and_stops_capture` · `deleting_a_stale_session_aborts_its_leftover_interview` · `switching_project_aborts_active_interviews_and_never_writes_across_projects` | ✅ |
| AC-08-6（P1） | 集成 | `tests/interviews.rs::pi_crash_keeps_the_interview_active_and_capture_resumes_after_restart`（崩溃 / 重启后面试仍 active、继续捕获）；恢复界面（M6 阶段 B）：Vitest `interviews/resume.test.ts`——哪场面试需要恢复、按 `pi_session_id` 找会话、何时不可点 | 基础 ✅ · 界面纯逻辑 ✅ · 脚本走查 ✅（§14.2 M6 阶段 B 表 #3）· 真实模型下重启 Pi 后回到原会话待人工（M5 表 #14） |
| AC-08-7 | 集成 | `tests/interviews.rs::turns_are_recorded_only_for_the_active_interview_of_the_current_session` · `duplicate_active_interview_rejected_before_and_at_consume` · `create_interview_binds_the_session_current_at_consume` · `switching_project_aborts_active_interviews_and_never_writes_across_projects` | ✅ |
| F-08-06（面试页） | 单测 + 人工 | Vitest `hooks/useInterview` · `interviews/{config,progress,report}` · `useAgentStream` · `agent/toolSummary`；`tests/interviews.rs::to_suggestions_dispatches_a_pinned_prompt_and_writes_no_draft` | 纯逻辑 ✅ · 界面走查待人工（§14.2 M5 #13） |
| AC-09-1 | 单测 + 集成 | `env_detect`（`chrome_report_missing_and_found` · `all_ok_ignores_python_only_when_the_sidecar_is_bundled` · `worker_report_follows_the_sidecar_lookup_order`）· `tests/cdp_preflight.rs`（health 的 `chrome` 段）· `tests/health.rs`（`env_report_includes_chromedriver_and_sidecar` · `env_recheck_locates_the_sidecar_from_the_resource_dir`，M6 阶段 C） | ✅ |
| AC-09-3 | 集成 | `tests/task_collection.rs::cookie_expired_fails_the_task_invalidates_login_state_and_blocks_the_next_start` | ✅ |
| AC-09-6（M6） | 单测 + 脚本走查 | Vitest `onboarding/steps.test.ts` · `BOSSAGENT_DEV_VERIFY=chat` 走查（§14.1） | ✅ 自动化 + 脚本走查 |
| AC-10-1 | 集成 | `tests/messaging_preview.rs::a_page_greeting_waits_for_approval_and_releases_before_the_attempt_point` · `tests/mcp_messaging.rs` · `tests/ticket_rules.rs::a_rejected_ticket_is_dead_for_the_ui_and_for_the_agent_without_touching_the_platform` | ✅ |
| AC-10-2 | 单测 | `zhipin::mask`（`validate_outgoing_rejects_links_contacts_and_multiline`：URL / 裸域名 / Markdown 链接 / 邮箱 / 手机号 / 微信号样式 / 多行 / 控制字符 / 超长）· `tests/mcp_messaging.rs`（`send_message` 的非法文本在预览阶段 400 `VALIDATION`，零平台请求）· `tests/messaging_preview.rs::refusals_issue_no_ticket_and_leave_no_side_effects` | ✅ |
| AC-10-3 | 集成 | `tests/messaging_preview.rs::a_message_without_a_platform_conversation_asks_for_a_greeting_first` · `tests/greeting_page.rs::a_page_greeting_clicks_the_chat_button_and_verifies_through_the_friend_list` · `tests/greeting_mqtt.rs::an_existing_friend_is_already_greeted_before_the_attempt_point`（平台有、本地无 → 补建会话行）· `tests/conversations.rs` | ✅ |
| AC-10-4 | 集成 + 单测 | `tests/throttle_rules.rs` · `tests/greeting_mqtt.rs::greetings_share_the_daily_limit_while_messages_and_exchange_only_use_the_interval` · `tests/fault_matrix.rs`（点前失败不扣额度）· `throttle` 单测 | ✅ |
| AC-10-5 | 集成 | `tests/message_mqtt.rs::a_message_publishes_over_mqtt_and_is_verified_through_history` / `a_puback_after_the_wait_window_is_unverified_and_keeps_the_reservation` / `a_resolved_message_row_is_completed_by_the_sync_instead_of_duplicated` · `tests/message_page.rs::a_page_message_types_into_the_chat_input_and_is_verified_through_history` · `tests/attempts_rest.rs`（补录两个分支） | ✅ 自动化 · 真实平台核验待人工（§14.2 M4 #12、#13） |
| AC-10-6 | 集成 | `tests/wechat_page.rs::a_page_exchange_clicks_the_button_confirms_the_popup_and_verifies_through_exchange_cards` / `existing_exchange_cards_short_circuit_before_the_attempt_point` / `cards_that_never_appear_stay_unverified_until_the_user_resolves` | ✅ 自动化 · 真实页面待人工（§14.2 M4 #12） |
| AC-10-7 | 集成 | `tests/greeting_page.rs::unavailable_chromedriver_and_a_busy_browser_release_before_any_page_io` / `page_failures_before_the_attempt_point_release_without_clicking_or_tripping` / `a_verify_page_after_the_click_is_rejected_and_trips_both_scopes` · `tests/wechat_page.rs` · `tests/executor_contention.rs` · `env_detect` 单测（`chromedriver_report_missing_unversioned_and_major_mismatch`）· `tests/page_probe.rs`；`CDP_PORT_IN_USE` 见 `tests/cdp_preflight.rs` | ✅ 自动化 · 真实 ChromeDriver 拉起待人工（§14.2 M4 #10） |
| AC-10-8 | 集成 | `tests/messaging_preview.rs`（`platform.write`：attempt id / 结果 / `text_sha256`，无正文）· `tests/mcp_messaging.rs`（审计不含招呼文本、信封不含令牌）· `tests/attempts_rest.rs`（`attempt.resolve`） | ✅ |
| AC-10-9 | 集成 | `tests/greeting_page.rs::a_chat_button_that_already_reads_continue_chat_is_already_greeted_without_clicking_it` · `tests/greeting_mqtt.rs::an_existing_friend_is_already_greeted_before_the_attempt_point` | ✅ |
| AC-10-10 | 集成 | `tests/greeting_page.rs`（面板未对齐 → `released{detail_panel_misaligned}`，零点击）· `tests/page_probe.rs::card_found_only_by_text_or_misaligned_panel_is_never_treated_as_the_target` · `tests/message_page.rs` | ✅ 自动化 · 真实页面的对齐判定待人工（§14.2 M4 #11） |
| AC-10-11 | 集成 | `tests/message_page.rs::page_failures_before_the_attempt_point_release_without_typing_or_tripping` · `tests/task_collection.rs`（页面写持锁 → 采集 / 登录 409）· `tests/browser_lock.rs` | ✅ |
| AC-10-12 | 集成 | `tests/breaker_reset.rs::a_tripped_breaker_survives_a_restart_and_only_the_reset_endpoint_clears_it` · `tests/identity_mismatch.rs::an_open_breaker_refuses_previews_in_every_project_before_any_account_or_page_check` · `tests/workspace.rs`（`breaker.*` 是托管键，写入被拒） | ✅ |
| AC-10-13 | 集成（故障注入） | `tests/fault_matrix.rs`（3 项：点前 / 点后 / 尝试点后崩溃） | ✅ |
| AC-10-14 | 集成 | `tests/messaging_reconcile.rs::startup_reconciliation_finishes_what_the_previous_process_left_behind` · `tests/fault_matrix.rs::a_crash_right_after_any_attempt_point_ends_in_manual_review_with_the_reservation_kept` · `tests/ticket_rules.rs::a_job_closed_after_approval_voids_the_ticket_and_its_history_stays_readable` | ✅ |
| AC-10-15 | 集成 | `tests/identity_mismatch.rs`（5 项）· `tests/fault_matrix.rs::failures_before_the_attempt_point_release_the_reservation_and_never_write_to_the_platform` | ✅ |
| AC-10-16 | 集成 | `tests/ticket_rules.rs::approving_several_jobs_executes_nothing_until_each_ticket_is_executed_on_its_own` · `tests/executor_contention.rs`（执行器串行） | ✅ |
| AC-10-17 | 集成 | `tests/ticket_rules.rs::editing_the_text_supersedes_the_old_ticket_even_when_approved_and_only_the_new_one_executes` | ✅ |
| AC-10-18 | 集成 | `tests/mcp_messaging.rs`（以 page 批准的票据用 mqtt 重放 → `CONFIRMATION_MISMATCH`；MQTT 招呼 `attempt_point = greeting_publish`）· `tests/greeting_page.rs`（`greeting_click`） | ✅ |
| AC-10-19 | 集成 | `tests/message_mqtt.rs::the_same_text_within_five_minutes_is_already_sent_without_a_new_attempt`（窗口按本地时间，跨日不重置；昨天发送过的不在 5 分钟窗口内） | ✅ |
| AC-10-20 | 集成 | `tests/greeting_page.rs::a_chat_button_that_already_reads_continue_chat_is_already_greeted_without_clicking_it`（`conversations` 新增该会话）· `tests/greeting_mqtt.rs::an_existing_friend_is_already_greeted_before_the_attempt_point` · `tests/conversations.rs` | ✅ |
| AC-10-21 | 集成 | `tests/attempts_rest.rs::the_review_list_is_project_scoped_and_resolve_closes_only_pending_reviews` · `tests/greeting_mqtt.rs::friend_list_verification_failures_are_unverified_and_never_trip_the_breaker` | ✅ |
| AC-10-22 | 集成 | `tests/identity_mismatch.rs::a_page_identity_mismatch_stops_every_page_action_before_the_first_click_and_trips_only_its_main_scope` / `a_page_identity_probe_without_an_answer_is_a_local_error_for_every_page_action` · `tests/messaging_preview.rs::refusals_issue_no_ticket_and_leave_no_side_effects`（预检不一致不发票据） | ✅ |
| AC-10-23 | 集成 | `tests/executor_contention.rs::a_second_write_waits_briefly_then_refuses_without_consuming_its_ticket` | ✅ |
| AC-10-24 | 集成 | `tests/messaging_preview.rs`（没有已登记实例 → `released + LOGIN_REQUIRED{no_browser_instance}`，零 WebDriver 请求）· `tests/wechat_page.rs::existing_exchange_cards_short_circuit_before_the_attempt_point`；「不另起新 Chrome」：`browser::webdriver` 单测断言新会话能力只带 `debuggerAddress`（没有 `binary` / `args`），`driver_command_args_and_health_serialization` 断言启动 chromedriver 只带 `--port` 与 `--allowed-ips=127.0.0.1` | ✅ |
| AC-10-25 | 集成 | `tests/conversations.rs`（默认不触网、refresh 落库、无 Cookie 桶 → `COOKIE_NOT_READY`、交换卡片为占位符）· `tests/mcp_messaging.rs` | ✅ |
| AC-09-5 | 集成 | `tests/attempts_rest.rs`（列表移除、审计 `attempt.resolve`） | ✅ |

---

## 15. 架构决策记录

格式：背景 / 候选 / 决定 / 后果 / 对应 PRD。

### ADR-001 Rust 后端为单 crate 多模块

- **背景**：后端约 40 个模块，存在清晰分层（api → services → storage），但 v1 只有 `bossagent-backend` 一个二进制。
- **候选**：(a) Cargo workspace 多 crate；(b) 单 crate 多模块 + 分层依赖规则（§5.2）。
- **决定**：(b)。编译期用 `#[deny]` 无法表达模块级依赖，改用代码审查 + `cargo-depgraph` 脚本检查 §5.2 规则。
- **后果**：编译单元少、迭代快；若 `zhipin::{mqtt,protocol}` 需要独立复用再拆 crate。
- **PRD**：§6.1、§6.2。

### ADR-002 31 个 MCP 工具全部 `exposure:"direct"`

- **背景**：Pi 1.6.0 中 `--tools "mcp__bossagent__*"` 会把内置工具（含 `tool_search`）全部注销；`exposure:"deferred"` 的工具必须经 `tool_search` 才可达，二者组合会使 deferred 工具永久不可调用。
- **候选**：(a) 部分 `deferred` + 保留 `tool_search`（需放宽 `--tools`，引入内置工具）；(b) 全部 `direct`。
- **决定**：(b)。31 个工具的 schema 由 `schemars` 精简生成，上下文开销可接受；换来"工具面 = MCP 全集且仅 MCP"的简单不变量。
- **后果**：工具描述需精炼；新增工具时同步更新 `tool_router` 与 PRD §4.2。若未来 Pi 允许 `--tools` 与 `tool_search` 共存，可重新评估。
- **评审修订（v0.10）**：标题里的 31 个是立项时的数字。M2 把岗位评估持久化做成独立写工具 `save_job_assessments` 后，目录总数为 **32 个（16 读 + 16 写）**（ADR-027）。「全部 `direct`」的决定不变；工具按里程碑分批注册（M1 11 个、M2 18 个、M3 23 个、M4 28 个，M5 起 32 个全量，§9.4），冒烟按当期已注册子集断言（§14.1）。
- **PRD**：§4.1「工具暴露」「内置工具」、§4.2。

### ADR-003 Windows 下直接以 `node <cli.js>` 启动 Pi

- **背景**：npm 全局安装只提供 `pi.cmd` / `pi.ps1` 垫片，经 `cmd.exe` 转发会出现进程树与信号处理问题，且 stdio 编码受控制台代码页影响。
- **候选**：(a) `pi.cmd --mode rpc`；(b) `node <npm root>/@earendil-works/pi-coding-agent/dist/bundle/cli.js --mode rpc`。
- **决定**：(b)。后端解析 `npm root -g`（或用户配置）得到包目录，读 `package.json` 版本，以 `node` 直接运行入口。
- **后果**：不依赖 shell；`taskkill /t` 可干净结束；需处理 `npm root -g` 不可得时的手动路径配置。
- **评审修订（v0.3）**：Windows 下 `npm` 本身也是 `.cmd` 垫片，`Command::new("npm")` 同样失败。定位顺序改为：首选 `%APPDATA%\npm\node_modules\@earendil-works\pi-coding-agent`（npm 全局默认前缀）→ 设置项 `pi.package_dir` → 兜底 `cmd /c npm root -g`（§6.1、§12.3）。
- **PRD**：§4.1「启动命令」。

### ADR-004 以 `--approve` 实现项目信任

- **背景**：RPC 模式下 `defaultProjectTrust:"ask"` 会跳过工作区 `.pi/mcp.json`；`project_trust` 是扩展钩子而非 RPC 事件，无法由 Rust 侧响应。
- **候选**：(a) 随包扩展处理 `project_trust` 钩子自动批准；(b) 启动参数 `--approve`；(c) 写用户 `~/.pi/agent/trust.json`。
- **决定**：(b)。进程级信任，不污染用户全局配置；扩展保持无副作用。
- **后果**：每个方向工作区的 `.pi/mcp.json` 均被信任，须由后端生成并在启动前校验（§11.1）。
- **评审修订（v0.3）**：Pi 文档对 `--approve` 只说"for this process / one command"，未明说是否写文件；M0 验证启动前后 trust 文件无变化（§14.1 清单 #3）。配合 ADR-021，Pi 以自管 agent 目录运行，即便写入也落在 `<HOME>/agent/pi/` 而非用户目录。
- **PRD**：§4.1「项目信任」、§9。

### ADR-005 会话列表由 Rust 扫描 `--session-dir` 派生

- **背景**：Pi RPC 没有会话列表命令；会话文件首行头含 `id` / `cwd` / `timestamp`。
- **候选**：(a) 只读 Pi 会话树接口（非 RPC）；(b) Rust 扫描目录 + 解析头部。
- **决定**：(b)。`agent_sessions` 表为可重建索引（`pi_session_id UNIQUE`）；启动时以 `--session <最近文件>` 恢复；删除 = 后端删文件 + 删索引。
- **后果**：Pi 会话格式变更（头部 `version`）时需同步解析器；并发写入期间只读头部一行，不解析全文。
- **评审修订（v0.3）**：Pi 按 cwd 分子目录存储：`<session-dir>/--<cwd>--/<timestamp>_<id>.jsonl`（`session-format.md`、`sessions.md`）。`SessionIndex::scan` 必须**递归**；`--session <path>` 会让 Pi"在其工作目录恢复"，因此 Rust 只索引文件头 `cwd` 等于本方向工作区的文件，否则拒绝恢复（避免跨方向串会话）。M0 实测真实布局（§14.1 清单 #2）。
- **实现回写（v0.4）**：实测显式 `--session-dir` 下 Pi **不**按 cwd 分子目录，会话文件直接写 `<session-dir>/<timestamp>_<id>.jsonl`，且首条消息时才创建；`--<cwd>--/` 布局只在 Pi 默认的 `~/.pi/agent/sessions/` 出现。`SessionIndex::scan` 保持递归 + header `cwd` 校验，两种布局均兼容（§6.7）。
- **PRD**：§4.1「会话」、§4.7。

### ADR-006 面试问答捕获 = Skill 可见标记 + 扩展解析 + Rust 状态机

- **背景**：面试问答必须自动持久化（F-08），但 Rust 不解析自然语言、不依赖模型结构化输出。
- **候选**：(a) 要求模型输出 JSON；(b) 扩展 `before_agent_start` 注入隐藏协议；(c) Skill 让模型在正文输出可见标记 `【第N题】【追问】【提示】【点评】`，扩展在 `message_end` 解析并 `appendEntry`，Rust 经 `entry_appended` 驱动状态机。
- **决定**：(c)。标记对用户可见，跳题 / 乱序一眼可辨，UI 横幅 n/N 纠偏（PRD §9）。
- **后果**：Skill 文案与解析器耦合，需契约测试；无标记 assistant 消息回退为 `summary`，普通 user 消息记为 `answer`，UI 快捷动作按 REST 标注，禁止把 assistant 解析失败写成 candidate 回答。create_interview 成功即 active 并捕获 `pi_session_id`；Rust 只处理当前 `(project_id, pi_session_id)` 匹配的 active 面试，数据库部分唯一索引阻止同 Pi 会话并发面试。
- **实现修订（v0.13，M5）**：条目从「单类型」升级为多段 `{version, text, segments[]}`（一条消息里可以先【点评】再【追问】），由独立的 `interview-turn.mjs` 解析；Rust 侧「上膛 → 下一条 assistant `message_end` 取走」，只产出 `Effects::interview` 三选一（回合 / 发言 / 回答）。上面「普通 user 消息记为 `answer`」细化为：首题提出之前的用户消息不记，回答末尾的岗位引用行先剥离；「UI 快捷动作按 REST 标注」落实为「提示 / 跳过」各写一行 `role = system` 的消息。契约测试是 Node 单测与 Rust `capture::parse_turn` 共用 `backend/tests/fixtures/interview-turn.json`；回合条目先于 `message_end` 到达是 Pi 1.6.x 的顺序前提（ADR-030）。
- **PRD**：§3.8、§4.3、§4.6。

### ADR-007 浏览器锁全部非阻塞，任务内部获取

- **背景**：登录 / 采集 / 页面写共用一个 Chrome 登录身份；锁冲突不得排队（PRD §6.5）。仅页面写非阻塞而任务可等待，会形成隐式队列和不可预测的启动时间。
- **候选**：(a) 队列化锁；(b) 任务内部 `acquire().await`，页面写 `try_acquire()`；(c) 全部 `try_acquire()` 失败即 409。
- **决定**：(c)。登录、采集、页面写预览与执行均不等待；预览成功后立即释放，执行重新获取，失败作废票据。登录锁租约随任务续期，任务守卫负责终结释放。
- **后果**：锁行为对 UI 一致且可预测；用户在采集期间需等待任务结束再发起招呼；UI 明示"浏览器被采集占用"。
- **评审修订（v0.3）**：§1.4 摘要原写"页面写用 `try_acquire`"，与本决定"全部非阻塞"不一致，已改正。补充两点：(1) 登录锁租约内 `login` 为长轮询（3 s 间隔、上限 10 min），超时 `failed(LOGIN_TIMEOUT)`（§7.5）；(2) 浏览器锁之外，**全局执行器互斥量**是另一层——execute 需等待它（上限 = MCP timeout，超时 409 `WRITE_IN_PROGRESS`），这不违反"锁不排队"：浏览器锁仍只 `try_acquire`，等待发生在执行器层且以 MCP 超时为界（§8.1、§8.4）。
- **实现修订（v0.12，M4）**：(2) 的执行器等待上限定为 110 s，小于 Pi 调用 MCP 工具的 120 s 超时；超时返回 409 `WRITE_IN_PROGRESS` 且票据保持已批准，同一张票可稍后再执行（AC-10-23、ADR-017、ADR-029）。
- **PRD**：§3.0、§6.5、AC-02-5、AC-02-11、AC-10-11。

### ADR-008 确认票据内存态，服务端强制批准状态

- **背景**：票据 TTL 10 分钟、一次性；Agent 可看到 confirmationId，若“自然语言同意”即可重放，就不是可靠的人在回路。熔断、节流与平台写尝试必须跨重启（F-10-10、AC-10-12）。
- **候选**：(a) 票据全部入表；(b) 内存票据 + 审计 + 持久化平台写尝试；(c) 内存票据且仅凭重放执行。
- **决定**：(b)。服务端状态机为 `pending → approved → consumed` 或 `pending → rejected`；approve / reject 只暴露给运行时令牌保护的 UI REST。Agent 在 pending 重放失败。重启后旧票据 → 410，UI 提示重新发起；平台写 attempted 由 ADR-017 独立持久化。
- **后果**：拒绝立即生效，过期票据无需清理；多实例不共享（单机单实例，无此需求）。所有写入口必须调用同一状态机，不得另设“模型已同意”捷径。
- **评审修订（v0.3）**："编辑即旧票据失效"原先没有服务端机制——旧 `approved` 票据在 TTL 内仍可重放，可能二次真实发送。补充状态迁移 `pending / approved → rejected(superseded)`：同一 `(action, project_id, job_id)` 新建 `pending` 时原子执行并审计（§8.5）；`params` 指纹含 `channel`；跨方向 / 跨岗位 / 参数不符重放统一 409 `CONFIRMATION_MISMATCH`，`rejected`（含 superseded）重放 410（AC-10-17）。
- **PRD**：§4.5、AC-10-17、AC-10-18。

### ADR-009 渲染进程令牌由主进程 `webRequest` 注入并校验 `Origin` / `Host`

- **背景**：PRD §7 要求渲染进程不接触令牌；WS 升级请求无法由页面脚本自定义头。
- **候选**：(a) 渲染进程持令牌并自行设置头；(b) 主进程 `session.defaultSession.webRequest.onBeforeSendHeaders` 注入（REST 已由 BossFlow 验证；WS 升级注入为 BossAgent 自身验证点）；(b') 开发模式用查询参数 ticket。
- **决定**：(b) + Rust 校验 `Origin` / `Host`。开发模式不用 (b')：令牌不进 URL；改为 Rust 以 `BOSSAGENT_DEV=1` 启动时把 `http://localhost:<vitePort>` 加入 Origin 白名单，打包版忽略该变量。
- **后果**：令牌只在主进程内存；需在 `webRequest` 中限定 URL 前缀为后端地址（dev 下仅为 Vite 代理的 `/api/*` 与 `ws://…/ws/*` 路径），避免泄漏到外部请求。打包版改为 Rust 同源托管后，渲染进程不再有独立的 `file://` 来源，Rust 的 Origin 白名单与 `Host` 校验合二为一（见下方"实现回写"）。
- **评审修订（v0.3）**：核对 BossFlow `desktop/main.mjs:187-202`，其过滤只有 `${backendUrl}/*`（http），桌面端没有 WebSocket，因此"对 WS 均生效"此前属过度归因。M0 第一天验证 `ws://127.0.0.1:<port>/ws/agent` 握手是否带 `X-BossAgent-Token`（§14.1 清单 #1）；若 `webRequest` 不拦截 WS 握手，回退为渲染进程 ↔ 主进程 IPC 中继 WS（令牌仍只在主进程）。`/mcp` 的 Origin 校验改为"若携带则必须为本地，缺失不拒"（Node 等原生 MCP 客户端通常不发 Origin）。
- **实现回写（v0.4，2026-12-03）**：
  - **决定变更——打包版渲染进程由 Rust 同源托管**：Electron `loadURL("http://127.0.0.1:<port>/")`，Rust 以 `BOSSAGENT_WEB_DIR` + `tower-http ServeDir` 托管 `web/dist`（SPA 回落 `index.html`）。原"打包版为 `file://` 源"作废：Chromium 对 `file://` 页面发出的 fetch / WS 升级请求 `Origin: null`，无法做精确 Origin 白名单，也需为 REST 与 WS 分别配置跨源；同源后 `Origin == Host == 127.0.0.1:<port>`，无 CORS、无预检，`webRequest` 一个 URL 前缀（`${backendUrl}/*` + `ws://127.0.0.1:<port>/*`）同时覆盖页面导航、静态资源、REST 与 WS 升级。静态资源也在令牌层之下，导航请求的令牌同样由 `webRequest` 注入。
  - **验证结果**：dev 与打包版各跑一次，Rust 日志 `GET /ws/agent ws=true token_header=true`，**无需 IPC 中继回退**；渲染进程全局对象 / 存储 / 页面与同源资源源码均无令牌字面量（§14.1 #1）。
  - **dev 注入按路径限定**：渲染进程经 Vite 代理访问 `/api`、`/ws`，注入只对 `${viteUrl}/api/*` 与 `ws://<vite host>/ws/*` 生效，Vite HMR 的 WebSocket 与任何第三方请求不带令牌（原"electron-vite 下含 Vite 代理源"改为自写 dev 脚本，§5.3）。
  - **CSP 改由主进程加**：`onHeadersReceived` 只对 HTML 响应加头，打包版 `script-src 'self'`（`index.html` 不得含内联脚本），dev 放宽。
  - **主进程自身的请求不经 `webRequest`**：健康轮询、退出序列与验证钩子的 `fetch` 需自行带头；Rust 对每个请求记录 `token_header` / `origin` 日志行作为可审计证据。
- **PRD**：§6.1、§7。

### ADR-010 每方向独立 MCP token，token 即作用域

- **背景**：Pi 以工作区为 cwd 运行，但 MCP 请求不携带 cwd；需要不可伪造的方向标识。
- **候选**：(a) 工具参数传 `project_id`；(b) 每方向 token，Rust 由 token 反查 `project_id`。
- **决定**：(b)。写工具禁止从参数读取 `project_id`（§1.3）；外部 token（P1）显式传 `project_id` 且只读。
- **后果**：Rust 维护内存 token 表；Pi 重启即轮换。
- **PRD**：§4.1「项目 MCP 配置」、§4.5、AC-01-3。

### ADR-011 MQTT：Rust 移植报文 + reqwest 历史；Cookie 由 sidecar 导出；code 37 不求解

- **背景**：BossKit 原生 Rust 只覆盖招聘者侧 `publish_mqtt`；求职者侧 greet / send / history 实际经 Python `zhipin_transport.py`（paho-mqtt + iv8 解 code 37）。Windows Chrome Cookie 为 DPAPI + AES-GCM。
- **候选**：(a) 复用 BossKit Python helper（引入第二个 Python 进程与 Node 求解依赖）；(b) Rust 以 `tokio-tungstenite + rustls` 移植 MQTT CONNECT / PUBLISH，历史经 reqwest；Cookie 由 sidecar 导出；不内置挑战求解。
- **决定**：(b)。平台返回 code 37（需挑战）按风控处理 → `send` scope 熔断。
- **后果**：可行性需 spike 验证（§16）；Cookie 按方向分桶并绑定统一 BOSS 账号。页面输入框通道与 MQTT 并列，由 `channel` 在预览时选定并进入指纹，越过尝试点后不得切换。
- **评审修订（v0.3）**：(1) **风险被低估**——BossKit 极客侧正是靠 iv8 解 code 37 才能发，若极客侧 PUBLISH 常要挑战，`send_message`（P0）经 MQTT 不可行；spike 从"M4 首周"提前到 **M1 末**（1–2 天 time-box，真实账号 1 对 1 会话发 1 条并经历史核验），结论决定 M4 消息默认通道。(2) 页面输入框通道正式化为 `channel: page`（尝试点 `message_send_click`，附录 D 脚本），共用同一确认 / 执行器 / 预占 / 节流 / 熔断，不再称"备选"。(3) 尝试点定义：MQTT 顺序固定为 CONNECT → CONNACK → 持久化 `attempted` → PUBLISH；CONNACK 前失败可 `released`。(4) `rejected` 只来自 PUBLISH 本身的明确平台业务响应（code 7 / 37、身份错误）；尝试点后历史拉取的 401 / 403 / 429 / 超时 → `unverified`，不熔断；明确身份不一致在尝试点前为 `BOSS_ACCOUNT_MISMATCH + released`、尝试点后为 `rejected`，两者均熔断主 scope（§11.6）。(5) `already_sent` 只匹配同目标、时间 ≥ `reserved_at − 5 min` 的历史条目。
- **评审修订（v0.7，2026-12-04，M1 spike 交付物）**：spike 代码与文档已落地——`backend/tests/mqtt_spike.rs` 与 `docs/spikes/MQTT-SPIKE.md`（§2 运行方法、§5 结果记录、§6 go / no-go 判定）。不联网的 7 项单测随常规 `cargo test` 运行：MQTT 报文与 BossKit 逐字节一致、变长整数解码、手写 WebSocket 客户端与 tungstenite 服务端互通、变体顺序与敏感值掩码、历史 / 会话列表解析、Cookie 头与消息校验、Cookie 文件必须在仓库外且读后即删。实现时发现一处与原候选 (b) 的偏差：**tungstenite 要求服务端回显 `Sec-WebSocket-Protocol`，否则以 `NoSubProtocol` 失败**，那样看不到 CONNACK、也回答不了「服务端回不回显」——所以 spike 的 WebSocket 客户端手写在测试专用的 `tokio-rustls` 之上，不进生产依赖（§2.2）。**真实登录态的实跑尚未执行**：由用户本人在仓库外放置 Cookie 文件后手动运行（发消息须显式设置 `BOSSAGENT_SPIKE_SEND`），结论（A 三 Cookie 的 HTTPS 读是否被风控 / B CONNECT 能否拿到 CONNACK 0 与子协议回显形态 / C PUBACK 与 `historyMsg` 能否核验）回写本条与 §16，并据此决定 M4 的 wss 握手形态与消息默认通道；在此之前 v0.3 (1) 的风险条目保持打开。
- **实现修订（v0.12，2026-12-06，M4）**：spike 的真实登录态实跑仍未执行。M4 未等其结论，按 ADR-029 把 MQTT 与页面输入框两条消息通道都做成正式通道（默认仍为消息 `mqtt`、招呼 `page`）；spike 里手写的 WebSocket 客户端与 MQTT / Protobuf 编码提升为生产代码 `zhipin::{ws, protocol, mqtt}`（`tokio-rustls` + `webpki-roots` 进入生产依赖），`backend/tests/mqtt_spike.rs` 保留为需用户显式批准的 `--ignored` 实跑用例。v0.3 (4)(5) 按实现收紧：`rejected` 只来自 MQTT PUBLISH 被平台以非零业务码明确拒绝、或点击后落在安全验证页；身份只在尝试点之前核对（预检与页面上下文探针），不一致为 `BOSS_ACCOUNT_MISMATCH`，**尝试点之后不再判定**；`already_sent` 的 5 分钟窗口按本地预留时间计算（同目标、同 `text_sha256`）。真实平台的握手变体与拒绝报文形态回写本条与 §16。
- **PRD**：§6.5、§9、F-10-03、F-10-05、AC-10-19、AC-10-20。

### ADR-012 页面动作按 `boss_job_id` 定位，`execute/async` 事件驱动等待，不随机化 UA

- **背景**：mcp-boss-zp 以卡片序号定位，列表刷新后序号漂移会点错目标；纯轮询等待慢且易误判；BossFlow `_build_options` 随机化 UA / 窗口与 F-10-11 冲突。
- **候选**：(a) 序号定位 + 固定 sleep；(b) `a[href*='/job_detail/<boss_job_id>']` 定位 + MutationObserver `execute/async` 等待 + 详情面板 `jobId` 对齐校验；sidecar 保留随机延迟与 `AutomationControlled`，去掉 UA / 窗口随机化。
- **决定**：(b)。
- **后果**：页面结构变化只需改 `scripts.rs` 常量；多选择器兜底（BossKit 策略）。WebDriver 会话只能在尝试点前重建，真实点击后失联不得重试。
- **评审修订（v0.3）**：(1) **补导航步骤**：mcp-boss-zp 只对当前可见卡片按序号操作、从不按关键词导航，本 ADR 批评了序号定位却没给出卡片如何上屏。流程改为：打开 `https://www.zhipin.com/web/geek/jobs/?query=<岗位标题>&city=<城市码>` → 等待列表渲染 → 以 `encrypt_job_id` 定位卡片 `a[href*='/job_detail/<encrypt_job_id>']`（兜底按标题 + 公司）→ 滚动到可见 → 真实点击卡片 → 校验右侧详情面板 `jobId` 与 `boss_job_id` 一致（`waitForChatButton(jobId)` 对齐）→ 点击"立即沟通"。sidecar 在 `jobs_batch` 中同时输出 `encrypt_job_id`（缺失时可由详情 URL 正则恢复；PRD F-02-06）。(2) **视口归因更正**：mcp-boss-zp 实际 `SetViewport(1440×900)`，它关掉的是 rod 默认设备仿真；BossAgent 只设窗口大小，不调 `Emulation.setDeviceMetricsOverride`。(3) 页面动作前的身份校验对象是**将要点击的浏览器会话**：尝试点前经 `execute/sync` 在页面上下文请求 `getUserInfo` 与 `boss.account_id` 比对，不一致 → `BOSS_ACCOUNT_MISMATCH` 不点击、attempt `released`、熔断主 scope（§9.7、§11.5、§11.6）。(4) 招呼 `channel` 可选（`page` 默认 / `mqtt`），进入票据指纹与预览（AC-10-18）。
- **实现修订（v0.12，M4）**：(1) 的卡片「兜底按标题 + 公司」只用于判断卡片在不在：仅凭文本命中的卡片不点击（`job_card_not_located_by_id`，AC-10-10）；详情面板以同一 `encrypt_job_id` 的链接或 `boss_job_id` 属性对齐，标题 + 公司只是旁证；会话列表项同理（仅凭文本命中 → `chat_item_not_located_by_id`）。点卡片、点会话列表项属于尝试点之前的只读导航点击；「立即沟通」及其弹层里的「发送」是尝试点之后的真实点击，只由 `messaging::execute` 发出。等待脚本统一走 `execute/async` 并带期限，脚本与选择器见附录 D（✱ 项待只读探针结论固化，ADR-029）。
- **PRD**：§3.2「节奏」、§6.5、F-02-06、F-10-02、F-10-11、AC-02-6、AC-10-10、AC-10-18、AC-10-22。

### ADR-013 粗评分在入库时与档案确认后各执行一次

- **背景**：粗评分为规则分（技能 2.0 / 薪资 1.0 / 经验 1.0 / 学历 1.0，归一化到 1–5），输入依赖求职画像；画像随档案确认变化。
- **候选**：(a) 只在入库时；(b) 入库时 + 档案确认后对当前方向全部岗位重评（1000 条 < 2 s，后台任务）。
- **决定**：(b)。
- **后果**：岗位 `coarse_score` 可能在用户无操作时变化，UI 以 `jobs.updated` 事件提示"评分已更新"。
- **评审修订（v0.10，M2 实现回写）**：
  1. **入库评分同样读取已确认画像**：`tasks::collection::ingest` 在入库的同一个 `with_conn` 闭包里取 `profile::summary::confirmed_summary` 再交给 `normalize`。此前所有入库一律按「无画像」评分，只有重评时才用画像。
  2. **「档案确认后重评」由 `profile::rescore::RescoreScheduler` 执行**（`AppState.rescore`，§5.1、§7.8）：新增 / 编辑 / 确认 / 拒绝 / 合并 / 拆分都会调度，按方向 500 ms 去抖，每块 500 行、每块一个 `with_conn`，**只回写评分四列（分数 / 理由 / 置信度 / 等级）有变化的行**；输入（已确认画像 + 关键词 + 最低薪资）与上次完成时相同则整个跳过（重启后缓存为空，首次变更做一次全量兜底）；同一方向串行，失败只记日志，应用关闭前 `flush` 立即处理待办方向。
  3. **只在有行变化时**审计 `profile.rescore{scored, changed, with_profile}` 并发布 `profile.updated{reason:"rescore"}` 与 `jobs.updated{reason:"rescore", inserted:0, updated:<变化行数>, rejected:0}`。
  4. **实测**（debug 构建）：5000 行全库重评约 1.1 s（§14.1），「1000 条 < 2 s」的估算有充足余量。
- **PRD**：§3.2 F-02-08、§3.5。

### ADR-014 `V1__baseline.sql` 一次落地全部表

- **背景**：PRD §5.2 共 16 张表（含平台写尝试表）。
- **候选**：(a) 按里程碑逐步加表；(b) V1 全量 + 后续增量。
- **决定**：(b)。避免早期迁移分叉；M0 即锁定索引与约束。
- **后果**：M0 工作量前置；后续改表必须走 `Vn__`。
- **评审修订（v0.3）**：PRD v0.6 §5.2 与本文 §10.2 在 `platform_write_attempts`（缺 `channel` / `finished_at` / `error_code` / `detail_json`）和 `chat_messages`（缺 `text_sha256`）上不一致，而本 ADR 要在 M0 冻结 baseline。现声明 **§10.2 为列级权威**，PRD §5.2 为逐列一致的镜像（已同步：`result` 增 `not_sent`、`attempt_point` 增 `greeting_publish` / `message_send_click` 且未越过尝试点为 NULL、`reserved_at` NOT NULL、`attempted_at` / `finished_at` / `sent_at` 可空）。`resume_suggestions` 唯一约束两边一致。另：筛选项元数据"内置回退"改为编译期常量而非 V2 seed，保持 baseline 一次落地。
- **PRD**：§5.2、§6.5。

### ADR-015 UI 平台写走 REST `preview` / `execute`，与 MCP 共用确认状态和全局执行器

- **背景**：PRD §3.9 允许用户从岗位详情发起默认招呼、发送单条消息、换微信；内容、账号、节流、熔断、锁、确认、预占、核验与审计必须在两条入口上完全一致。
- **候选**：(a) UI 动作由 Rust 直接执行（跳过确认卡片）；(b) REST 与 MCP 各自编排 preview / 用户确认 / execute，但共用 `ConfirmationStore` 与 `messaging::PlatformWriteExecutor`；(c) REST / MCP 各自实现发送流程。
- **决定**：(b)。MCP 与 UI 平台写都先经独立 REST approve，再分别由 Agent replay 或 UI REST execute 执行；未经 approve 的 execute 同样失败。两条入口最终只能进入同一个全局执行器。
- **后果**：平台写只有一条实现路径；preview 与用户等待期间不持执行器锁；票据使用同一状态机与指纹算法，UI 多一次往返。票据显式记录 `origin`：REST preview 签 `ui`、MCP preview 签 `agent`，`consume_ui` / MCP `consume` 各只接受本来源；来源不符是 409 `CONFIRMATION_MISMATCH` 且不消费，不能借另一入口重放。
- **PRD**：§3.9、§4.5、§6.5。

### ADR-016 全方向统一 BOSS 账号，Cookie 按方向隔离

- **背景**：节流与熔断需要保护真实平台账号；若 CookieJar 跨方向共享或任意换绑，会把 A 方向的身份用于 B 方向发送，并绕过账号级限制。
- **候选**：(a) 全局 Cookie 单桶；(b) 各方向独立账号与独立限流；(c) 全方向绑定同一稳定 BOSS 账号 ID，Cookie 与 Chrome profile 仍按方向分桶。
- **决定**：(c)。首次登录写 `boss.account_id`；后续登录与平台写预检均经权威用户信息核对，不匹配拒绝换绑。设置读取失败或持久化值损坏必须 fail-closed，只有键不存在才进入首次绑定。`CookieJar[project_id]` 不向其他方向回退。
- **后果**：方向间不会混用身份；所有方向共享节流、每日招呼额度与熔断。重启后内存 Cookie 丢失，需轻量刷新，不能仅凭 Chrome profile 执行发送。
- **PRD**：§3.0、§3.9、§4.5、§6.5、F-10-06。

### ADR-017 全局平台写执行器与持久化保守预占

- **背景**：REST / MCP 并发、PUBLISH 或点击后崩溃，会在“平台已执行、业务未计数”窗口造成重启后重复发送。
- **候选**：(a) 只在成功后计数；(b) 内存锁 + 成功后计数；(c) 全局执行器 + `platform_write_attempts` 持久化 reserved / attempted + 启动对账。
- **决定**：(c)。真实点击 / PUBLISH 前以事务写 attempted 和额度；尝试点前可 released，点后无论结果是否未知都保留额度、不得换通道或自动重试。遗留 attempted 转 `needs_manual_review`。
- **后果**：宁可少发也不重发；UI 需提供人工核对入口。执行器只在 execute 阶段串行，preview 与等待用户不占锁。
- **评审修订（v0.3）**：(1) 尝试点 = **首个外发字节前**，枚举 `greeting_click / greeting_publish / message_publish / message_send_click / exchange_click`；MQTT 顺序 CONNECT → CONNACK → 持久化 `attempted` → PUBLISH（此前 §7.12 与 §8.4 自相矛盾）。(2) 人工核对此前被引用 10 处却无规格，现补 `GET /api/attempts?status=needs_manual_review` 与 `POST /api/attempts/:id/resolve {result: verified | not_sent}`；`not_sent` 释放预占、不熔断；M4 提供最小「待核对」列表（F-09-09、AC-10-21）。(3) `chat_messages.pending` 与 `attempted` 同事务创建，启动对账按 attempt 终态回填（§10.2）。(4) `already_sent` 仅匹配 `reserved_at − 5 min` 窗口（AC-10-19）。(5) `unverified` 不熔断（§11.6 矩阵）；`rejected` 仅来自明确平台业务响应。(6) 执行器互斥量等待上限 = MCP timeout，超时 409 `WRITE_IN_PROGRESS`（AC-10-23）。
- **实现修订（v0.12，M4）**：(6) 的等待上限定为 110 s（小于 Pi MCP 工具超时 120 s）。预占分两步落：T1 只写 `reserved` 尝试行（含 `reservation_json`），节流键与 `attempted`、消息的 `pending` 行在 T2 同一事务写入，因此尝试点之前的失败只需把尝试行标 `released`、不存在「退还」；补录「未发送」按 `reservation_json` 精确回退。启动对账：未到尝试点的 `reserved` → `released`（`PROCESS_RESTARTED`，关联消息行 `not_sent`），已到尝试点而未终结的 → `needs_manual_review + unverified`（关联消息行 `unverified`）。`rejected` 的来源与 `already_*` 的判定位置见 ADR-029。
- **PRD**：§3.9、§4.5、F-09-09、F-10-04 ~ F-10-06、F-10-10、AC-10-19、AC-10-21、AC-10-23。

### ADR-018 建议读取工具与 `suggestion_item_id` 审阅闭环

- **背景**：Agent 可能基于 UI 审阅前的旧草案生成定制简历，数组下标 rebind 也无法可靠关联编辑项。
- **候选**：(a) 信任对话中的 decisions；(b) 新增 `get_resume_suggestions`，以稳定 item ID 和 revision 重新读取，并在保存正文时服务端复核。
- **决定**：(b)。建议来源块携带 `suggestion_item_id`；保存时强制同方向、同岗位、同版本、`approved + safe` 和批准文本哈希一致，证据快照记录建议来源。
- **后果**：工具数变为 31（16 读 + 15 写；M2 起为 32 = 16 读 + 16 写，ADR-027）；rejected / needs_confirmation / avoid / 跨版本项无法进入正文；Agent 需在 UI 审阅后重新读取。
- **PRD**：§3.7、§4.2、F-07-03 ~ F-07-06、AC-07。

### ADR-019 全局任务事件通道与孤儿任务对账

- **背景**：方向 Agent WS 在切方向时重连，会丢后台任务进度；旧进程遗留 running 任务若直接恢复，会持有不存在的 sidecar 句柄。
- **候选**：(a) 任务事件继续复用方向 Agent WS；(b) 独立 `/ws/tasks` 全局序号 / 缓冲 / 快照；启动将孤儿任务标失败。
- **决定**：(b)。任务事件携带 task_id / project_id / status 与全局 seq；重连用事件接口和 current / history 补偿。queued / running / stopping 孤儿统一 `failed(TASK_ORPHANED)`，不自动续跑。
- **后果**：切方向不影响任务通知；两个事件序号域明确分离；用户可从历史任务查看中断原因并显式重新发起。
- **PRD**：§3.1、§4.6、F-02-03 / 04、§6.4。

### ADR-020 Pi 新建会话与 health 使用权威完成信号

- **背景**：`new_session` 不保证产生 entry / session_info 事件；health 自定义命令的 `disposition:"handled"` 不会产生 agent run，因此等待 `agent_settled` 会超时；`get_state` 也不返回工具列表。
- **候选**：(a) 统一等待 `agent_settled`；(b) new_session 等 RPC 成功 + `get_state` 新 sessionFile / sessionId 后重扫，health 等 `bossagent.health` 的 `entry_appended`。
- **决定**：(b)。health 工具数只从扩展自定义条目读取。
- **后果**：消除不必然事件的死等；SessionIndex 与设置页工具数都有可测试的权威来源。
- **PRD**：§4.1「会话」「健康检查」、§4.6、§9。

### ADR-021 BossAgent 自管 Pi agent 目录；模型就绪门控

- **背景**：Pi 没有 RPC 可配置 provider / 填 API Key；`/login` 与 `pi auth login` 都要求交互终端。未配置时 `get_state.model` 省略、`get_available_models` 为空。M0 退出标准"Pi 流式回复"与 PRD"首次配置模型时明示数据范围"都依赖这一步，但此前架构写的是"模型透传 Pi 的 models.json 与供应商登录"、"不读写 `~/.pi/agent/settings.json`"——首次引导没有"配置模型"，首启依赖用户会配 Pi。此外 Pi 默认加载 `~/.pi/agent/{extensions,skills,AGENTS.md,settings.json}`，用户全局扩展会进入"受约束的执行体"。
- **候选**：(a) 沿用用户全局配置（`~/.pi/agent`），仅做就绪门控；(b) 应用内表单直接写用户 `~/.pi/agent/models.json`；(c) 以 `PI_CODING_AGENT_DIR=<HOME>/agent/pi` 启动 Pi（Pi `configuration.md` 支持该变量覆盖默认 agent 目录），BossAgent 自管该目录，表单写入其中的 `models.json`。
- **决定**：(c)。
  - **目录**：Pi 以 `PI_CODING_AGENT_DIR=<BOSSAGENT_HOME>/agent/pi` 启动（§6.1）。BossAgent **不读写** `~/.pi/agent/` 下任何文件。方向工作区的 `.pi/mcp.json` / `AGENTS.md` 是项目级配置，不在 agent 目录内，不受影响。
  - **模型配置入口**：设置页「模型」表单（provider 名称、`baseUrl`、`api` 类型、API Key、模型 ID 列表）→ Rust 写 `<HOME>/agent/pi/models.json`（Pi 允许 `apiKey` 为字面值 / `$ENV` / `!command`，`models.md`）。Key 只写该文件（ACL 限当前用户），不进 DB / 日志 / 审计 / `GET /api/agent/models` 响应；`get_available_models` / `set_model` 仍经 RPC，选定模型持久化到 `settings project.<id>.model`。内置 provider 的配置方式见下方"评审修订（v0.4）"。
  - **首启引导顺序**：环境检测 → 创建方向 → **配置模型**（含数据范围明示：档案 / JD / 对话将发送给所选 provider；BOSS 通信范围）→ 登录 → 上传简历（PRD §2.4 场景 0）。
  - **就绪门控（v0.5 修正）**：§6.9 状态机在 `Ready` 前要求 `get_available_models` 非空、存在持久化的 `project.<id>.model` 显式选择且恢复成功，否则进入 `NoModel`。Pi 自动返回的 `get_state.model` 不是用户选择，不能解除门控；新会话 / 切会话同样适用。`NoModel` 下仍允许用户调用 `PUT /api/agent/model` 从 available 清单中显式选定，成功后持久化并进入 `Ready`；无 available 时 400 `VALIDATION`。
  - **可选导入（M6 已实现，ADR-031）**：「从我的 Pi 配置导入」是用户主动发起的一次性只读复制：只读用户 Pi 目录的 `models.json` 与 `auth.json`，只写自管 `models.json`；默认不读。M0 未实现，PRD v0.8 归入 M6。
  - **隔离收益**：`~/.pi/agent/{extensions,skills,AGENTS.md,settings.json}` 不再被加载（§5.7、§6.10）。残余：`~/.agents/skills/`（Agent Skills 用户全局目录）仍会被 Pi 发现，列入已知残余风险。
- **未选原因**：(a) 首启依赖用户会配 Pi，M0 退出标准不可控，且用户全局扩展会进入执行体；(b) 改动用户环境，违背"不碰 `~/.pi/agent`"原则。
- **后果**：BossAgent 多一个自管目录与一张表单；Pi 行为不随用户全局配置漂移，可复现。`--approve` 的信任（ADR-004）即便落盘也在自管目录内。
- **评审修订（v0.4，2026-12-03，§14.1 #11 / #12 结论）**：
  - **表单写 `models.json`，不写 `auth.json`**：Pi `models-configuration.md` 中 `providers` 是**对象**（按 provider id 键），内置 provider（`anthropic` / `openai` / `google` / `openrouter` / `groq` / `xai` / `mistral` / `cerebras` / `deepseek`）可用 `apiKey`（字面值 / `$ENV` / `!command`）、`baseUrl`、`api`、`models[{id,name?}]` 覆盖；优先级 `--api-key` > `auth.json` > `models.json` > 环境变量。实测自定义 provider 的 `apiKey` 写入后立即被 `get_available_models` 列出。Pi 会在自管目录自行创建空的 `auth.json` / `models-store.json`，BossAgent 不读写。
  - **端点**：`GET /api/agent/providers`（视图 `{id,builtin,api_key_set,api_key_masked,base_url,api,models}`，掩码 `••••` + 末 4 位）· `PUT /api/agent/providers/:id`（`api_key` / `clear_api_key` / `base_url` / `api` / `models`，未提交字段沿用现值；整文件原子替换，保留该 provider 未触及的 `headers` / `compat` 等字段与文件内其他 provider）· `DELETE /api/agent/providers/:id`。审计只记 `pi.provider.upsert {api_key_set}`，`audit::sanitize` 对含 apikey 的键强制 `***`。
  - **无热重载 → 写后重启**：有 Pi 进程时后台重启（先置 `Stopping`，§6.9），前端轮询 `GET /api/agent/state` 至非 busy 后刷新模型列表；`Idle` 时不重启。
  - **Pi 自选默认模型（历史发现，v0.5 已封堵）**：未指定 `--model` 且清单非空时 Pi 自行默认选中首个可用模型；v0.4 曾因此直接进入 `Ready`，v0.5 起该值不能代替持久化显式选择，保存 provider 但未选择模型仍为 `NoModel`。
  - **隔离实测**：`pi_smoke` 断言 health 条目的 `agentDir` 指向 `<HOME>/agent/pi`；Key 仅存在于 `models.json`，DB（含 `-wal`）/ 日志 / 审计 / 全部响应均无。
  - **待办**：可选"从我的 Pi 配置导入"已随 M6 阶段 A 实现（ADR-031）。
- **PRD**：§2.3、§2.4 场景 0、F-04-06、F-09-02、AC-04-7、AC-09-4、§7、§8 M0。

### ADR-022 Rust 启动 ChromeDriver；页面动作始终附加已登录实例

- **背景**：开放问题 #8"ChromeDriver 获取"未决；BossKit 不启动 chromedriver、假定用户已起 `127.0.0.1:9515`。原架构允许 ChromeDriver 以同一 `.chrome_profile` 另起 Chrome——会与存活实例抢 profile，且 `excludeSwitches` 等减少自动化特征的参数只在 ChromeDriver 自己拉起 Chrome 时生效。
- **候选**：(a) 用户手动安装 / 启动 chromedriver，BossKit 式假定 9515；(b) Rust 启动 / 退出 `chromedriver.exe`，页面动作**始终** `debuggerAddress` 附加到已登记实例；(c) 随包分发 chromedriver。
- **决定**：(b)。
  - **进程**：Rust 以设置项 `chromedriver.path` 自动检测（`<HOME>/driver/chromedriver.exe` → PATH；校验与已安装 Chrome 大版本一致的 ChromeForTesting 版本；P1 接 Selenium Manager 自动下载）`spawn chromedriver.exe --port=9515 --allowed-ips=127.0.0.1`，探测 `/status` 就绪；应用退出时结束（§4.4 规则 6、§9.7、`browser::driver`）。
  - **附加**：页面动作的新会话 `goog:chromeOptions` 只含 `debuggerAddress`；目标是由 sidecar 以 `.chrome_profile` 启动并登记在 `BrowserInstance` 的已登录实例。实例不存在 → `LOGIN_REQUIRED`，引导"刷新登录态"（登录任务），**不以工作区 profile 另起 Chrome**（AC-10-24）。
  - **指纹一致性**：减少自动化特征的启动参数由 sidecar 启动 Chrome 时施加（ADR-012）。
  - **端口**：与 CDP 9333 无关；CDP 冲突处置见 §4.4 规则 4。
- **未选原因**：(a) 把环境负担留给用户，且"另起 Chrome"路径无法保证指纹一致；(c) 不随包分发（许可与版本匹配问题，PRD §8）。
- **后果**：关闭 PRD 开放问题 #8；`env_detect` 在 M4 纳入 ChromeDriver 版本匹配检测；`CHROMEDRIVER_UNAVAILABLE` 覆盖"未找到 / 不可达 / 版本不匹配"。
- **实现修订（v0.12，M4）**：定位顺序为「设置项 `chromedriver.path` → `<HOME>/driver/chromedriver.exe` → `PATH`」，端口取设置项 `chromedriver.port`（默认 9515），启动参数只有 `--port` 与 `--allowed-ips=127.0.0.1`，子进程环境为白名单。端口上已有可用的 chromedriver（用户自行启动）时直接沿用、退出时不结束；被其他程序占用则报 `CHROMEDRIVER_UNAVAILABLE`，不抢端口。「与 Chrome 大版本一致」不作为启动或附加的前置校验，只由环境检测报告（`GET /api/env`）；不匹配时会在新建会话阶段失败，报 `CHROMEDRIVER_UNAVAILABLE{reason:"attach_failed"}`。Selenium Manager 自动下载仍为 P1。
- **PRD**：§3.9 F-10-11、§3.10 F-09-01、§6.5、§10 #8、附录 A.2、AC-10-24。

### ADR-023 应用关闭端点独立；自动重试仅限读请求；任务启动时序与锁守卫归属

- **背景**：M1 开工评审发现三处 PRD 与本文档不一致或含糊：(1) M0 为尽快打通退出链路，把应用优雅关闭挂在 `POST /api/tasks/current/stop` 上，而 PRD F-02-04 / AC-02-10 / §4「任务事件通道」要求该端点只「停止当前任务」；(2) PRD §3.2「网络异常 → 重试 3 次（指数退避）」未限定读 / 写，若照字面用于登录 / 采集，会让被风控中断的任务自动反复拉起 Chrome；(3) §8.2 写「队列本身不持锁」、ADR-007 写「锁在任务内部获取」，而 §7.5 要求启动请求同步返回 409 `BROWSER_BUSY` / `CDP_PORT_IN_USE`——锁必须在请求路径上获取，却不能存进队列结构，占槽、加锁、CDP 预检、落库的先后顺序未写明。
- **候选**：(1)(a) 保留 M0 做法、改 PRD 口径；(b) 新增独立关闭端点，`tasks/current/stop` 回归任务语义。(2)(a) 全部请求重试；(b) 仅读请求重试；(c) 完全不重试。(3)(a) 先插行再加锁；(b) 先加锁再插行；(c) 占槽 → 加锁 → 预检 → 插行 → 事件 → spawn。
- **决定**：(1)(b)、(2)(b)、(3)(c)。
  - **关闭端点独立**：新增 `POST /api/system/shutdown`（审计 `app.stop.request` → `shutdown.trigger()` → `{stopping:true}`，与 Ctrl+C 共用同一 `watch` 信号；§5.3 / §7.1）。`POST /api/tasks/current/stop` 只停当前任务：运行中 → `stopping`，空闲或已终结 → `200 {stopping:false, task:null}`，**任何情况下不关闭应用**。Electron 主进程改调新端点，`taskkill /t /f` 兜底不变；打包版 Electron 与 Rust 后端必须配套升级（§16）。
  - **自动重试仅限读**（PRD §3.2 为准，改写 §12.1）：只对 BOSS 读请求（`getUserInfo`、筛选项元数据公共 URL）与 CDP `/json/version` 探测做「首次 + 最多 3 次重试」，退避 500 ms / 1 s / 2 s + 0–200 ms 抖动，仅对连接错误 / 超时 / 5xx / 429；4xx 与风控码 9 / 36 / 37 不重试；统一封装 `zhipin::http::with_read_retry`。**登录 / 采集任务不自动重试**：sidecar `error` → 任务 `failed(<code>)`，由用户决定是否重新发起。
  - **任务启动时序**（§8.2 / §7.5 / §7.6）：`reserve 槽位 → lock.try_acquire → CDP 预检（§4.4 规则 4）→ 插入 tasks 行(queued) → 发 task.update → spawn 任务体`。`LockGuard` **移入任务体**（队列结构不存锁），与 `TaskSlot` 一起在任务终结时释放；启动路径上任一步失败按逆序释放已占资源，不留下 `queued` 空行、不发事件。ADR-007「全部非阻塞」不变：`try_acquire` 仍在请求路径上同步执行，调用方立即得到 409。
  - **顺延与并入**：sidecar 的 PyInstaller 打包顺延至 M6（§2.3 / §17；已随 M6 阶段 C 交付，随包时不再要求本机 Python，ADR-032），M1–M5 以本机 Python 运行 `crawler/worker.py`（`env_detect.python` 门控）；M0 §14.1 #5「真实模型端到端」并入 M1 人工验收（§14.1 / §14.2）；MQTT 可行性 spike 仍为 M1 末 time-box（ADR-011、§16）。
- **未选原因**：(1)(a) 需改 PRD 且让「停止任务」与「退出应用」耦合——UI 任何误调都会杀掉应用，MCP `stop_collection` 也将无法安全复用该端点；(2)(a) 对写请求重试会放大风控与重复写入风险，(c) 让一次瞬时网络抖动直接导致 `getUserInfo` / 筛选项元数据失败；(3)(a) 加锁失败后要删除已插入的行并撤回已发事件，(b) 锁失败时行已可见——两者都会产生「闪现的 queued 任务」。
- **后果**：`tests/shutdown.rs` 固化两个端点的边界（停止任务不得触发关闭信号）以及退出先 cancel、等待终态和有界超时（退出次序本身在 M6 阶段 C 修正为「先停 Pi 再等 HTTP 服务器排空」，ADR-032）；`with_read_retry` 是所有 BOSS 读请求的唯一重试入口；任务启动失败路径统一按逆序释放，`TaskQueue::launch` 之前失败不得调用；删除方向复用同一 reservation，再加 `ProjectDelete` 浏览器锁，双守卫持续到删除完成；§16 新增「Electron 与 Rust 版本配套」风险。
- **PRD**：§3.2 异常与边界、F-02-04、AC-02-5、AC-02-10、AC-02-11、AC-02-12、§4「任务事件通道」、§6.5、§6.8。

### ADR-024 M1 实现决策：相似岗位键用 sha256、两级采集上限、断点续采的线程与快照归属、CDP 预检先绑定、停止应答期限

- **背景**：M1 实现中有五处 PRD 与本文档未写明或与原文不一致：(1) PRD §10.2 写 `similarity_key` 为 md5，而 Rust 依赖里已有 `sha2`，引入 `md-5` 只为一个非安全用途的分组键；(2) PRD F-02-02 的三个数量上限（每次新增目标数、最大岗位数、最大滚动次数）没有写明各自的作用域，也没说已入库岗位是否占名额；(3) §7.6 / F-02-05 只说「继续处理未入库岗位」，未定 `process_partial` 跑在哪、要不要浏览器、快照文件由谁删；(4) Windows 下对无人监听端口的连接探测要等到超时（约 2 s）才返回，CDP 预检的「空闲」判定因此变慢，遗留 Chrome 的归属判定与处置也未写明；(5) 任务停止后 sidecar 何时算「没停成」没有期限。
- **候选**：(1)(a) 按 PRD 用 md5（新增 `md-5` 依赖）；(b) 用 sha256 并回写 PRD。(2)(a) 三个上限都按整次任务计；(b) `new_job_target` / `max_scrolls` 按单个「关键词 × 城市」组合计、`max_jobs` 按整次任务计且只计新岗位。(3)(a) 另开一条不碰浏览器的快速路径；(b) 与 login / collect 共用同一个工作线程与登录探针，快照去留由 Rust 决定。(4)(a) 维持「先探测」；(b) 先试 `TcpListener::bind`，并自动关闭命令行归属本应用的遗留 Chrome。(5)(a) 不设期限；(b) 15 s。
- **决定**：(1)(b)、(2)(b)、(3)(b)、(4)(b)、(5)(b)。
  - **`similarity_key` = sha256(norm_company + U+001F + norm_title + U+001F + norm_city) 的 hex**（§10.2）：只用于相似岗位分组与展示，不作唯一键、不作安全用途，算法属实现细节；PRD v0.9 已同步。岗位唯一性仍由 `(project_id, boss_job_id)` 保证（AC-02-6）。
  - **两级采集上限**（§9.6）：`limits.new_job_target` 是**单个**「关键词 × 城市」组合期望的新岗位数，达到即结束该组合的滚动；`limits.max_jobs` 是**整次任务**的新岗位上限（不含 `existing_job_ids` 里已入库的岗位），达到后不再浏览别的组合，但已发现岗位的详情照常补全；`limits.max_scrolls` 是单个组合最多滚动屏数；连续 5 屏无新卡片也结束该组合。`combo_new` 只增加本次运行 `run.cards` 尚未覆盖的新岗位，跨组合重复发现不得重复抬高目标进度。
  - **断点续采**（§7.6）：`process_partial` 与 login / collect 共用 sidecar 的**同一个工作线程**（同样的 busy 拒绝、`stop` 语义与 `seq` 序列）。先回传快照里详情完整的岗位——Rust 即时入库，随后的失败不影响它们；只有存在待补详情时才附着 / 拉起 Chrome 并做登录探针，此时缺 `chrome_profile` / `port` → `PARSE_ERROR`。正常、停止与 `WorkerError` 共用 flush / 快照收尾；异常把已写快照的绝对路径放在 `error.detail.partial_file`。快照文件 sidecar **只写不删**：`done` 或错误 detail 带 `partial_file` 表示仍有残留；Rust 只在「整单处理完且未被停止」时删除快照，其余情况保留供下次续采。`partial_file` 必须由 `load_partial` 校验为方向工作区内的普通文件且 ≤ 64 MB、JSON 结构合法，否则忽略并记日志；WorkerError 入库不改变任务的 `failed` 终态，失败 stats 保留 `partial_file / pending_details` 供续采。
  - **CDP 预检**（§4.4 规则 4 / 规则 5）：空闲判定先试 `TcpListener::bind`（成功即空闲，零延迟），失败再 `GET /json/version`；有监听时按规则 4 分四类处置。命令行归属本应用的遗留 `chrome.exe` 主进程在预检与启动对账两处自动关闭并审计 `chrome.cleanup`；其余未登记程序一律 `CDP_PORT_IN_USE`，**不附加到未知实例**。只结束登记 pid 且镜像为 `chrome.exe` 的进程。
  - **停止应答期限** `STOP_REPLY_DEADLINE = 15 s`（§8.2 / §12.1）：`stop` 发出后等 `done{stopped:true}`，超时 → `failed(STOP_TIMEOUT)` 并重启 sidecar；已入库的岗位保留，已登记的 Chrome 实例保留供下次接管。sidecar 正常路径 1 s 内收尾（`--self-test` 断言），15 s 只兜住卡死的情况；DrissionPage 的 `page.get` 默认页面加载超时为 30 s，真实网络下停止有可能撞上这个期限——有意接受的取舍见 §16。
- **未选原因**：(1)(a) 为非安全用途多引一个依赖；(2)(a) 第一个组合就会吃光名额，后面的城市 / 关键词形同虚设，与 PRD「每次新增目标数」的用语和 AC-02-2 的多组合验收不符；(3)(a) 两条线程会同时碰同一个 Chrome profile，`stop` / `seq` 语义还得再做一份，由 sidecar 删快照则失败重试时无快照可用；(4)(a) 每次启动任务先等约 2 s 的连接超时，不处理遗留 Chrome 则应用崩溃后 `CDP_PORT_IN_USE` 会一直出现、只能让用户手动结束进程；(5)(a) sidecar 卡死时任务永远停在 `stopping`，槽位与锁不释放。
- **后果**：PRD v0.9 的 `similarity_key` 行与本文档一致；`tests/cdp_preflight.rs` 固化「从不关闭未登记占用者」与「`Browser.close` 只信回环端口」；`tests/process_partial.rs` 固化快照在四种收尾下的去留；`STOP_TIMEOUT` 路径会重启 sidecar，下一个任务因此多等一次 sidecar 冷启动；遗留 Chrome 的归属判定依赖 PowerShell `Get-CimInstance`（约 1 s，仅在端口被占且未登记时触发）。
- **PRD**：F-02-02、F-02-03、F-02-05、AC-02-2、AC-02-3、AC-02-6、AC-02-7、AC-02-12、§10.2。

### ADR-025 应用内隔离扫码；主进程直传 Cookie；临时 headless 播种方向 profile

- **背景**：原登录入口必然弹出可见外部 Chrome，打断了桌面工作流。若让 React 直接嵌入 BOSS 页面或读取 Cookie，会把第三方内容、运行时令牌和会话秘密放进同一渲染信任域；若只使用 Electron 非持久化 session，又无法满足扫码后尚未采集就重启仍免登录的 AC-02-1。
- **候选**：(a) 继续只开外部 Chrome；(b) React `webview` / iframe 加载 BOSS 并自行处理 Cookie；(c) Electron 主进程创建隔离模态 `BrowserWindow`，主进程读取临时 session 并直传 Rust，再由 sidecar 用临时 headless Chrome 播种现有方向 profile。
- **决定**：(c)。桌面端默认使用每次任务独立、非 `persist:` 的 session 和无应用 preload 的模态窗口，导航只许 BOSS HTTPS 域，第三方窗口不挂令牌注入。React 只能通过受信 IPC 传 `projectId` 并接收 `TaskView`；Electron 主进程把白名单 Cookie 直接 POST 到带运行时令牌的回环 Rust，任务参数只有 `mode:"in_app"` 等非秘密字段。
  - Rust 复用 ADR-023 启动顺序，扫码等待全程持有任务槽和浏览器锁并续租。按 task_id 注册的一次性内存 channel 只接受同方向、合法 BOSS 域和 `wt2` / `__zp_stoken__` / `bst`，候选值先经 `getUserInfo` 验证。等待、取消、10 分钟超时和 panic 都注销 channel；终态统一走 `service::finish`。
  - 收到有效 Cookie 后，sidecar 的可选 `login{cookies,headless:true}` 附着当前方向已登记实例或新起无窗口 Chrome，注入、探针并重新导出，不打开登录页。随后仍由唯一 `bind_exported_cookies → bind_account` 链路核验统一账号和更新 CookieJar。Rust 只关闭本次新起的已登记临时实例，复用实例保留；Electron 窗口销毁时清理自己的非持久化 session。
  - 外部 Chrome 登录继续作为 UI 备用按钮，MCP `request_login` 的 schema、确认和外部浏览器行为不变。
- **未选原因**：(a) 不满足应用内扫码目标；(b) 第三方页面与应用渲染进程 / 令牌边界耦合，且 iframe 受目标站帧策略约束，Cookie 进入 React 也违反秘密边界。另设一套 Rust 账号绑定或独立 Cookie 数据库会造成双实现和明文持久化，故不采用。
- **后果**：新增 `boss-login.mjs`、两个主进程专用 REST 端点、Rust 内存提交注册表以及 sidecar 可选命令字段；旧外部 login JSON 形状保持不变。扫码等待期间没有可操控的 Chrome 页面，停止不会向 sidecar 发浏览器命令。真实 BOSS 页面兼容性、扫码后 profile 持久化和临时实例关闭需要人工验收；自动化只用纯函数、fake sidecar 与 BOSS mock，不启动真实 Chrome。
- **PRD**：F-02-01、AC-02-1、AC-02-8、AC-02-9、AC-02-11。

### ADR-026 简历取文本：`pdf-extract` + `lopdf`（仅识别加密）+ `docx-rs` + `encoding_rs`

- **背景**：PRD F-03-01 / §6.6 要求上传 `.md .txt .pdf .docx` 后提取文本供 Agent 抽取档案项（AC-03-1）。md / txt 只需解码；DOCX 是 zip + XML，需要保持阅读顺序的遍历；难点在 PDF——中文简历常用子集字体，缺 `ToUnicode` 映射时会整段乱码，且无法从提取结果本身可靠判断。
- **候选**：(a) `unpdf`（纯 Rust、PDF 2.0 语义，文本提取 API 偏底层）；(b) `pdf-extract`（基于 `lopdf`，自带解码与按页的纯文本输出）；(c) 调用外部工具（`pdftotext` / Python）——多一个运行期依赖，违背「Rust 自己拥有数据」，打包也要多带一份。
- **决定**：(b)。依赖：`pdf-extract 0.12`、`lopdf 0.42`（`default-features = false`；与 `pdf-extract` 自带的是同一版本，显式声明只为读文档目录判断是否加密）、`docx-rs 0.4`（`default-features = false`，关掉 image 特性）、`encoding_rs 0.8`；axum 打开 `multipart`。
  - **md / txt**：去 UTF-8 BOM；UTF-8 解码出错则整个文件按 GB18030 重新解码（PRD §6.6「GBK 自动探测」）；换行统一为 `\n`。
  - **PDF**：先用 `lopdf::Document::load_mem` 识别加密——需要口令 → `Encrypted`；「仅权限保护、空口令可解」的文档照常解析。随后 `pdf_extract::output_doc` 按页输出纯文本，再做**汉字间空格收起**：仅当空格两侧都是 CJK 字符时删除（逐字定位的 PDF 会在每个汉字之间插空格），英文单词之间的空格保持原样。
  - **DOCX**：按文档顺序遍历正文节点的段落与表格（行 → 单元格 → 段落；嵌套表格递归），保留阅读顺序（PRD F-03-02）。页眉页脚、文本框、修订删除内容、批注不取；连续空行压成一个。
  - **定位**（`locate_quote`）：`source_quote` 与原文各自去掉全部空白后匹配，返回原文中的 UTF-8 字节区间；多次命中取第一处；引文超过 2000 字或全为空白视为未命中。这是 `upsert_profile_items` 生成 `source_ref` 的唯一依据（ADR-027）。
  - **上传顺序**（`resumes::service::upload`）：文件名 → 大小 → 解析（阻塞线程池）→ 取版本号并入库 → 落盘（原件 + UTF-8 文本两份）→ 审计 `resume.upload`。解析失败不做任何写入；**先入库再落盘**是为了让同方向并发上传拿到不同版本号、文件名不互相覆盖，落盘失败则删除刚插入的记录。
- **验证**（M2 S1，2026-12-05；用户提供的真实中文简历样本，目录不入库，这里只记统计量）：PDF 151,684 字节 → 2,916 个非空白字符、CJK 占 62.0%、U+FFFD 0 个、179 ms；Markdown 6,873 字节 → 2,791 个非空白字符、CJK 占 53.8%、U+FFFD 0 个。终端节选人工核对：中文可读、段落顺序正确，**未启用备选 (a)**。DOCX 没有真实样本，只用合成夹具（段落 + 表格）验证了遍历顺序。
- **错误分类**：加密 → 422 `PARSE_FAILED{reason:"encrypted"}`；无法解析 → 422 `PARSE_FAILED{reason:"corrupt"}`——两者都**不入库、不落盘**。扩展名不支持 / 超过 10 MiB → 400 `VALIDATION`（`details.field = "file"`，`reason = unsupported_format | too_large`）。非空白字符 < 20（扫描件、空文档）→ 仍入库并标 `needs_ocr`，不自动解析，界面提示改传文本版（OCR 为 P1）。
- **后果**：`backend/examples/resume_probe.rs` 保留为不进产品的探针（只打印统计量与终端节选，不写文件）。测试全部用内存合成夹具：`lopdf` writer 生成 ASCII PDF（含加密变体）、`docx-rs` writer 生成含段落与表格的 docx、`encoding_rs` 生成 GB18030 字节。**缺 `ToUnicode` 的 PDF 仍会乱码且无法可靠检测**（§16）：Agent 抽取结果会明显变差，用户可在「查看原文」里发现后改传文本版。
- **未选原因**：(a) 文本提取要自行处理编码与段落重建，而 (b) 在真实样本上一次通过，没有理由更换；(c) 引入外部运行期依赖。
- **PRD**：F-03-01、F-03-02、§6.6、AC-03-1。

### ADR-027 M2 实现决策：评估独立写工具、`source_ref` 服务端定位、`get_profile` 只出已确认项、去抖重评

- **背景**：PRD v0.10 的 M2 范围（F-03 / F-05 / F-06-02）落地时有六处需要落定：匹配分析如何持久化（F-05-04 为 P1）；Agent 自报的 `source_ref_json` 是否可信；评估与画像能引用哪些档案项；档案变更后的全库重评如何触发（ADR-013 方案 b）；候选列表的读接口；`evidence` 模块是否随 M2。
- **候选**：(1)(a) 把评估挂在 `set_candidate_status` 上；(b) 独立写工具 `save_job_assessments`。(2)(a) 信任 Agent 传入的 `source` / `source_ref_json`；(b) MCP 只收简历来源，`source_quote` 由服务端定位，手动 / 对话来源走 REST。(3)(a) `get_profile` 返回全部档案项并标注状态；(b) 只返回已确认项。(4)(a) 每次确认的请求里同步重评；(b) 去抖调度器（ADR-013 修订）。(5)(a) 界面与对话各自取数；(b) 新增 `GET /api/candidates` 与既定的 `list_candidates` 对等。(6)(a) `evidence` 随 M2；(b) 顺延 M3。
- **决定**：(1)(b)、(2)(b)、(3)(b)、(4)(b)、(5)(b)、(6)(b)。
  1. **`save_job_assessments` 是独立写工具**（每批 ≤ 20 条、一张票据、一次确认）：非候选岗位的匹配分析同样需要保存，挂在候选工具上会丢。**工具总数 31 → 32 = 16 读 + 16 写**；M2 共注册 18 个（§9.4）。评估写入 `jobs.agent_assessment_json` 并经 `JobDetail.agent_assessment` 下发到 REST 详情、`get_job` 与岗位抽屉；**不影响粗评分、排序与采集**（PRD §10-5）。
  2. **`upsert_profile_items` 只收简历来源**：参数是 `resume_id?`（缺省最新版本）+ `items[]{kind, label, detail, proficiency?, source_quote}`；`source_ref {resume_id, version, start, end}` 由服务端用 `locate_quote` 在该版本提取文本里定位生成，定位不到的项**逐条拒绝、部分接受**（§7.8）。缺省 `resume_id` 在预览与重放的参数规范化阶段解析为具体 id 并进入指纹，保证确认卡与执行指向同一简历版本；若期间上传了新版本，原始省略参数的重放返回 `CONFIRMATION_MISMATCH`，预览返回的具体 id 参数仍可用于已批准的版本。PRD v0.10 §4.2 原写的 `source` / `source_ref_json` 入参作废（PRD v0.11 已同步）。
  3. **`get_profile` 只返回已确认项**，每项带 `ref: "[P-<id>]"`；评估的 `covered` 由服务端校验必须指向**仍然已确认**的项（AC-05-2）。待确认 / 已拒绝项只在界面上可见，Agent 读不到。
  4. **重评走去抖调度器**（ADR-013 修订、§7.8），不在确认请求里同步重评。
  5. **新增 `GET /api/candidates`**，与 `list_candidates` 共用 `candidates::list`（排序 `updated_at DESC, job_id DESC`），界面与对话看到同一份列表。
  6. **`evidence` 快照与 `scoring::profile_summary` 顺延 M3**：证据快照只服务定制简历；M2 只落地 `profile::summary`（技能 / 年限 / 学历）供粗评分与摘要接口使用。AC-07-x 随 M3（§14.4）。
  - **顺带落定的细节**：非法候选迁移 → 400 `VALIDATION`（带 `from / to / reachable`），计划初稿写的是 422；`set_candidate_status` 一次只处理一个岗位（`job_id` + `note?`），票据按岗位区分，同动作不同岗位的确认卡互不取代；档案游标为 `"<kind>|<id>"`；合并 / 拆分产出新的待确认项并删除源项（§10.7）。
- **未选原因**：(1)(a) 丢掉非候选岗位的分析；(2)(a) 「每项可定位来源」（AC-03-3）将失去意义，Agent 自报的偏移无法核对；(3)(a) 待确认项混入画像会让粗评分与评估引用未审阅的内容（AC-03-2）；(4)(a) 连续确认时阻塞请求，并与采集争用单连接；(5)(a) 两份列表口径迟早不一致；(6)(a) 证据快照在 M2 没有消费者。
- **后果**：PRD §4.2 的工具表与总数、§8 的冒烟断言随之为 32 个；`[P-n]` 在合并 / 拆分后可能悬空，界面点击时提示「已被合并或删除」（§16）；对话确认项的 UI 入口仍随 M3。
- **PRD**：F-03-02、F-03-03、F-03-07、F-05-02 ~ F-05-04、AC-03-2、AC-03-3、AC-05-1 ~ AC-05-3、§4.2、§10-5。

### ADR-028 M3 实现决策：每岗位一份建议草案 + 独立审阅层、编辑后必须重新绑定、`reviewed` 建议为前提、REST 未变块豁免、MCP 严格校验

- **背景**：PRD v0.11 的 M3 范围（F-07-01 ~ F-07-05、F-04-08）落地时有八处需要落定：建议草案的身份与版本；界面审阅结果存在哪里、Agent 如何拿到最新决定；用户编辑建议文本后风险如何处理；「我确认这段经历属实」如何把 `needs_confirmation` 变成可接受；定制简历生成的准入条件；界面编辑保存时证据如何处理（AC-07-5 与 AC-07-6 的张力）；MCP 与 REST 的校验是否一致；对话来源档案项与固定岗位的边界。`resume_suggestions` / `tailored_resumes` 两张表与 `EVIDENCE_*` / `REV_CONFLICT` 错误码自基线就位但从未被使用（ADR-027 第 6 条顺延到本里程碑）。
- **候选**：(1)(a) 每次保存追加一份新草案；(b) 每岗位一行、重新保存即新版本。(2)(a) 把 `decision` 写回 `items_json`；(b) `items_json` 只由 Agent 写，审阅层单独放 `decisions_json`。(3)(a) 编辑文本时把风险持久降为 `needs_confirmation`；(b) 不改风险，只让该条的评估失效，接受前必须重新绑定。(4)(a) 允许 Agent 直接 `upsert_profile_items` 写对话来源项；(b) 只由界面经既有 REST 建档（`source = conversation`、`source_ref` 指向会话消息）→ 确认 → `rebind`。(5)(a) 只要建议存在就能生成；(b) 必须 `reviewed` 且 `suggestion_revision` 等于当前版本。(6)(a) REST `PUT` 与 MCP 一样全量严格校验；(b) 与上一版完全相同的块跳过校验。(7)(a) REST 与 MCP 各写一套校验；(b) 单一入口 `evidence`，两条入口只做参数解析。(8)(a) `pinned_job_id` 继续只拼进消息文本；(b) 同时作为结构化参数由服务端校验方向。
- **决定**：(1)(b)、(2)(b)、(3)(b)、(4)(b)、(5)(b)、(6)(b)、(7)(b)、(8)(b)。
  1. **每方向每岗位一份建议草案**，按 `(project_id, job_id)` 查找；`save_resume_suggestions` 再次保存即 `revision + 1`、`items_json` 整体替换、`decisions_json` 置空、`status` 回到 `draft`。`suggestion_item_id` 由服务端按提交顺序分配 1..n，只在 `(suggestion_id, revision)` 内稳定（界面显示 `S<n>`），重新生成即换新编号（AC-07-7）。表上没有 UNIQUE 约束，「查找 + 写入」放在同一个 `with_conn` 临界区内完成；**不加迁移**。
  2. **审阅层独立于草案**：`items_json` 由 Agent 写入后在本版本内不再改动；界面写入 `decisions_json`（§10.2），生效值 = 审阅层覆盖 ?? Agent 原值。Agent 生成正文前必须用 `get_resume_suggestions` 重读，服务端在保存正文时再按当前库校验一遍——未重读或重读后决定又变化，保存都会失败。
  3. **编辑文本不持久降级风险，而是让评估失效**：保存编辑只写 `pending + edited_text`；`evaluated_text_hash` 仍是原评估的文本哈希，接受该条 → 422 `EVIDENCE_STALE{reason: text_changed}`。重新绑定（`rebind`）换上已确认档案项、把风险重评为 `safe`、哈希更新为当前生效文本，并把决定**重置为 `pending`**，要求用户重新明确接受。计划初稿里的「编辑后风险降为 `needs_confirmation`、同单批准 → 400 `edit_requires_rebind`」作废：持久降级会让 Agent 原本的 `safe` 评估被界面悄悄改写，且无法区分「评估过但文本变了」与「从未评估过」。`avoid` 永远不可接受，也不能借重新绑定变成可接受。
  4. **审阅决定整单原子**：`PUT /api/suggestions/:id/decisions` 把「已有审阅层 + 本次提交」合并后校验，任何一条 `approved` 不满足条件（评估有效、≥ 1 个绑定、绑定仍全部已确认）则整单不写；`revision` 不符 → 409 `REV_CONFLICT`。
  5. **对话来源档案项只由界面经 REST 创建**：`POST /api/profile/items` 对 `source = conversation` 要求非空 `source_ref.pi_session_id` 与 `message_id`，服务端不校验会话归属、其余字段原样保存（既有 M2 接口，未改）。「我确认这段经历属实」= 建档（待确认）→ `confirm` → 用新档案项 `rebind` → 用户接受。Agent 没有写对话来源项的工具，避免模型自报「用户已确认」。
  6. **定制简历以 `reviewed` 建议为前提**：未审阅 → 422 `EVIDENCE_NOT_CONFIRMED{reason: not_reviewed}`；`suggestion_revision` 不等于当前版本 → 422 `EVIDENCE_STALE{reason: revision}`；岗位不同 → 400。每方向每岗位一份，已存在时必须带 `expected_revision`（缺 → 400 `required`，不符 → 409；没有简历却带了 → 400 `not_found`）。文件名 `<resume_id>-<safe公司>-<safe职位>-resume.md` 只在首次保存时确定，之后的覆盖与界面保存沿用（岗位改名不影响已生成的文件）；`file_path` 相对 `HOME` 存储；首次落盘失败即删除刚插入的行，已有记录写失败不回滚数据库（返回错误，下一次保存会重写）。
  7. **REST `PUT` 豁免未变块，MCP 始终严格**：`validate_content_blocks(…, prev)` 对与上一版完全相同的块（`block_id, kind, text, profile_item_ids, suggestion_item_id`，绑定不计顺序、位置不计）跳过校验——它们的证据在上一版保存时已经冻结（AC-07-6），否则档案项事后转为待确认会让一次只改标题的保存也被拒。其余块严格校验（AC-07-5）。Agent 经 MCP 保存时 `prev = None`：Agent 是重新生成，不享有界面的冻结豁免。界面编辑了建议来源块的文本时，编辑器自动把该块转为档案绑定块（去掉 `suggestion_item_id`）；服务端对未转换的情况返回 `EVIDENCE_STALE{reason: text_hash}`。`content_hash` 始终由服务端重算，客户端传入的值被忽略。
  8. **校验只有一个实现点**：`evidence` 模块（§10.6）是纯逻辑，`mcp::tools::resumes` 与 `api::rest::{suggestions,tailored}` 都经 `resumes::suggestions` / `resumes::tailored` 调用它；MCP 的规范化参数就是票据参数（小写化枚举、排序去重 id、规范化文本、缺省补空桶），预览与重放共用同一函数，保证指纹一致。全部校验在预览阶段完成，非法输入不出票。票据键 `(action, project_id, job_id)`，同岗位的第二个预览取代上一个。
  9. **固定岗位同时走文本与结构化参数**：消息末尾追加 `[岗位 #id] 公司 · 职位 · 城市 · 薪资`（空字段跳过），并以 `pinned_job_id` 调 `POST /api/agent/prompt`；服务端比对 Pi 当前方向，不属于或不存在 → 404 且不下发（不区分两种情况）。
  - **顺带落定的细节**：`jd_requirements` 可省略（MCP 缺省补成三个空桶），每档 ≤ 20 条、每条 ≤ 500 字；`jd_quote` 与 `jd_requirements.*.quote` 先折叠空白再逐字核对；`ProfileItemRepo::get_many` 按方向查询，「其他方向的 id」与「已删除的 id」不可区分，统一报 `EVIDENCE_CROSS_PROJECT`；审阅页「继续」按钮直接发送 `/skill:tailor-resume 审阅已完成，请为岗位 #<id> 生成定制简历`（有未保存改动或没有已接受条目时禁用），不在后台触发；`save_resume_suggestions` / `save_tailored_resume` 成功时只跟踪实时看到的工具运行（历史消息重放出来的不算），用户停留在聊天页才自动切到对应标签，其他页面只出提示，由工具卡片进入，不打断当前操作；M2 遗留的 `ToolEnvelope` 把预览字段放在 `data` 里的问题一并修正（预览字段回到顶层）。
- **未选原因**：(1)(a) 同一岗位多份草案让「审阅哪一份」变得含糊，票据与重读都要再带一个版本维度；(2)(a) Agent 重写条目会抹掉用户决定，且无法区分原文与编辑；(3)(a) 见上；(4)(a) 模型可以绕过用户直接写入「已确认」事实，违背 AC-07-1 的「用户确认」前提；(5)(a) 一条都没审就能生成正文，`needs_confirmation` / `avoid` 的拦截只剩服务端校验，用户失去审阅环节；(6)(a) 与 AC-07-6 冲突（见上）；(7)(a) 两套规则必然漂移，REST 与 MCP 的结果不再一致；(8)(a) 模型仍要自己从文本里读岗位 id，方向校验无从做起。
- **后果**：PRD §4.2 / §4.5 / §5.2 按 v0.12 同步；工具目录 23 个（`resumes` 组至此完整），`tests/mcp_tools.rs` 与 `pi_smoke` 断言 23；没有新迁移、没有新 WS 事件、sidecar 与 desktop 未改。未做的 P1：PDF / DOCX 导出、F-07-06、OCR。遗留：`tailored_resumes` 的写文件与数据库不在同一事务里（已有记录写失败时 `content_md` 已更新而文件是旧的，下一次成功保存会重写）；真实模型是否按技能规则标注风险、是否在生成前重读，未经自动化验证（§14.2 M3 表 #8–#11）。
- **PRD**：F-04-08、F-07-01 ~ F-07-05、AC-07-1 ~ AC-07-8、§4.2、§4.5、§5.2、§2.4 场景 B。

### ADR-029 M4 实现决策：两条通道并列为正式通道、手写 WebSocket 客户端转正、节流键在尝试点才写入、只读探针先行

- **背景**：PRD §3.9 的 M4（F-10-01 ~ F-10-11、F-09-08 / 09）落地时有十一处需要落定：wss 握手用哪个客户端；MQTT spike 未实跑时消息通道怎么定；页面输入框消息通道是否提前；✱ 选择器未经真实页面校验怎么固化；界面起票的执行路径；节流预占何时写入、尝试点之前的失败如何留痕；`already_*` 在哪一步判定、要不要开尝试行；点击之后还做不做身份核对；无法识别的 MQTT 下行怎么归类；熔断只在哪些情况触发；待核对补录是否二次核验。三张表与全部错误码自基线就位，**不需要迁移**。
- **候选**：(1)(a) `tokio-tungstenite::connect_async`；(b) 把 spike 里手写的 WebSocket 客户端提升为生产 `zhipin::ws`。(2)(a) spike 实跑通过前只做页面通道；(b) MQTT 与页面两条通道都做成正式通道，默认通道按 PRD。(3)(a) 页面输入框消息通道维持 P1；(b) 提前为正式通道。(4)(a) 选择器直接写死、人工验收时再改；(b) 先交付只读探针，由用户以真实登录态跑一遍并回传 JSON。(5)(a) 界面起的票也让 Agent 重放执行；(b) 界面批准后直接经 REST 执行。(6)(a) T1 同时写节流键、失败即退还；(b) T1 只落 `reserved` 行，节流键到 T2 才写。(7)(a) `already_*` 一律开一条 `released` 尝试行；(b) 能在本地判定的在 T1 之前直接返回、不开尝试行。(8)(a) 点击之后再核对一次页面身份；(b) 只在第一次点击之前核对。(9)(a) 看不懂的 MQTT 下行按拒绝处理；(b) 按「结果未知」处理。(10)(a) 熔断条件从宽（点后任何页面异常都熔断）；(b) 只限矩阵列明的几种明确信号。(11)(a) 补录「已发送」时再拉一次平台核验；(b) 以用户判断为准。
- **决定**：(1)(b)、(2)(b)、(3)(b)、(4)(b)、(5)(b)、(6)(b)、(7)(b)（需要先看平台的除外）、(8)(b)、(9)(b)、(10)(b)、(11)(b)。
  1. **`zhipin::ws` 手写 WebSocket 客户端**：`tokio-tungstenite::connect_async` 在服务端不回显 `Sec-WebSocket-Protocol` 时以 `NoSubProtocol` 失败，而 BOSS 的 `wss://ws.zhipin.com/chatws` 是否回显未经实测。生产客户端自己发握手请求并解析响应头，把回显的子协议当作可选信息；`wss://` 用 `tokio-rustls`（只开 ring，不引入 aws-lc-rs）+ `webpki-roots`，`ws://` 仅供测试。这两个 crate 由 dev-dependencies 移入 `[dependencies]`（§2.1 的「不新增 crate」偏差即此一处）；`tokio-tungstenite` 不带 TLS，只留给 CDP 与测试里的回环服务端。
  2. **两条通道并列**：`send_greeting` 默认 `page`、`send_message` 默认 `mqtt`，`channel` 进入票据指纹与预览；`exchange_wechat` 只有页面通道。通道只决定尝试点与核验方式（§10.2），其余 L1–L8 防护完全共用。尝试点之前的失败之后用户可以换通道重新预览；**尝试点之后不重试、不换通道、不退还预占**（F-10-06）。
  3. **页面输入框消息通道提前为正式通道**：自己的尝试点 `message_send_click`；写脚本没有返回「已发送」时按 `unverified` 处理（预占保留）；核验同样走平台历史的精确匹配。
  4. **只读探针先行**：`POST /api/dev/page-probe` 只在 `BOSSAGENT_DEV=1` 的构建里注册，只点岗位卡片、不点「立即沟通 / 发送 / 换微信」，报告只含选择器命中数、URL 与长度，不含 Cookie 与消息文本。附录 D 的 ✱ 选择器在探针结论回写前都是多候选兜底的未实测项。
  5. **界面起票直接执行**：界面经 REST 预览起票、批准后由 `POST …/execute` 执行；服务端 `confirm::consume_ui` 与 Agent 重放共用同一套校验（来源、方向、岗位、动作、参数指纹、状态），请求体重传同一份规范化参数。REST / MCP 分别签 `origin = ui / agent`，交叉消费为 409 且票据保持原状态。前端以票据 origin 决定直接执行还是通知 Agent，内存登记只作参数缓存，刷新后从票据 preview 水合。Agent 起的票仍由 Agent 重放（ADR-015 不变）。两条入口共用同一个 `PlatformWriteExecutor`。
  6. **预占分两步落**：T1 只写 `reserved` 尝试行（含 `reservation_json`），节流键在 T2 与 `attempted` 同一事务写入；因此尝试点之前的任何失败只需把尝试行标 `released`，不存在「退还」。补录「未发送」时按 `reservation_json` 记录的旧值精确回退，且只回退本次这一条。
  7. **`already_*` 的判定位置**：`already_sent`（消息）只看本地行，在预览与 T1 之前判定——预览直接返回 `requires_confirmation = false` 与 `outcome`，不发票据、不开尝试行。招呼 / 换微信的 `already_greeted` / `already_exchanged` 必须先看平台（好友列表、页面按钮文案、交换卡片），所以在 T1 之后、尝试点之前判定，落一条 `released` 尝试行，同时把会话行补齐（已招呼 / 已交换）。
  8. **页面身份只在第一次点击之前核对**：点前明确不一致 → `released + BOSS_ACCOUNT_MISMATCH` 并熔断该动作的主 scope；探针没有结果按本地错误处理、不熔断。点击之后不再读页面身份，结局只由核验决定（§11.6 的身份行因此只列「尝试点之前」）。
  9. **MQTT 下行只认一种拒绝**：protobuf `type = 1`、业务码非零且不含消息负载才是 `Rejected` → `completed + rejected` 并熔断 `send`；PUBACK 缺失 / 迟到 / 不匹配、断连、看不懂的报文一律 `Unknown` → `needs_manual_review + unverified`，不熔断、不重发。
  10. **熔断条件只有三种**：平台写落在安全验证页（按矩阵决定 scope）；MQTT 下行的明确拒绝码；页面身份与绑定账号不一致。`unverified`、`COOKIE_*`、`LOGIN_REQUIRED`、`CDP_PORT_IN_USE`、`PLATFORM_UNAVAILABLE`、账号核对未完成都不熔断。熔断状态存 settings（`breaker.<scope>.*`），重启不自动解除。
  11. **补录以用户判断为准，但不覆盖更权威或更新的事实**：`resolve(verified)` 不再二次核验，只推进尝试行、消息行、会话行并尽力刷新一次会话；已有更晚交换时间时不回退。`resolve(not_sent)` 回退本次预占、消息行标 `not_sent`；消息若已被平台历史核验则返回 409 并保持待核对、不退款。换微信只撤回当前最新点后尝试留下的 `unverified`：存在更晚且已越过尝试点的 exchange 记录或已有交换事实时，旧补录只终结自己的 attempt，共享会话状态保持不变；较新的点前 `released` 行不阻碍清理。成功的补录写审计 `attempt.resolve`。
  - **顺带落定的细节**：招呼文本是服务端常量 `DEFAULT_GREETING_TEXT`，两种通道的预览参数与票据指纹都带它——MQTT 通道把它作为 PUBLISH 正文，页面通道点击的是平台原生的「立即沟通」按钮（文本只用于预览展示与 `text_sha256`）。`platform_write_attempts.result` 统一用 `verified`，核验方式记在 `detail_json.verify`。`chat_messages.content` 对平台写入的行先存空串，核验或历史同步认领后才写入脱敏文本。ChromeDriver 由应用拉起（只带 `--port` 与 `--allowed-ips=127.0.0.1`，子进程环境只保留白名单）；端口上已有外部 chromedriver 时直接沿用、退出时不结束；大版本是否与 Chrome 一致只在环境检测里提示，不阻止附加。「在浏览器中查看」只调用 CDP 的 `Target.getTargets` / `createTarget` / `activateTarget`，同方向页面写进行中不占锁、不新开标签。工具目录 28 = 14 读 + 14 写，余下 4 个属于 M5 的 `interviews`。
- **未选原因**：(1)(a) 把生产可用性押在一个未经实测的握手细节上；(2)(a) 用户已决定不阻塞——MQTT 不可用时页面通道本来就是默认的招呼通道，消息也可以切到页面通道；(3)(a) 没有页面消息通道时 MQTT 一旦不可行，F-10-03 就没有退路；(4)(a) 选择器错了只会在真实点击时才暴露，而 M4 的原则是真实点击只留给人工验收；(5)(a) 界面发起的写要绕一圈 Agent，等待时间与失败面都变大；(6)(a) T1 就写节流键会让每个点前失败分支都要记得退还，漏一处就白占用户额度；(7)(a) 能本地判定的重复发送再留一条尝试行只会稀释审计；(8)(a) 点击已经发生，再读身份也撤不回，只会拖慢核验；(9)(a) 把未知误判成拒绝会错误地熔断用户的发送通道；(10)(a) 从宽熔断会让网络抖动把通道锁死；(11)(a) 需要补录的场合平台侧已经说不清，再核验一次通常还是 `unverified`。
- **后果**：PRD §3.9 / §3.10 / §5.2 按 v0.13 同步；新增 5 个 MCP 工具与 `hr-communication` 技能，`tests/mcp_tools.rs` 与 `pi_smoke` 断言 28；新增任务流事件 `attempt.update` / `breaker.tripped` / `breaker.reset` 与 Agent 流事件 `conversation.update`，`task.snapshot` 多出 `breaker` 与 `active_attempt`；没有迁移，sidecar 与 desktop 未改。未做的 P1：F-07-06、Selenium Manager、完整设置 UI。遗留：MQTT 握手变体、PUBLISH 的真实应答形态、✱ 选择器与「交换卡片」的报文标记都未在真实平台上看过（§16、附录 D）；真实 chromedriver 的拉起与窗口置前未经自动化验证（§14.2 M4 表 #10–#13）。
- **PRD**：F-09-08、F-09-09、F-10-01 ~ F-10-11、AC-09-5、AC-10-1 ~ AC-10-25、§4.2、§4.5、§5.2、§9。

### ADR-030 M5 实现决策：多段回合条目与顺序前提、题号由服务端分配、创建与完成只走 MCP 两段确认、报告对照库内事实校验且总分由 Rust 计算、快捷动作写系统行、重启不中止面试、转入简历建议只发提示词

- **背景**：PRD §3.8 的 M5（F-08-01 ~ F-08-07、AC-08-1 ~ AC-08-9）落地时有十二处需要落定：扩展交来的回合条目是什么形状；题号由谁分配；首题之前的用户消息与回答末尾的岗位引用行怎么处理；落库写在哪一层；面试的创建与完成走哪条入口、REST 要不要提供端点；`outline` 给谁看；报告在什么时候校验、总分信谁的；快捷动作要不要在问答里留痕；捕获写入要不要拿面试锁；Pi 重启 / 应用关闭要不要中止面试；「转入简历建议」由谁写草案；报告路径存在哪里。`interview_sessions` / `interview_messages` 两张表与部分唯一索引自基线就位，只缺报告路径一列。
- **候选**：(1)(a) 沿用 ADR-006 的单类型条目，一条消息只能是一种类型；(b) 条目升级为多段 `{version, text, segments[]}`，由独立的纯 ESM 解析器产生。(2)(a) 题号取模型标记里的 N；(b) 服务端分配：`max(库内最后题号 + 1, 标记里的 N)`。(3)(a) 所有用户消息都记为 `answer`；(b) 首题之前的不记，回答末尾的岗位引用行先剥离。(4)(a) 落库写在路由器里；(b) 路由器保持纯函数，只在 `apply_effects` 里落库（与 `session_store::sync` 同一处）。(5)(a) 创建 / 完成同时提供 REST 端点与 MCP 工具；(b) 只走 MCP 两段确认，REST 只有列表、详情、快捷动作、放弃与转入简历建议。(6)(a) `outline` 也回给界面；(b) 只回给 Agent。(7)(a) 报告只在 consume 时校验、总分取 Agent 传入的值；(b) 预览与 consume 用同一套库内事实核对，总分由 Rust 按方案权重计算。(8)(a) 四个快捷动作都写一行；(b)「提示」「跳过」写 `role = system` 行，「下一题」「结束面试」只发提示词。(9)(a) 捕获写入也拿 `interview_lock`；(b) 捕获不拿锁，只有创建 / 完成 / 中止 / 快捷动作串行。(10)(a) 重启 Pi 时顺带中止 active 面试；(b) 重启、关闭应用、崩溃、启动对账都不中止。(11)(a) `to-suggestions` 由服务端直接写入建议草案；(b) 只校验前提并向 Agent 发一条固定岗位的提示词，草案仍由 Agent 经 `save_resume_suggestions` 生成。(12)(a) 报告路径每次按规则推导、不入库，并一并实现 `agent::extension_ui`；(b) V3 迁移加 `report_path` 列存相对 `<HOME>` 的路径，`extension_ui` 顺延。
- **决定**：(1)(b)、(2)(b)、(3)(b)、(4)(b)、(5)(b)、(6)(b)、(7)(b)、(8)(b)、(9)(b)、(10)(b)、(11)(b)、(12)(b)。
  1. **多段回合条目，解析器独立成文件**：`resources/pi-extensions/interview-turn.mjs`（纯 ESM、零依赖）导出 `parseInterviewTurn`，把一条助手消息按 `【第N题】`（N 为 1–3 位数字）/ `【追问】`/ `【提示】`/ `【点评】` 拆成段落——每个标记开启一段、到下一个标记为止，首个标记之前的非空文本是 `summary`，正文为空的段丢弃；没有任何标记 → `null`，这条消息按普通助手文本处理。条目 `{version: 1, text, segments: [{kind, text, question_no?}]}`，`text` 是规范化（换行统一、去首尾空白）后的全文。随包扩展与测试里的 mock Pi 导入同一个文件：`bossagent.ts` 用相对导入 `./interview-turn.mjs`，Pi 1.6.1 的加载器可以解析（`pi_smoke` 实机验证）；Node 单测与 Rust 的 `capture::parse_turn` 契约测试共用 `backend/tests/fixtures/interview-turn.json`。Rust 侧校验条目形状（版本、段落类型、正文非空且必须是 `text` 的子串——解析器只能切分原文、不能无中生有；题目段必带正整数题号，非题目段不得带题号），不合法即忽略。
  2. **顺序前提**：Pi 先通知扩展、再通知 RPC 订阅者，所以 `bossagent.interview_turn` 条目先于同一条 assistant 消息的 `message_end` 到达 Rust（已对照 Pi 1.6.1 的 `agent-session.js` 核实）。`PiEventRouter` 收到合法条目时「上膛」，下一条 assistant `message_end` 把它取走并产出 `Effects::interview = Some(Captured::Turn)`；`agent_settled` 与 `reset_session` 清空上膛回合，陈旧条目不能跨回合泄漏。扩展钩子只拆完整的面试官消息（`stopReason` 为 `aborted` / `error` 的半截回合不算题目）。若将来顺序翻转，带标记的消息会被记成 `summary`（内容不丢、只是不计数）——`npm run check:pi` 钉住 1.6.x，升级 Pi 时复核；**不做顺序翻转的兜底**。
  3. **一次事件最多一条待落库文本**：`Effects::interview` 是 `Option<Captured>`（`Turn` / `Summary` / `Answer` 三选一），不是三个独立的 effect 字段。未上膛且文本非空的助手消息 → `Summary`；非系统类的用户消息 → `Answer`（系统类沿用 `is_system_prompt`：`/` 开头的斜杠命令与 `[BossAgent` 开头的界面提示）。岗位引用行由落库一侧剥离，路由器不动文本。
  4. **落库在 `apply_effects`**：与 `session_store::sync` 同一处，是「路由器不做 I/O」的既有豁免。路由循环在处理下一条事件前 `await` `apply_effects`，所以同一回合里用户消息先于面试官回复到达时，落库顺序不会颠倒。每次落库先查 `active_for_session(project_id, 当前 Pi 会话 id)`——没有匹配的 active 面试直接返回；当前会话 id 未知（Pi 不在这个方向上或还没有会话）也跳过。落库出错只记日志，绝不让 Pi 事件循环失败。
  5. **题号由服务端分配，只前进不后退**：`question` 段取 `max(库内最后题号 + 1, 标记里的 N)`，同一条目里其后的段落挂在这个题号上；没有 `question` 段的条目与普通发言挂在库内最后题号上（首题之前为 0）。模型重复标「第1题」时库内得到下一题，模型跳号标「第5题」时库内跟到第 5 题。存入库的 `content` 不含 `【…】` 标记。`asked` 是有 `question` 行的题号数、`answered` 是有 `answer` 行的题号数，所以「跳过」不减少 `asked`（AC-08-1 的口径）。
  6. **首题之前不记回答、引用行剥离**：用户消息只在库内已有题目（最后题号 ≥ 1）时才写 `candidate / answer`——「开始吧」「帮我准备面试」这类开场对话不会污染第 0 题；末尾的岗位引用行（最后一行匹配 `^\[岗位 #(\d+)\] (\S.*)$`，与 `web/src/chat/pinned.ts` 的 `splitTrailingPinned` 同一规则）先去掉，剩下的正文为空则不写。
  7. **创建与完成只走 MCP**：REST 没有创建 / 完成端点，两个写都是通用的 Agent 两段确认（票据规则见 §8.5），没有 `ui` 来源的票。`create_interview` 的规范化参数由 `plan::parse_create_input` 把关并经 `plan::create_params` 生成，**票据指纹取这份完整参数（含 `outline`）**；预览里的 `params` 另给一份不含 `outline` 的精简展示，重放必须用原参数——只改 `outline` 的主题也会 409 `CONFIRMATION_MISMATCH{params_changed}`。`finish_interview` 的票据参数是 `{interview_id, report_json}`（`Report::to_value` 的规范化形态），Agent 传入的 `total_score` 不是票据参数、被忽略。
  8. **绑定 consume 时的 Pi 会话**：`interviews::current_session_id` 只看 Pi 快照的方向与会话 id、不看 Pi 状态（Agent 正是在流式输出里调用工具的）；创建与预览都要求它已知，否则 503 `PI_UNAVAILABLE`——对别的方向的 token，这个 503 先于岗位查找的 404。同一会话重复创建在预览与 consume 各查一次（`interviews::create` 的「先查后插」由部分唯一索引兜底：SQLite 的报错文本只带列名，由仓库层辨认索引名后映射为 `INTERVIEW_ACTIVE`）。`finish_interview` 的 consume 先用 `interviews::job_id_of` 取票据的岗位作用域（面试不属 token 方向 → 404，先于票据检查），再消费票据、`announce_resolved`，最后才进领域函数——所以领域校验失败（如 `asked_changed`）时票据已被一次性消费。
  9. **`outline` 只回给 Agent**：REST 详情、`create_interview` 的返回值与预览、确认卡片都只给 `dimensions` 与 `based_on_resume`；完整 `plan_json`（含 `outline`）只经 MCP `get_interview` 返回——Agent 的上下文被压缩后要靠它继续出题。
  10. **报告在预览与 consume 各校验一次，总分由 Rust 计算**：`validate_report` 是唯一的实现点，预览（出票前）与 consume 各调用一次，对照库内事实：维度与方案一一对应、逐题点评与已问集合一一对应、`answer` 证据逐字出现在本场任一回答里（空白差异不计）、`profile` 证据是同方向已确认的档案项、`jd_quote` 逐字来自岗位 JD、`not_applicable` 必须给原因（规则与上限见 §6.7）。全部校验在预览阶段完成，非法报告不出票；预览到重放之间又问了题 → consume 时 409 `REV_CONFLICT{asked_changed}`。总分 `round(Σ 权重 × 评分 × 20 / 100)` 由 Rust 按方案计算，**不入库**、读取时重算；预览标题、返回值与 Markdown 里的是同一个值。
  11. **先写文件、再置 `completed`**：Markdown 先写 `<工作区>/interviews/<id>-<公司>-<职位>-report.md.tmp` 再改名（与定制简历同一写法），成功后才在一个 `UPDATE … WHERE status = 'active'` 里写入 `report_json`、`report_path` 与 `ended_at`；写盘失败时面试仍是 `active`、不残留临时文件，Agent 可以重试。`report_path` 相对 `<HOME>` 存储，由迁移 V3 加列（与 `tailored_resumes.file_path` 同一做法；M2–M4 都没有迁移）。
  12. **快捷动作的留痕**：`hint` / `skip` 各写一行 `role = system` 的消息（正文是提示词常量，如 `[BossAgent 面试：提示]`；题号取动作时的最后题号），`hint_count` 只数 `kind = 'hint' AND role = 'system'` 的行——面试官随后的【提示】是 `interviewer / hint` 行，不重复计数；`next` / `finish` 不写行。`interview_lock` 持有到 `pi.prompt` 被接受为止，提示没发出去就删掉刚写的系统行（没有发出去的指令不是用户做过的动作）；Agent 正在输出 → 409 `WRITE_IN_PROGRESS`。`kind` 去首尾空白后**区分大小写**。四个动作都不改变 `active`——「结束面试」只是请 Agent 生成报告，完成仍要 `finish_interview` 的票据被 consume。
  13. **捕获不拿 `interview_lock`**：锁串行化创建 / 完成 / 中止 / 快捷动作，v0.14 起也覆盖「转入简历建议」；快捷动作与转入简历建议持锁到 `pi.prompt` 受理，但不持锁等待 `abort` / `new_session` / `switch_session`。捕获写入在一个连接闭包里先查 `active_for_session` 再落行，`set_finished` 与中止都带 `WHERE status = 'active'`，已结束的面试不会被迟到的回合写脏。
  14. **重启不中止面试**：自动中止只有四个触发点（新建会话、切换到别的会话、删除残留 active 面试的非当前会话、切换方向），Pi 重启 / 关闭应用 / 进程崩溃 / 启动对账都**不**动 `interview_sessions`；Pi 重启后以 `--session` 回到同一会话，捕获按 `(project_id, pi_session_id)` 自动接上，题号接着往下编。这是 P1 中断恢复（F-08-07 / AC-08-6）的基础，恢复界面不在 M5（M6 阶段 B 以「只切会话、不重新绑定」的方式补齐，§5.4）。
  15. **「转入简历建议」只发提示词**：`POST /api/interviews/:id/to-suggestions` 先按方向查找面试（不属于该方向 → 404），再校验面试 `completed` 且报告含简历建议（否则 400）、Agent 正运行在这个方向的会话上（否则 503）；**当前 Pi 会话已有 `active` 面试时返回 409 `ACTION_DISABLED`，不下发提示词、不写成功审计**，避免未带 `[BossAgent` 前缀的提示词及后续回复被记成另一场面试的回答 / 总评。校验通过后发一条以 `tailor-resume` 技能为准、末尾带岗位引用行的提示词（`interviews::pinned_line`，与前端 `pinnedLine` 同格式）。服务端不写草案，草案仍只能由 Agent 经 `save_resume_suggestions`（两段确认）生成，M3 的审阅流程不变。接口固定返回 `{disposition: "dispatched"}`，审计里的 `disposition` 是 Pi 的受理结果。
  16. **`agent::extension_ui` 顺延**：随包扩展没有任何发起 `extension_ui_request` 的场景，F-08 的验收项也不依赖它；§5.1 / §6.3 / §9.8 保留它为「规划，未实现」，不排在具体里程碑。
  - **顺带落定的细节**：`InterviewSummary` 带 `pi_session_id`（界面据此只把绑定到当前 Pi 会话的那场当作进行中）；未完成的面试详情 `report = null`；`create` / `finish` 的返回值与 REST 详情同形（只是 `create` 不出 `outline`）；并发中止之后提交报告 → `ACTION_DISABLED`；`list_interviews` 的 `status` 空白视为不过滤；校验错误的 `details.field` 是完整路径（如 `report_json.questions[1].weaknesses[0].evidence[0].quote`），`reason` 给机器可读的原因；`profile` 证据的 `ref` 接受 `12` / `"P-12"` / `"[P-12]"`，入库规范化为 `"[P-n]"`；预览在还有题没回答、报告含简历建议、岗位已有已完成的面试、不基于简历追问时各给一条警告；`pi_smoke` 断言扩展加载后没有 `extension_error`；mock Pi 每次 prompt 从 `mock-replies.json` 顺序取一条脚本回复，带标记的回复先发回合条目再发 assistant `message_end`，一回合里用户消息先于面试官回复到达（回答记在上一回合的题上）；`desktop/package.json` 的 `../resources` 规则加 `!**/*.test.mjs`，解析器的测试文件不随安装包发布。
- **未选原因**：(1)(a)「先点评再追问」是一条消息里的常态，单类型只能二选一，要么丢段落要么逼模型拆成多条；(2)(a) 模型的题号不可靠（重复、跳号、回退），题量与进度不能依赖它；(3)(a) 开场对话会被记成第 0 题的回答，`answered` 与 Markdown 都会被污染；(4)(a) 路由器一旦做 I/O 就不再能纯函数单测，也会与既有的 `session_store::sync` 豁免形成两处落库；(5)(a) 两条入口意味着两套校验，且界面创建的面试没有 Agent 会话可绑定；(6)(a) 逐题主题一旦出现在确认卡片或详情里，用户答题前就能看到题库；(7)(a) 只在 consume 校验会让用户批准一个注定失败的报告，信任 Agent 的总分则等于方案权重不起作用；(8)(a)「下一题」「结束面试」没有对应的用户可见记录，写行只会让问答记录出现莫名的系统行并稀释 `hint_count` / `skip_count` 的口径；(9)(a) 捕获每一行都抢锁，会与一次等待 Pi 接受的 `pi.prompt` 互相拖慢；(10)(a) 重启 Pi 是常态（崩溃恢复、换方向），顺带中止会让一次崩溃吃掉整场面试；(11)(a) 服务端写草案会绕开 M3「草案只由 MCP 生成、审阅层只由界面写」的分工，且服务端没有 LLM，写不出有依据的草案；(12)(a) 岗位卡片在再次采集后可能更新，每次推导路径会与当初写下的文件名不一致；没有调用方的桥只是死代码，还要补 UI 一侧的协议与测试。
- **后果**：PRD §3.8 / §4.2 / §4.3 / §4.6 / §5.2 按 v0.14 同步；新增 4 个 MCP 工具与 `mock-interview` 技能，工具目录 32 = 16 读 + 16 写（规划全量，ADR-002），`tests/mcp_tools.rs` 与 `pi_smoke` 断言 32；新增 Agent 流事件 `interview.update` 与迁移 V3（`report_path`）；sidecar 未改，desktop 只多一条打包过滤规则。未做的 P1：中断恢复界面（M6 阶段 B 补齐）；`agent::extension_ui` 顺延。遗留：回合条目的顺序前提依赖 Pi 1.6.x；真实模型是否守标记协议、是否在出报告前重读、证据引用是否逐字，未经自动化验证（§14.2 M5 表 #12–#14）。
- **PRD**：F-08-01 ~ F-08-07、AC-08-1 ~ AC-08-9、§3.8、§4.2、§4.3、§4.6、§5.2、§8。

### ADR-031 M6 阶段 A 实现决策：Pi 配置导入由用户发起、只读两个文件、只写自管 models.json；诊断包白名单 + 逐行打码；审计键集翻页；不新增 MCP 工具

- **背景**：M6 阶段 A（设置页 / 审计 / 诊断 / Pi 配置导入，PRD F-09-02 / 03 / 05 / 06 / 08）落地时有七处需要落定：「从我的 Pi 配置导入」读什么、写到哪里；源目录里的凭据有字面量、`$ENV` 模板、`!command` 与 OAuth 登录几种形态，哪些可复制；导入要用户确认到什么粒度；诊断包怎么保证不带出密钥与消息明文；诊断包要不要压缩；审计查看器在只增不改的表上怎么翻页；这些能力要不要给 Agent 对应的 MCP 工具。ADR-021 当初把「可选导入」留作 M6 待办，并定下「默认不读写用户 `~/.pi/agent/`」。
- **候选**：(1)(a) 复制整个用户 Pi 目录；(b) 启动时自动同步用户配置；(c) 界面触发的一次性只读复制：只读 `models.json` 与 `auth.json`，由用户逐个勾选 provider，复制进自管 `models.json`；(d) 不做导入，用户在表单里重填。(2)(a) 只导入字面量 Key；(b) 按 Pi 的解析次序分类：`auth.json` 的 Key 优先于 `models.json` 的 `apiKey`，再按 `$ENV` / `!command` / OAuth 区分——模板解析成当前值写入，`!command` 原样复制，OAuth 不可导入。(3)(a) 一步完成：选目录即全部导入；(b) 两步：先预览（只读、可勾选、已存在的可覆盖或跳过），再确认导入。(4)(a) 诊断包打包整个数据目录再靠打码兜底；(b) 白名单取文件，每个文件逐行打码，`agent/pi/`、数据库、简历 / 定制简历 / 面试文件与 Pi 会话根本不进包。(5)(a) 用 deflate 压缩；(b) 仅存储（不压缩）的自写 ZIP 写入器，零运行时依赖。(6)(a) `OFFSET` 翻页；(b) 按 id 倒序的键集翻页（`id < cursor`），多取一条判断是否还有更早。(7)(a) 为诊断导出、配置导入与审计查看各加 MCP 工具；(b) 只走 REST，Agent 没有这些工具。
- **决定**：(1)(c)、(2)(b)、(3)(b)、(4)(b)、(5)(b)、(6)(b)、(7)(b)。
  1. **入口与源目录**：`agent::config_import` 是唯一读取用户 Pi 目录的模块。源目录缺省为用户 Pi 的缺省配置目录 `~/.pi/agent`（**忽略 `PI_CODING_AGENT_DIR`**——那是自管目录的指向），可由请求体的 `source_dir` 指定其它目录；目录必须已存在，自定义目录还不得是自管目录；`models.json` 与 `auth.json` 都没有 → 400 `VALIDATION`（「不是 Pi 的配置目录」）。无论哪种来源，只读这两个文件。
  2. **凭据分类按 Pi 的解析次序**：对源 `models.json` 的每个 provider 节点，先看源 `auth.json` 里该 provider 的 API Key，再看节点的 `apiKey`。没有 Key：内置 provider → `builtin_no_key`（不可导入），自定义 provider（本地服务）→ `none`，可导入；`auth.json` 里是 OAuth → `oauth_login`，不可导入（提示改用 API Key）；`$NAME` / `${NAME}` → `env`，先用凭据自带的 `env` 对象、再用后端进程环境解析，变量未设置 → `env_not_set`（`missing_env` 列出变量名）；`!command` → `command`，**原样复制、从不执行**；其余为 `literal`。provider id 不合法（非字母、数字、`_`、`-`）→ `invalid_id`；节点不是对象 → `invalid_node`；只有 `auth.json` 有 Key 而 `models.json` 没有对应节点 → `custom_no_node`。模板解析规则对照已安装 Pi 1.6.1 的 `provider-composer.js` 实现，并由单测钉住。
  3. **预览只读**：`POST /api/agent/config-import/preview` 不写任何文件（源目录与自管目录都不变）、不审计、不重启 Pi；响应里只有 provider id、节点信息、凭据类型、打码后的 Key（`••••` + 末 4 位）、是否已存在、能否导入与原因。`missing_env` **恒序列化为数组**（空数组也输出）——走查时发现省略空数组会让前端整棵候选列表渲染为空，已改为恒序列化并在契约测试里断言。
  4. **导入全部校验通过才写**：`apply { source_dir?, picks[{id, overwrite?}] }` 先对全部 picks 校验（空选择、重复、未知 id、不可导入 → 400，**合法项也不落盘**），再在 `models.json` 的写锁内把所选节点复制进自管 `models.json`：节点与模型级字段原样，`apiKey` 写解析后的字面量（或源 `auth.json` 的 Key）；自管目录已有同 id 时，`overwrite = false` 计为 `skipped`、`true` 计为 `overwritten`。与设置页表单共用同一把写锁和同一种原子替换，其它 provider 不受影响。
  5. **永不写出的两处**：从不写自管 `auth.json`（导入的 Key 与表单保存的一样只进 `models.json`，ADR-021），从不写用户目录。
  6. **审计与重启**：preview 不审计；apply 审计 `pi.config.import{providers, source_kind, imported, overwritten, skipped}`——只有 provider id、来源类型（`default` / `custom`）与计数，不含密钥、打码值与源目录路径。确有写入（imported 或 overwritten 非空）才重启 Pi，全部跳过时不写文件也不重启。
  7. **诊断包白名单 + 逐行打码**：`GET /api/diagnostics` 同步生成 `application/zip` 附件，文件清单是白名单（见 §9.2）；每个文件逐行打码——JSON 对象 / 数组行先做诊断专用递归清洗再 `mask_text`：直接敏感键沿用 `audit::sanitize` 的布尔 / null 保留规则；对象 `type` 含敏感词时建立敏感上下文，其下通用 `value`（包括 `type=cookies` 的 `items[].value`）同样遮蔽，普通对象里的 `value` 不动；`Bearer <值>` 与 apikey / token / cookie / password / secret / authorization 之后的值一律打码，单双引号键都识别，Cookie / authorization 头的值打码到行尾；同一日志文件用同一个 `LogScrubber` 处理所有行，敏感键停在行尾时让下一行遮蔽其值，保留缩进、引号与尾部分隔符，复杂值保守遮蔽；`settings.json` 剔除 `mcp.external_token_hash` 与 `boss.account_id`；单文件上限 1 MiB、任务日志 256 KiB（保留尾部并加截断标记）、任务日志取最新 50 个（其余只在清单里计数）；审计只记文件名、字节数与被截断的文件名。保存位置由用户在系统「另存为」对话框里决定（主进程不预设保存路径）。
  8. **仅存储的 ZIP**：`zip_store::ZipWriter` 自己写本地文件头、CRC32 查表与中央目录，不压缩、无运行时依赖，同样的输入产出同样的字节；`zip` crate 只作为 dev-dependency 做回读往返测试。日志多为文本且体积小，换来的是零依赖与可预见的生成耗时。
  9. **审计按 id 倒序的键集翻页**：`AuditQuery { project_id, action_prefix, result, before_id }`，`list_page` 取 `id < cursor ORDER BY id DESC LIMIT n + 1`，多取的一条只用来决定 `next_cursor`；`action` 是字面前缀（`LIKE … ESCAPE`，`%` / `_` / 转义符按字面匹配），不裁剪首尾空白。读取不写审计。响应由数组变为 `{items, next_cursor}` 是**破坏性变更**，Web 的 `api.audit.list` 与 `api.test.ts` 同步修改。设置页查看器以排序后的票据 `id:status` 版本触发第一页刷新（resolved 票据仍留在 map 中，不能用 map 大小），并用单调请求代际保证筛选变化、刷新或卸载前的迟到响应不能提交状态；诊断与审计共用该版本。
  10. **设置页的五个键**：节流、CDP 与 ChromeDriver 五个键的输入框放在新的「沟通与浏览器」分区并注明「按 BOSS 账号共享，对所有求职方向生效」；前端补默认值并做与后端一致的范围校验（越界时就地提示且禁用「保存」），保存经 `settings.tryUpdate(patch)` 原地显示后端错误，改了 `chromedriver.*` 就重跑环境检测。`PUT /api/settings` 的可写键不变。
  11. **熔断面板**：并列 `send` 与 `page_write` 两个 scope，原因按词汇（`verify_page` · `page_identity_mismatch` · `account_mismatch` · `publish_rejected:<code>`）本地化并说明影响，未知原因回退显示原文；「解除」先经 `window.confirm` 二次确认。
  12. **桌面下载策略**：`will-download` 对非本应用来源的下载一律取消；本应用来源（`blob:<本应用源>/…` 或本应用源上精确的 `/api/diagnostics`）不调用 `setSavePath`，只经 `setSaveDialogOptions` 给出默认目录与清洗过的文件名，所以始终弹出「另存为」。判定与清洗是不依赖 Electron 的纯函数（`download-policy.mjs`，Node 测试直接覆盖）。应用内 BOSS 登录使用 `session.fromPartition` 的隔离 session，不继承 default session 的处理器，因此每个登录 session 创建后另注册 `will-download` 并无条件 `preventDefault()`；不把 BOSS 源加入白名单，也不调用 `setSavePath`。
  - **顺带落定的细节**：`GET /api/workspace/paths` 只读、不审计，返回 `{home, db, projects, logs, agent_pi, resource_dir}`；「打开数据目录」仍走主进程 IPC 并校验路径在 `BOSSAGENT_HOME` 内；分方向登录状态表的当前方向取 `/ws/tasks` 快照里的实时登录态，其余方向并行经 `GET /api/login-state` 查询；审计动作的文案按前缀分组映射到 i18n 键，未知动作显示原名；诊断包在生成之后才写审计，所以包里的审计尾部不含本次导出。
- **未选原因**：(1)(a) 会把 Pi 会话、扩展状态等一并带进自管目录，范围不可控；(b) 每次启动都读用户目录，与「默认不读」冲突且难以解释何时发生了复制；(d) 已在 Pi CLI 配好模型的用户要重填一遍，而密钥在界面里只能打码显示、无法核对。(2)(a) 只认字面量会让 `auth.json` 里配 Key 的内置 provider 与 `$ENV` 模板都无法导入，而这恰是 Pi 的常见配置形态。(3)(a) 用户在导入前看不到哪些可导入、哪些已存在，也没有跳过 / 覆盖的选择。(4)(a) 整目录打包后靠打码兜底，任何遗漏都是密钥外泄。(5)(a) 为了几十 KB 的日志引入压缩实现与更多依赖，收益有限。(6)(a) 审计表只增不改，`OFFSET` 在翻页时会因新写入而漏行或重行。(7)(a) 诊断导出与配置导入是用户本人的运维动作，Agent 既不需要也不应替用户做。
- **后果**：PRD §3.10 / §4.5 / §8 按 v0.16 同步；不新增 MCP 工具、技能、Agent 流事件与迁移，工具目录仍为 32 = 16 读 + 16 写；`GET /api/audit` 的响应形状是破坏性变更；新增 `download-policy.mjs` 与 `will-download` 处理器；打包配置在阶段 C 改动——`build.files` 由点名清单改为通配符，因为点名清单漏掉了这个新模块、打包版启动即报错（ADR-032）。遗留：真实 `~/.pi/agent` 的导入只作为人工验收项（§14.2 M6 阶段 A 表 #9）；打包版里「另存为」对话框仍未点击（阶段 C 的走查只经 REST 验证诊断包，§14.1）；「MCP 状态」展示与外部 MCP 只读访问仍是未做的 P1 项。
- **PRD**：F-09-02、F-09-03、F-09-05、F-09-06、F-09-08、AC-09-4、§8 M6。

### ADR-032 M6 阶段 C 实现决策：随包 sidecar（PyInstaller one-dir）与随包模式的环境检测；脚本生成应用图标、不签名；先停 Pi 再等 HTTP 排空的退出次序；主进程随包文件用通配符

- **背景**：M6 阶段 C 打包前有六处需要定案，打包验收中又暴露两个既有缺陷：(1) sidecar 的冻结形态——one-file 每次启动要解压到临时目录，one-dir 是一个目录；(2) 随包 sidecar 放到哪里、Rust 怎么找到它——另写一套随包启动逻辑，还是复用既有的 `WorkerTarget::locate`；(3) 随包后环境检测是否仍要求本机 Python；(4) 应用图标——asar 内的 PNG 还是 asar 外的 ICO；没有证书时是否配置代码签名；(5) 打包验收中发现应用退出时后端从不自行退出（Pi 在线时被 Electron 超时后的 `taskkill` 结束）——只加大 Electron 的宽限，还是改 Rust 的退出次序；(6) 打包验收中发现主进程随包文件按文件名列举、漏了 `download-policy.mjs`——补上文件名，还是改成不易漏的做法。
- **候选**：(1)(a) one-file；(b) one-dir。(2)(a) 随包版单独一套定位 / 启动逻辑；(b) 产物放进资源目录，复用 `locate` 的查找次序。(3)(a) 仍要求本机 Python；(b) 随包时不要求。(4)(a) 窗口图标读 asar 内的 `build/icon.png`；(b) ICO 经 `extraResources` 放在 asar 外。(签名)(a) 现在配置；(b) 不配置，写明 SmartScreen 提示属预期。(5)(a) 只加大 Electron 的宽限；(b) Rust 先停 Pi、再等 HTTP 服务器排空，并给排空设上限。(6)(a) 补上漏掉的文件名；(b) `build.files` 用通配符，加测试守住。
- **决定**：(1)(b)、(2)(b)、(3)(b)、(4)(b)、(签名)(b)、(5)(b)、(6)(b)。
  1. **冻结范围**：只冻结 `worker.py` 及其运行依赖（DrissionPage 及其依赖）；OCR 依赖仍是 P1、不进包。`crawler/requirements.txt` 只含 `DrissionPage>=4.1,<5`，构建依赖单独放在 `crawler/requirements-build.txt`。sidecar 的行为不变：golden 自检仍不导入 DrissionPage，新增的 `--import-check` 只真实导入 DrissionPage 并打印版本后退出。
  2. **构建入口唯一**：`desktop/scripts/build-sidecar.mjs` 在仓库根的项目内虚拟环境 `.venv-sidecar/` 里安装构建依赖并调用 PyInstaller（`BOSSAGENT_SIDECAR_PYTHON` 可指定基础解释器），随后对 `worker.exe` 强制执行 `--self-test`、`--import-check` 与一次 `ping` 协议冒烟（`sidecar-env.mjs` 从进程 env 按键名不区分大小写地提取白名单，Windows 缺 / 空 `SystemRoot` 明确失败，PATH 精确为 `<SystemRoot>\System32`；不会继承运行时令牌或 `PYTHONPATH`），任一失败即构建失败。`dist:dir` / `dist:win` 都先跑它。不改用户的全局 Python 环境。
  3. **定位与回退**：electron-builder 把 `crawler/dist/worker/` 整个放到 `<资源目录>/crawler/`（`BOSSAGENT_RESOURCE_DIR`），既有的 `WorkerTarget::locate` 不改：先 `<资源目录>/crawler/worker.exe`，再 `<资源目录>/crawler/worker.py`、`<资源目录>/../crawler/worker.py`，都没有才算缺失。源码 `worker.py` 仍随包放在 `<安装目录>/crawler/` 作回退，开发期直接用仓库源码。
  4. **随包模式的环境检测**：`EnvReport` 增加 `worker: WorkerReport { found, kind, path?, hint? }`（`kind` = `exe` / `script` / 缺失），`summary()` 与 health 的 `env.worker` 给出 `"exe"` / `"script"` / `null`。`all_ok` 在随包（`exe`）时不看本机 Python，脚本方式下仍看；找不到 sidecar 时给出「未找到采集 sidecar（worker.exe / worker.py），请重新安装 BossAgent」且 `all_ok = false`。设置页环境表增加「采集 sidecar」行，随包时 Python 行显示「不需要」。
  5. **图标与签名**：`desktop/scripts/make-icon.mjs` 零依赖生成 `desktop/build/icon.ico` 与 `icon.png`（字节确定，提交入库）；`win.icon` 把 ICO 写进 exe 与安装包，窗口图标经 `extraResources` 取 asar 外的 `app-icon.ico`（dev 读 `build/icon.png`），托盘继续用 exe 自带的图标。不配置代码签名：没有证书，Windows SmartScreen 对未签名安装包的提示属预期。
  6. **退出次序**：`shutdown::run` 把 HTTP 服务器放在独立任务里运行，关闭信号到来后按固定次序收尾——停活动任务 → 补做岗位重评 → 停 Pi → 停 sidecar → 关闭已登记的 Chrome → 结束自有的 chromedriver → 释放 PID 文件 → 等 HTTP 服务器排空（上限 `HTTP_DRAIN_TIMEOUT` = 2 s）→ 审计 `app.stop`。Pi 必须先于「等排空」：它在 `GET /mcp` 上持有一条不结束的 SSE 流，是服务器的在途请求。server 在关闭信号前返回 Err 或任务 JoinError 时也先保存结果、执行同一收尾，再返回原错误，不能绕过 PID 释放与子进程清理。Electron 的宽限由 8 s 改为 12 s，只作兜底。
  7. **主进程随包文件**：`build.files` 用通配符（`*.mjs` · `*.cjs` · `package.json`，排除测试文件），`desktop/asar-files.test.mjs` 断言顶层的非测试模块全部在匹配范围内、且主进程模块的相对引用都落在随包文件里。
  8. **验收范围**：打包验收在开发机上完成（随包后端协议冒烟、`settings` / `chat` 两种脚本走查，临时数据目录，不登录真实账号、不调用真实模型）；干净机器上的安装、打包版的真实登录与采集、系统「另存为」对话框仍是人工项。
- **未选原因**：(1)(a) 每次启动都要解压、首启慢，临时目录还可能被清理软件打断；(2)(a) 两套启动逻辑要各自维护，行为容易分叉；(3)(a) 随包版根本不用本机 Python，缺 Python 时标红是误报；(4)(a) Windows 的 exe 图标本来就是 ICO，asar 内的 PNG 能否被窗口图标读到没有实测，没有必要为它冒险；(签名)(a) 没有证书，配置只能是空壳；(5)(a) 根因是次序，加大宽限只是让每次退出多等一段再被强杀，有序收尾永远走不完；(6)(a) 下一个新增的主进程模块还会以同样的方式漏掉。
- **后果**：PRD 按 v0.18 同步（§6.7 的体积按实测改写、§6.8 的关闭时序、F-09-01 / AC-09-1 不再一律要求 Python）；不新增 MCP 工具、技能、Agent 流事件与迁移，工具目录仍为 32 = 16 读 + 16 写；`EnvReport` 与 health `env` 多一个 `worker` 字段，属于只增不改。测试：lib 单测 +2、`tests/shutdown.rs` +2、`tests/health.rs` +1、Node +10、Vitest `envRows` 10 项。遗留：安装包未签名；随包 sidecar 里的 DrissionPage（4.1.1.4）与开发态（4.1.1.2）小版本不同，以打包版的真实登录 / 采集验收为准；干净机器上的安装与首启待人工。
- **PRD**：F-09-01、F-09-05、AC-09-1、§6.7、§6.8、§7、§8 M6。

---

## 16. 风险与技术债

承接 PRD §9，补充技术侧风险：

| 风险 | 影响 | 对策 | 章节 |
|---|---|---|---|
| MQTT 报文移植后服务端校验不通过（protobuf 字段 / 签名变化），或极客侧 PUBLISH 常要 code 37 挑战（BossKit 极客侧靠 iv8 求解 37 才能发）；四种 CONNECT 变体里哪一种能被接受、服务端是否回显子协议，都**没有在真实平台上看过** | `send_message`（P0）经 MQTT 不可行或结局总是 `unverified` | 传输层已按 BossKit 形态实现为生产代码并只对进程内 mock 验证（ADR-029）：握手不依赖子协议回显，变体按序降级并缓存首个成功者，PUBACK 未知一律 `unverified`（不熔断、不重发），只有明确的下行拒绝码才 `rejected` 并暂停发送通道。**spike 实跑仍待人工**（`tests/mqtt_spike.rs` 的 `--ignored` 用例、`docs/spikes/MQTT-SPIKE.md` §2；需用户明确同意）：由用户本人以真实登录态跑 1 对 1 会话发 1 条并经历史核验。MQTT 不可用时招呼走默认的页面通道，消息切 `channel: page`（自己的尝试点 `message_send_click`，共用 L1–L8 防护，不是"备选"） | §7.12、§7.13、ADR-011、ADR-029、附录 D |
| 平台对 PUBLISH 返回 code 37（挑战）等明确拒绝码 | 这次发送被平台拒绝，`send` 熔断直到用户解除 | 不求解；`completed + rejected`、尝试行记 `PLATFORM_REJECTED{code}`、审计与界面明示；用户在设置中解除后才能再发 | ADR-011、§10.7、§11.6 |
| ✱ 页面选择器与「交换卡片」的报文标记未经真实页面校验（附录 D 的 ✱ 项；侧栏 / 聊天页改版同理） | 点不到目标按钮、按钮状态读错，或把交换卡片识别不出来 → `unverified` 进待核对；最坏情况点错位置 | 每个脚本都是多候选兜底，并且点击前逐项核对：岗位卡片只按 `encrypt_job_id` 定位（按「标题 + 公司」文本兜底命中的不点）、详情面板与会话列表项必须与目标岗位对齐、按钮只点 `read_chat_button` / `read_exchange_state` 打在命中元素上的标记（不在整页里按文本模糊找）、点击前页面上已有未处理的弹层则不点，任何一项不满足就在尝试点之前停下（零点击）；尝试点之后的弹层只认检测脚本给出的标记选择器（招呼语弹窗的「发送」、换微信确认弹层的「确定」）。**只读探针先行**（ADR-029）：由用户以真实登录态跑一遍并回传 JSON，再固化选择器；真实点击只在人工验收里发生 | §9.7、附录 D、§14.2 M4 表 #11 |
| 页面写之后无法独立核验（好友列表 / 历史接口失败、PUBACK 丢失、写脚本没有返回已发送） | 用户不知道消息到底发没发 | 一律 `needs_manual_review + unverified` 并保留预占（不重发、不换通道）；界面黄色提示「请在 BOSS App 中确认」，用户在「待核对」里补录；尝试点之后崩溃由启动对账转入同一列表 | §10.7、§12.1、ADR-029 |
| 真实 chromedriver 进程的拉起、附加与窗口置前未经自动化验证（测试只连 `webdriver_mock`，`DriverManager` 用假的进程操作） | 本机没有与 Chrome 大版本一致的 `chromedriver.exe`、或启动参数 / 附加行为在真实环境与预期不符时，页面通道不可用 | 不可用时在尝试点之前明确报 `CHROMEDRIVER_UNAVAILABLE{attach_failed}`（不点击、不扣额度），消息可切 MQTT 通道；环境检测标红并给出放置路径 / `chromedriver.path` 指引；实机验证见 §14.2 M4 表 #10 | §9.7、§12.1、ADR-022 |
| 已登记的 Chrome 实例与 Cookie 桶都只在内存里：应用重启后页面通道与 MQTT 通道都不可用 | 用户重启后直接发送会得到 `LOGIN_REQUIRED` / `COOKIE_NOT_READY` | 明确报错并引导「刷新登录态」（Cookie 桶在登录绑定账号或一次采集完成时重建，都在内存）；尝试点之前失败，不扣额度 | §12.1 |
| ~~`webRequest` 不拦截 WS 升级请求~~ **已关闭（M0 实测注入成功，§14.1 #1）** | `/ws/agent` 无法鉴权 | 若未来 Electron 升级后行为改变，回退渲染进程 ↔ 主进程 IPC 中继 WS | ADR-009、§14.1 |
| 用户 `~/.pi/agent/` 与自管目录配置分叉 | 用户在 Pi CLI 配好的模型在 BossAgent 不可见 | 首启引导含"配置模型"；可选的「从我的 Pi 配置导入」（M6 已实现，ADR-031）把用户在 Pi CLI 配好的 provider 只读复制进自管目录；明示除此之外不读 `~/.pi/agent` | ADR-021、ADR-031 |
| ~~内置 provider 的 API Key 必须经 `auth.json` 而非 `models.json`~~ **已关闭（#12 结论：写 `models.json`，ADR-021）** | 设置页表单写入位置错误 → `get_available_models` 为空 | 升级 Pi 时复核 `models-configuration.md` 的 `providers` 结构 | ADR-021 |
| ~~Pi 对失败的 provider 自动重试多次~~ **已关闭（M6 阶段 B，v0.16）** | 一次 prompt 产生多条 `stopReason:"error"` 助手消息（M0 实测 4 条），UI 显示多个错误气泡 | 已实现（§9.3）：渲染时按 `foldRetries` 折叠（正常回复带「已自动重试 N 次」，否则只留最后一条错误），自动重试进行中显示进度，结束后仍失败 → 连接 / 模型失败横幅（原因分类 + 重新发送上一条 + 检查模型配置）。`state.messages` 保持原样（Pi 的原始会话文件同样保留每次失败尝试，只是重载接口返回的上下文投影里没有） | §6.6、§7.4、§9.3 |
| 真实模型驱动的端到端（流式文本 · 工具卡片 · 确认卡片 UI）与真实 Chrome 全链路尚未实机验证 | M0 验证用的是假端点，Pi 无法完成工具调用；M1 的自动化全部走假 sidecar 与 fake 关闭器 | **M1 收尾仍待人工**（ADR-023、§14.2 #14–#15）：由用户本人执行演示链路（对话发起采集 → 确认卡 → 任务面板 → `search_jobs` / `get_job` 推荐）与登录 → 重启免登录 → 采集 → 停止 → 断点续采，结论记 §14.2 | §14.1、§14.2 |
| `STOP_REPLY_DEADLINE` = 15 s 短于 DrissionPage `page.get` 的默认页面加载超时（30 s） | 弱网下点「停止」恰逢页面加载时，任务以 `STOP_TIMEOUT` 失败并重启 sidecar，而不是 `stopped`（已入库岗位与已登记的 Chrome 实例都保留） | 有意接受（ADR-024）：数据不丢，下一个任务自动重新拉起 sidecar。人工验收时观察是否出现；频繁出现再让 sidecar 在 `page.get` 前先查 stop，或调大期限 | §8.2、ADR-024 |
| Electron 壳与 Rust 后端版本不配套（v0.6 起关闭走 `POST /api/system/shutdown`） | 旧壳点「退出」只停任务、应用不退出；旧 Rust 不认识新端点 → 404 后只能 `taskkill` 兜底 | 打包版两者同包发布；发布说明注明配套关系 | ADR-023、§5.3 |
| 外部进程占用 CDP 9333 | 登录 / 采集无法启动 | 下发前预检（先试绑定，M1 已实现）：外部占用 → `CDP_PORT_IN_USE` 且不附加；他方向实例与命令行归属本应用的遗留 Chrome 自动关闭后下发；设置页可改 `cdp.port` | §4.4、ADR-024 |
| 已登录 Chrome 实例被用户关闭 | 页面动作无法附加 | `LOGIN_REQUIRED` 引导刷新登录态；不另起 Chrome | ADR-022 |
| Cookie 导出依赖 Chrome 内部格式 | 登录态无法供 MQTT 使用 | sidecar 经 Chromium 接口读取而非解密文件；失败 → `COOKIE_EXPIRED` 引导重新登录 | §11.5 |
| 会话时间戳是带 offset 的 RFC3339 TEXT，未读重算、已读水位 `MAX`、`set_last_message` 与历史排序直接做文本比较 | 存量数据混入不同 offset（例如 `+08:00` / `+09:00` / `Z`）时，字典序不等于时间先后，可能错算未读或水位 | **单列时间模型治理，M6 缺陷复核未做局部 SQL 修补**：统一设计 UTC 规范化或兼容存量的时间比较过渡，覆盖上述所有读写点，并用混合 offset 数据回归；迁移存储约定时另补 ADR | §10.2、§10.4 |
| Pi RPC 协议随版本变化 | 桥接失效 | 锁定 1.6.x；字段适配层；契约测试 | §14.1 |
| `--tools` 与 `tool_search` 行为在未来版本变化 | 工具面假设失效 | 升级 Pi 时复核 §6.2 并跑冒烟 | ADR-002 |
| `--approve` 信任工作区 `.pi/mcp.json` | 本机其他进程可改写指向 | 启动前重渲染 + 审计；本机用户权限等价，接受 | §11.1 |
| 面试标记与 Skill 文案耦合；回合条目依赖「先于 assistant `message_end` 到达」这一 Pi 内部通知顺序 | 模型不守标记协议，或 Pi 升级后顺序翻转：带标记的消息被记成总评，题目不计数、横幅 n/N 不走 | 解析器容忍标记出现在任意位置；Node 单测与 Rust 契约测试共用一份用例；`check:pi` 钉住 1.6.x，升级时复核（ADR-030）；真实模型下的表现待人工（§14.2 M5 表 #12），不理想则收紧技能文案 | ADR-006、ADR-030 |
| 单连接 SQLite 在大数据量下成为瓶颈 | 筛选变慢 | 1000 条内覆盖索引足够；> 10k 再评估 FTS5 / 连接池 | §10.3 |
| 三语言栈契约漂移 | 集成失败 | JSONL golden 文件 + 双向契约测试 | §14.1 |
| 缺 `ToUnicode` 的 PDF 简历提取出乱码，且无法从提取结果可靠检测 | Agent 抽取出的档案项质量差，或 `source_quote` 批量定位失败被拒 | 两份真实中文样本提取可读（ADR-026）；「查看原文」对用户可见，扫描件与解析失败都有明确提示，可改传 Markdown / 文本版；OCR 为 P1。DOCX 只用合成夹具验证过遍历顺序，页眉页脚与文本框不取 | ADR-026、§7.8 |
| 合并 / 拆分删除源档案项后，评估里的 `[P-n]` 与旧对话引用悬空 | 点击引用无法定位 | 界面提示「已被合并或删除」；合并项的 `merged_from[]` / 拆分项的 `split_from` 保留血缘，不阻断任何操作 | §10.7、ADR-027 |
| 全库重评与采集入库争用单连接 | 大岗位库 + 连续确认档案时，重评分块与采集交错、互相拖慢 | 500 ms 去抖合并连续变更；500 行 / 块、每块一个连接闭包、只回写有变化的行；输入未变直接跳过；5000 行实测约 1.1 s | ADR-013、§7.8 |
| `/skill:resume-match` 在 Pi RPC 模式下是否展开尚未实测 | 模型可能把 `/skill:…` 当作普通文本直接回复，不调用工具 | 技能正文已由扩展内联进系统提示（§5.7），不依赖斜杠展开；人工验收（§14.2 M2 表 #8）若未触发，把 Web 里的提示常量改为自然语言「请按 resume-match 技能解析简历档案」并记入 §7.8 | §5.7、§7.8 |
| `/skill:tailor-resume` 两段流程（保存草案 → 用户审阅 → 重新读取 → 生成正文）在真实模型下尚未实测 | 模型可能不按规则标注风险（`safe` 却不绑定档案项 → 整份草案被拒、不出票）、生成前不重读建议（`EVIDENCE_STALE` / `not_approved`，正文落不了盘）、或把「去审阅」说成已生成 | 服务端对非法输入一律拒绝，且在预览阶段就校验（ADR-028）；技能正文同样内联进系统提示；人工验收（§14.2 M3 表 #8–#9）若规则不被遵守，收紧技能文案并在审阅页保留手动入口 | §5.7、§10.6、ADR-028 |
| 已接受的建议所绑定的档案项事后被改回待确认 / 拒绝，或草案被重新生成 | 该条不再可接受、依据它的建议来源块失效；Agent 此时经 MCP 重新生成整份正文会被拒（MCP 不享有未变块豁免） | 审阅页即时显示不可接受的原因；重新绑定或重新审阅后再生成；界面只改标题等未涉及这些块的保存不受影响（未变块豁免，AC-07-6） | §10.6、§10.7、ADR-028 |
| `tailored_resumes` 的写文件与数据库写入不在同一事务里 | 已有记录写文件失败时库里是新版本、磁盘上是旧文件 | 记录已是新版本，下一次成功保存会重写文件；首次保存失败删除刚插入的行；界面以报错提示，不显示成功 | §10.2、ADR-028 |
| `/skill:mock-interview` 的标记协议、「出报告前先 `get_interview` 重读」与证据的逐字引用在真实模型下尚未实测 | 模型可能一条消息问多题、提示直接给答案、不重读就出报告（逐题点评对不上已问集合 → 预览被拒、不出票）、证据引用不逐字（422 `EVIDENCE_MISSING`） | 服务端对非法方案 / 报告一律拒绝，且在预览阶段就校验（ADR-030）；题号由服务端分配，模型标错题号不影响进度；没有标记的消息降级为总评、不丢内容；技能正文内联进系统提示；人工验收（§14.2 M5 表 #12）若规则不被遵守，收紧技能文案 | §5.7、§6.7、ADR-030 |
| ~~「转入简历建议」的未加前缀提示词可能被另一场进行中面试捕获~~ **已关闭（v0.14 缺陷复核）** | 同一 Pi 会话里已有另一场 `active` 面试时，提示词及其后续回复曾可能污染该面试的回答 / 总评 | 当前会话存在任何 `active` 面试即拒绝「转入简历建议」（409 `ACTION_DISABLED`），不下发提示词、不写成功审计；结束后可按原 plain prompt 重试。其他会话的进行中面试不阻断；`backend/tests/interviews.rs` 覆盖消息 / 回答数不变及跨会话不误伤 | §6.6、§7.10、ADR-030 #15 |
| ~~应用退出时后端被 Pi 在 `/mcp` 上的 SSE 长连接卡住，从不自行退出~~ **已关闭（M6 阶段 C，v0.17）** | Pi 连上 `/mcp` 后一直持有一条不结束的 SSE 流；旧退出次序先等 HTTP 服务器排空再停 Pi，两者互相等待，后端只能被 Electron 超时后的 `taskkill` 结束（有序收尾没有走完）。历次验收没有测过退出耗时，被 8 s 兜底掩盖，M6 阶段 C 打包验收才发现 | 先停 Pi 再等排空，排空另设 2 s 上限；`tests/shutdown.rs` 两项回归测试，恢复旧次序即失败；Electron 宽限改为 12 s | §5.1、§7.1、ADR-032 |
| ~~打包版漏带主进程模块 `download-policy.mjs`，启动即报「A JavaScript error occurred in the main process」~~ **已关闭（M6 阶段 C，v0.17）** | `build.files` 按文件名点名，阶段 A 新增的模块没有进清单；`main.mjs` 只在 dev 下运行，所以只有启动打包版才暴露（阶段 C 之前从未启动过打包版） | `build.files` 改为通配符，`desktop/asar-files.test.mjs` 断言顶层非测试模块全部随包且相对引用自洽；每个阶段门实际启动一次打包版 | §5.3、ADR-032 |
| 安装包未签名 | electron-builder 未配置代码签名（没有证书）；Windows SmartScreen 对未签名安装包会提示未知发布者，需要用户选择仍要运行 | README「构建与打包」与「发布验收」写明属预期；取得证书后配置签名 | §5.3、§17、ADR-032 |

技术债（有意接受）：

| 项 | 说明 | 触发条件 |
|---|---|---|
| 关键词 `LIKE` 搜索 | v1 不引入 FTS5 | 搜索质量投诉或 > 10k 岗位 |
| 定制简历导出 P1 | PDF / DOCX 顺序待定（PRD §10-2）；M3 只落 Markdown 文件与库内 `content_md`（§10.2、§10.5） | M3 已完成，按 PRD §10-2 排期 |
| 自定义招呼话术 P1 | 招呼文本是服务端常量 `DEFAULT_GREETING_TEXT`（MQTT 通道的 PUBLISH 正文；页面通道点的是平台原生按钮），界面与 Agent 都不能改（F-07-06、ADR-029） | 按 PRD §8 排期 |
| Selenium Manager P1 | 不自动下载 ChromeDriver；需要手动放置与本机 Chrome 大版本一致的 `chromedriver.exe`（`<HOME>/driver` 或 PATH）或设置 `chromedriver.path` | 按 PRD §8 排期；用户机器上首次实机验证前先装好 |
| ~~完整设置 UI（M6）~~ **已关闭（M6 阶段 A，v0.15）** | 节流、CDP 与 ChromeDriver 五个键的输入框、分方向登录状态表、审计筛选翻页、分 scope 熔断面板与数据目录 / 诊断导出已交付；仍未做的只有「MCP 状态」展示（F-09-04，P1） | 设置页的 MCP 状态展示按 P1 排期 |
| ~~会话未读数~~ **已关闭（M6 阶段 B，v0.16）** | `conversations.unread_count` 由已读水位 `last_read_at` 推导（迁移 V4，§10.2）：只有界面经 REST 读会话详情与本人发送成功推进水位，Agent 经 MCP 读取不推进；岗位列表行与抽屉「与 HR 沟通」标题显示「HR 新消息 ×N」，打开即清零（§5.8） | 脚本走查已通过（§14.2 M6 阶段 B 表 #4）；真实 HR 消息到达后的徽标待人工 |
| ~~面试中断恢复 P1~~ **已关闭（M6 阶段 B，v0.16）** | 重启不中止、回到同一会话即继续捕获自 M5 起具备（ADR-030）；M6 补齐恢复界面（F-08-07 / AC-08-6）：面试绑定在别的 Pi 会话上时对话页显示恢复横幅，「回到面试」只切会话、不重新绑定，绑定的会话已不存在时只能放弃（§5.4） | 脚本走查已通过（§14.2 M6 阶段 B 表 #3）；真实模型下重启 Pi 后回到原会话待人工（M5 表 #14） |
| 面试报告的写文件与置库不在同一事务里 | 先写文件、再在一个 `UPDATE … WHERE status = 'active'` 里置 `completed`：置库失败时面试仍是进行中、文件已是新版（下一次成功提交会重写）；不会出现「已完成却没有报告文件」（§10.5、ADR-030） | 与定制简历同一取舍 |
| `agent::extension_ui` 桥 | RPC 命令与事件已在桥接层预留（§6.3、§9.8），但随包扩展没有发起 `extension_ui_request` 的场景，模块未实现 | 出现需要扩展向界面提问的场景时（ADR-030） |
| 外部 MCP 客户端 P1 | 只读 token 设计已预留 | 需求确认 |
| 多实例 | 不支持同时运行两个 BossAgent（端口 / DB / 浏览器 profile 冲突） | 不计划 |
| 父进程死亡后的孤儿 Pi / sidecar | 依赖 `kill_on_drop`（Rust 正常退出时生效）；Rust 被 `taskkill /f`（不经过 `/api/system/shutdown`，ADR-023）时 Pi 与 sidecar 可能残留，§12.5 的"残留进程按 PID 文件清理"对 Pi / sidecar 仍未实现（仅 `bossagent.pid` 单实例检查）——两者在 stdin 关闭后通常自行退出，风险低。遗留 **Chrome** 已在 M1 处理：启动对账按命令行归属关闭并审计（§4.4 规则 5、`tests/cdp_preflight.rs`） | 人工验收或打包版实测发现残留进程时补（§12.5） |
| ~~可选"从我的 Pi 配置导入"（M6）~~ **已关闭（M6 阶段 A，v0.15）** | 入口已实现（ADR-031）：只读 `models.json` 与 `auth.json`，只写自管 `models.json` | 真实 `~/.pi/agent` 的导入待人工验收（§14.2 M6 阶段 A 表 #9） |
| 代码签名 | 应用图标已由脚本生成并随包（M6 阶段 C，ADR-032）；仍未配置代码签名——没有证书，SmartScreen 提示属预期 | 取得证书后配置签名（§17） |

---

## 17. 里程碑映射

| 里程碑 | 新增模块（§5.1） | 接口子集（§9） | Skills | 验证 |
|---|---|---|---|---|
| **M0 脚手架打通**（已落地；真实 provider 端到端并入 M1 验收，§14.1 / ADR-023） | `config` `error` `state` `bus` `storage{db,migrations,repos/projects}` `workspace` `audit` 基础 `api{auth,rest/{health,projects,confirmations,agent,settings},ws}` `agent{pi_proc,rpc_client,events,session_store,models}` `env_detect`（Node · Pi · Python；Chrome 探测在 M1，ChromeDriver 在 M4）`mcp{mod,context,confirm,envelope,tools/projects}`；Electron 主进程（`webRequest` 注入 REST + WS；打包版 Rust 同源托管渲染进程）+ 聊天 UI + 设置页「模型」表单；`worker.py` 的 `ping` | `GET /api/health` · env · projects CRUD · confirmations GET · approve / reject · `POST /api/agent/prompt` `abort` `restart` · `GET /api/agent/state` · models · providers（M0 新增）· `/ws/agent` · MCP `list_projects` `get_project` `create_project` | — | §14.1 M0 第一天验证清单 12 项（全部记录，#5 真实模型端到端并入 M1 验收）；pending / approve / replay / consumed；reject 不可执行且留审计；未配置模型时对话阻断（`NoModel`）→ 设置页配置后可对话；PRD §8 M0 |
| **M1 采集与岗位库**（已实现，v0.7；真实 Chrome / 真实模型 / MQTT 实跑待人工验收，§14.2） | `tasks{queue,events,logs,service,login,collection}` `browser_lock` `browser::{instance,cdp}` `zhipin::{http,user,cookies,filters,cities}` `jobs::{config,normalize,query}` `scoring::coarse` `storage/repos/{tasks,jobs}` `api/rest/{system,tasks,jobs}` `mcp/tools/{collection,jobs}`；`env_detect`（Chrome）；sidecar `worker.py` 线程模型 + `boss_crawler.py`（login / collect / process_partial，以本机 Python 运行；随包的 PyInstaller 产物已在 M6 阶段 C 交付，ADR-023 / ADR-032）；Web：任务面板、岗位库与详情抽屉、登录对话框、采集配置表单、设置页登录态与 CDP 端口 | tasks（login · collection · process-partial · current · 列表 · events · 日志 · stop）· system/shutdown · `/ws/tasks` · login-state · jobs（列表 / 详情 / related / filters-meta）· `PUT /api/projects/:id/config` 字段级校验 · MCP `update_project_config` `request_login` `get_login_state` `start_collection` `get_task_status` `stop_collection` `search_jobs` `get_job`（目录共 11 个） | `job-search` | 自动化：`tests/{task_login,task_collection,process_partial,browser_lock,cdp_preflight,zhipin_http,filters_meta,jobs_repo,jobs_query,jobs_perf,mcp_collection,mcp_jobs,projects_config,tasks_rest,tasks_ws,shutdown,skills}.rs` + sidecar `--self-test` + Vitest（§14.1 v0.7 记录）。人工（§14.2 #14–#16，待执行）：登录 → 重启免登录 → 采集 ≤ 60 条 → 停止 → 断点续采；对话发起采集 → 推荐（兼作 M0 真实模型端到端验收）；MQTT spike 实跑（结论决定 M4 消息默认通道） |
| **M2 简历与匹配**（已实现，v0.10；真实模型端到端待人工验收，§14.2 M2 表 #8–#10） | `resumes::{parser,service}` `profile::{items,summary,rescore}` `jobs::{candidates,assessment}` `storage/repos/{resumes,profile,candidates}` `api/rest/{resumes,profile,candidates}` `mcp/tools/{resumes,profile,candidates}`；`tasks::collection::ingest` 接入已确认画像；`examples/resume_probe.rs`（解析探针，不进产品）；Web：简历页（上传 / 版本历史 / 查看原文 / 档案审阅 / 摘要卡）、岗位抽屉的候选与评估区、「分析新增」与 `[P-n]` 引用定位 | resumes（上传 / 列表 / 详情 / 文本）· profile items（列表 / 新增 / 详情 / 编辑 / confirm / reject / merge / split）· profile summary · candidates（`GET /api/candidates` · `PUT` / `DELETE /api/jobs/:id/candidate`）· `/ws/agent` `profile.updated` · MCP `get_resume` `get_profile` `upsert_profile_items` `confirm_profile_items` `list_candidates` `set_candidate_status` `save_job_assessments`（目录共 18 个） | `resume-match` | 自动化：`tests/{resumes,profile,candidates,profile_rescore,mcp_profile,mcp_candidates,mcp_tools,skills,jobs_perf}.rs` + Vitest（§14.1 v0.10 记录）。人工（§14.2 M2 表 #8–#10，待执行）：上传 → 自动解析 → 批准 → 确认 → 重评；生成求职画像 → 写入配置；「分析新增」→ 保存评估 → 加入候选 |
| **M3 定制简历**（已实现，v0.11；真实模型与界面走查待人工验收，§14.2 M3 表 #8–#11） | `evidence`（证据校验与快照，自 M2 顺延，ADR-027 / ADR-028） `resumes::{suggestions,tailored}` `storage/repos/{suggestions,tailored}` `api/rest/{suggestions,tailored}` `mcp/tools/resumes`（扩充 5 个工具） `api/rest/agent`（固定岗位方向校验，F-04-08）；Web：简历页三标签（档案 / 建议审阅 / 定制简历）、`components/resumes/{ReviewPanel,SuggestionCard,TailoredPanel,TailoredEditor,EvidenceBadge}`、对话来源档案项与「查看来源消息」跳转、岗位抽屉的 Agent 入口与「定制简历」小节、聊天固定岗位面板与岗位行 | suggestions（列表 · `GET /api/jobs/:id/suggestions` · 详情 · `PUT …/decisions` · `POST …/items/:item_id/rebind`）· tailored（列表 · 详情 · `PUT /api/tailored/:id`）· `POST /api/agent/prompt` 的 `pinned_job_id` 校验 · 岗位详情 `related.resumes` · MCP `get_resume_suggestions` `save_resume_suggestions` `save_tailored_resume` `list_tailored_resumes` `get_tailored_resume`（目录共 23 个 = 12 读 + 11 写） | `tailor-resume` | 自动化：`tests/{suggestions,tailored,mcp_resumes,mcp_tools,agent_rest,skills}.rs` + `evidence` 15 项单测 + `resumes::{suggestions,tailored}` / `storage/repos` 单测 + Vitest（§14.1 v0.11 记录）。闭环断言：UI 审阅后重读；approved + safe / 同版本 / 文本哈希；可追溯定制简历。人工（§14.2 M3 表 #8–#11，待执行）：固定岗位 → 生成草案 → 审阅 → 生成定制简历 → 编辑器保存 / 版本冲突 / 来源消息跳转 |
| **M4 单目标沟通与换微信**（已实现，v0.12；ChromeDriver 实机、只读探针、真实链路与故障演练待人工验收，§14.2 M4 表 #10–#13。实现顺序为先 M4a（招呼 / 消息 / 执行器 / 预占 / 熔断 / 待核对）后 M4b（换微信与「在浏览器中查看」）） | `messaging::{args,preview,execute,reconcile,resolve}`（`PlatformWriteExecutor` 是平台写的唯一实现）`conversations` `zhipin::{ws,protocol,mqtt,history,mask,throttle,breaker}` `browser::{webdriver,driver,page,scripts,greet,message,wechat,probe,focus}`（`driver` = Rust 启停 ChromeDriver；`probe` 仅开发期）`storage/repos/{conversations,attempts}` `api/rest/{conversations,messaging,attempts}`；`settings`（节流 / ChromeDriver 键与 `breaker/reset`）· `health`（chromedriver / breaker）· `env_detect`（ChromeDriver）；Web：岗位抽屉的「与 HR 沟通」小节、`components/{PlatformWriteCard,PlatformWriteBanners}`、设置页的 `components/settings/{BreakerPanel,AttemptReviewList,PageProbePanel}` | conversations（列表 · 详情 · 岗位会话 · 同步）· `POST /api/jobs/:id/{greeting,message,wechat}/{preview,execute}` · attempts（列表 · resolve）· `POST /api/settings/breaker/reset` · `POST /api/browser/focus` · `POST /api/dev/page-probe`（仅 dev 构建）· `/ws/tasks` 的 `attempt.update` / `breaker.tripped` / `breaker.reset` 与快照 `breaker` / `active_attempt` · `/ws/agent` 的 `conversation.update` · MCP `get_conversation` `list_conversations` `send_greeting` `send_message` `exchange_wechat`（目录共 28 个 = 14 读 + 14 写） | `hr-communication` | 自动化：§14.1 的 M4 各行与 20 个新集成测试文件（568 项全绿），含锁冲突、closed 禁写、五个尝试点前后的故障注入、崩溃对账、待核对 resolve、执行器争用与分 scope 熔断恢复；人工：ChromeDriver 实机 → 只读探针 → 逐条 approve 下完成「默认招呼 → 起草 → 一条消息 → 核验 → 换微信」→ 故障演练 |
| **M5 模拟面试**（已实现，v0.13；真实模型 8 题端到端、界面走查与面试中切换待人工验收，§14.2 M5 表 #12–#14） | `interviews::{mod,plan,report,capture}` `storage/repos/interviews` `api/rest/interviews` `mcp/tools/interviews` `agent::events`（回合条目上膛与 `Effects::interview`，落库在 `agent::manager`）· `api/rest/{sessions,projects}`（自动中止）· `jobs::query`（`related.interviews`）；迁移 V3（`report_path`）；随包扩展 `interview-turn.mjs` + `bossagent.ts` 的 `message_end` 钩子；Web：面试页（历史 / 报告 / 雷达图 / 重新面试 / 转入简历建议）、`interviews/{InterviewBanner,InterviewConfigModal,InterviewReport,RadarChart}`、`hooks/useInterview`、岗位抽屉的「模拟面试」入口 | interviews（列表 · 详情 · 放弃 · 快捷动作 · to-suggestions）· 岗位详情 `related.interviews` · `/ws/agent` 的 `interview.update` · MCP `list_interviews` `get_interview` `create_interview` `finish_interview`（目录共 32 个 = 16 读 + 16 写，规划全量） | `mock-interview` | 自动化：`tests/interviews.rs`（17 项，全部只连 mock Pi / rmcp 客户端）+ `interviews::*` / `storage/repos::interviews` / `agent::events` 单测 + 扩展解析器的 Node 测试（§14.1 v0.13 记录）。闭环断言：创建即 active；重复创建失败；8 题技术面 + 报告；跨方向 / 跨会话不串写。人工（§14.2 M5 表 #12–#14，待执行）：真实模型 8 题端到端 → 面试页报告与 `interviews/*.md`；面试中切方向不串写 |
| **M6 打磨与发布**（阶段 A / B / C 均已实现，v0.15 / v0.16 / v0.17；打包验收在开发机上完成，干净机器验收待人工，§14.1–§14.2 的 M6 各表） | 阶段 A：`diagnostics`（白名单诊断包）· `zip_store`（仅存储 ZIP 写入器）· `agent::config_import`（只读导入，ADR-031）· `api/rest/diagnostics`（诊断包 + 数据目录路径）· `api/rest/{audit,agent}` 扩充；Web：设置页「沟通与浏览器」输入框、分方向登录状态表、`AuditLogViewer`、`BreakerPanel` 打磨、数据目录 / 诊断导出、`PiImportDialog`；Electron：`download-policy.mjs` + `will-download` 处理器。阶段 B：`mcp::preview_contract` · 迁移 V4（`conversations.last_read_at`）· `api/rest/conversations` 扩充（`unread` 与 REST 读标记已读）；Web：`chat/{confirmationPreview,retryFolding,connectionBanner}.ts`、`ConfirmationCard` 重写、侧栏待确认徽标、失败横幅与重试进度、`interviews/{ResumeBanner.tsx,resume.ts}`、`conversations/unread.ts` + `hooks/useConversationUnread.ts`、岗位列表 / 抽屉的未读徽标、`onboarding/{OnboardingChecklist.tsx,steps.ts,useOnboarding.ts}`；Electron：`desktop/main.mjs` 的 `devVerify()` 增加 `chat` 走查。阶段 C：`shutdown`（运行 HTTP 服务器 + 有序退出）· `env_detect` 扩充（`WorkerReport`，随包时不看 Python）· `api/rest/env` 与 `health` 带出 `worker`；`desktop/scripts/{build-sidecar.mjs, make-icon.mjs}`、`crawler/bossagent-worker.spec` + `requirements-build.txt`、`desktop/package.json`（`build.files` 通配符、六项 `extraResources`、`win.icon`、NSIS 选项）、`desktop/asar-files.test.mjs`、`desktop/build/icon.{ico,png}`、`desktop/main.mjs`（窗口图标、12 s 宽限、`settings` 走查加环境表与工具数）；Web：`components/settings/envRows.ts` + 设置页环境表的「采集 sidecar」行 | 阶段 A：`GET /api/audit`（筛选 + 键集翻页）· `GET /api/workspace/paths` · `GET /api/diagnostics` · `POST /api/agent/config-import/preview` / `apply`（均为 REST-only，`/mcp` 保持 32 = 16 读 + 16 写，无新事件、无新迁移）。阶段 B：`GET /api/conversations/unread`（只读）；`/ws/agent` 透传 Pi 的 `agent_end.willRetry` / `auto_retry_start` / `auto_retry_end`（`/mcp` 保持 32 = 16 读 + 16 写，无新技能、无新方向级事件类型；迁移加 V4）。阶段 C：无新端点、无新事件、无新迁移；`GET /api/env` 与 health 的 `env` 摘要多一个 `worker` 字段（只增不改）；`/mcp` 保持 32 = 16 读 + 16 写 | — | 阶段 A：`tests/{audit,diagnostics,pi_import}.rs`（7 项）+ `tests/workspace.rs` 扩充 + lib 单测 12 项 + Vitest 5 个新文件 + `node --test desktop/download-policy.test.mjs` + `npm run dev` 脚本走查（§14.1 v0.15 记录）。阶段 B：`mcp::preview_contract` 单测 7 项 + 未读水位 lib 单测 1 项 + 集成用例 2 项（`conversations` 7 → 8、`message_mqtt` 9 → 10）+ Vitest 6 个新文件 60 项与 `useAgentStream` 3 项 + `BOSSAGENT_DEV_VERIFY=chat` 脚本走查（§14.1 v0.16 记录）；人工待办：真实 `~/.pi/agent` 导入、真实模型下的确认卡片 / 失败横幅 / 面试恢复、真实 HR 消息的未读徽标。阶段 C：lib 单测 2 项（`env_detect`）+ 集成 3 项（`shutdown` 2、`health` 1）+ Node 10 项（`asar-files` 2、`make-icon` 8）+ Vitest `envRows` 10 项 + `build:sidecar` 强制检查 + 打包版后端冒烟 23 项与 `settings` / `chat` 脚本走查（§14.1 v0.17 记录）；人工待办：干净机器安装与首启、打包版的真实登录与采集、系统「另存为」对话框。阶段 C 退出标准：全量冒烟 32 = 16 读 + 16 写 ✅（`pi_smoke` 以真实 Pi 实跑通过）；干净机器安装包跑通 M0–M5 ⏳ 待人工 |

---

## 附录 A：Pi RPC 命令与事件速查

来源：Pi 1.6.0 `docs/rpc.md`、`docs/json.md`、`docs/rpc-commands.md`、`docs/rpc-extension-ui.md`。

**传输**：stdin / stdout，每行一个 JSON；**严格按 LF（`\n`）切分**，不按 `readline`（U+2028 / U+2029 会被当作换行）；stdout 仅协议；stderr 为 Pi 自身诊断。

**命令（Rust → Pi）**：

| 命令 | 参数 | 响应 | BossAgent 用途 |
|---|---|---|---|
| `prompt` | `message` | `{disposition: started\|queued\|handled}` | 用户消息、确认同意文案、斜杠命令 |
| `steer` / `follow_up` | `message` | 同上 | 流式中补充 / 排队（预留） |
| `abort` | — | 等空闲后响应 | 停止生成 |
| `get_state` | — | `{sessionFile, sessionId, sessionName, isStreaming, model?…}`；`model` 为**完整 Model 对象**（键为 `id`，非 `modelId`：`{provider, id, name, api, reasoning, input, cost, contextWindow, maxTokens}`） | 就绪判定、恢复、new_session 后确认；不返回工具数；未配置模型时 `model` 省略（`NoModel` 判定依据之一）。M0 实测：清单非空而未指定 `--model` 时 Pi **自行**选中首个模型，`model` 非空（§6.9） |
| `get_messages` | — | `{messages:[…]}`（`system` / `user` / `assistant`；assistant 的 `content` 为块数组，失败时 `stopReason:"error"` + `errorMessage`） | 重连 / 切换后渲染历史 |
| `get_available_models` / `set_model` | `{provider, modelId}` | `{models:[Model]}` / 新的 Model 对象 | 设置页；清单来自 `agent/pi/models.json`（ADR-021）；为空即 `NoModel` |
| `get_commands` | — | 命令列表（`source:"skill"`） | 斜杠菜单 |
| `new_session` | — | `{cancelled:false}`，**不产生任何事件** | 新建会话；响应后以 `get_state` 确认新 `sessionFile`（ADR-020）；文件在首条消息时才创建（§6.7） |
| `switch_session` | `{sessionPath}` | `{…}` | 同方向切换；文件头 `cwd` 必须等于本方向工作区（ADR-005） |
| `set_session_name` | `{name}` | — | 重命名；自动命名跳过命令 / 确认同意消息 |
| `get_session_stats` | — | token / cost | 设置页统计（M0 未使用） |
| `get_entries` | — | 会话条目（含 `custom`） | 面试条目对账（可选） |
| `extension_ui_response` | `{id, value\|confirmed\|cancelled}` | — | 响应扩展 UI 请求 |
| 不存在 | `get_session_list` | — | 由 Rust 扫描目录替代（ADR-005） |

扩展侧：`pi.registerCommand(name, {description, handler})` 的 handler **返回 void**（Pi 1.6 扩展 API）；`prompt "/bossagent:health"` 响应中的 `disposition:"handled"` 由 Pi 判定（扩展命令不启动模型回合），不是 handler 的返回值。

**事件（Pi → Rust）**，一次运行的基本顺序：

```json
{"type":"agent_start"}
{"type":"turn_start"}
{"type":"message_start","message":{"role":"user","content":"…"}}
{"type":"message_end","message":{"role":"user","content":"…"}}
{"type":"message_start","message":{"role":"assistant","content":[],"stopReason":"pending"}}
{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"…"}}
{"type":"tool_execution_start","toolCallId":"…","toolName":"mcp__bossagent__search_jobs","args":{}}
{"type":"tool_execution_end","toolCallId":"…","toolName":"mcp__bossagent__send_message","result":{"content":[{"type":"text","text":"{\"ok\":false,\"requiresConfirmation\":true,\"code\":\"CONFIRMATION_REQUIRED\",…}"}],"details":{}},"isError":false}
{"type":"message_end","message":{"role":"assistant"}}
{"type":"turn_end","message":{},"toolResults":[]}
{"type":"agent_end","messages":[],"willRetry":false}
{"type":"agent_settled","aborted":false}
```

`tool_execution_end.result` 是 Pi 的 ToolResult **包装**：`{content:[{type:"text", text}], details:{}}`，另有顶层 `isError`。Pi 文档没有说明 MCP 原始 `structuredContent` 会出现在何处，因此 Rust 解析路径固定为 `result.content[].text` → JSON → BossAgent 信封 `{ok, code, confirmationId, preview…}`，并以顶层 `isError` 区分失败；不依赖 `structuredContent` 字段（§6.6、§14.1）。

| 事件 | 关键字段 | BossAgent 处理 |
|---|---|---|
| `agent_start` / `agent_end` | `messages` `willRetry` | 状态条；`agent_end` **不**视为空闲 |
| `auto_retry_start` / `auto_retry_end` | `attempt` `maxAttempts` `delayMs` `errorMessage` / `success` `attempt` `finalError?` | 透传；界面显示自动重试进度并在渲染时折叠重试产生的错误消息（M6，§9.3）；出错的助手消息仍原样留在 Pi 会话历史里 |
| `agent_settled` | `aborted` | 空闲判定；`aborted:true` → 消息标记"已停止" |
| `turn_start` / `turn_end` | `message` `toolResults` | 工具结果回填 |
| `message_start` / `message_update` / `message_end` | `message` `assistantMessageEvent` | 流式渲染；`message_end` 为权威文本 → 会话索引 / 面试解析 |
| `assistantMessageEvent.type` | `text_start` `text_delta` `text_end` `thinking_*` `toolcall_*` `done` `error` | `text_delta` 直通 UI |
| `tool_execution_start` / `_update` / `_end` | `toolCallId` `toolName` `args` `result`（包装形状，见上）`isError` | 确认卡片状态；解析 `result.content[].text` 为信封，`code=CONFIRMATION_REQUIRED` → 卡片 |
| `extension_ui_request` | `id` `method`（select / confirm / input / editor / notify / setStatus…） | 转发 `extension_ui_response`（§9.8） |
| `entry_appended` | `entry`（`type:"custom"`） | 面试条目 → `interviews::capture` |
| `session_info_changed` | `name` | 会话索引标题 |
| `queue_update` | `steering` `followUp` | UI 显示排队 |

---

## 附录 B：Sidecar JSONL Schema

完整示例见 §9.6；此处给出字段约束（Rust `serde` 反序列化类型）。

**Rust → Python**

| `type` | 必填字段 | 可选字段 |
|---|---|---|
| `ping` | `id` | — |
| `login` | `id` `chrome_profile` `port` | `cookies[]`（应用内扫码后的白名单 Cookie，条目含 `name,value,domain,expires_at`，可带 `path,secure,http_only`）· `headless`（应用内播种为 true）。两字段缺省且不序列化，保持旧外部登录形状；无 Cookie 时每 3 s 长轮询，带 Cookie 时注入后只探针一次（§7.5、§9.6、ADR-025） |
| `collect` | `id` `chrome_profile` `port` `keywords[]` `cities{name→code}` `filters{}` `limits{new_job_target,max_jobs,max_scrolls}` | `existing_job_ids[]`（≤ 5000；命中的岗位不取详情，只回传列表字段，不占 `max_jobs` 名额，ADR-024） |
| `stop` | — | `id`（省略或等于活动任务 id → 请求停止当前任务；其他 id 只回 `done`、不影响在途任务）。`stop` 在主线程内联处理，永不等工作线程 |
| `process_partial` | `id` `file` | `chrome_profile` `port`（快照仍有待补详情时必填，缺失 → `PARSE_ERROR`；没有待补则不碰浏览器） |
| `ocr` | `id` `file` | `dpi=200` |

**Python → Rust**

| `type` | 必填字段 | 可选字段 | Rust 处理 |
|---|---|---|---|
| `log` | `seq` `level` `message` | `keyword` `city` | 任务日志环 + 文件 |
| `progress` | `seq` `keyword` `keyword_index` `keyword_total` `city` `city_index` `city_total` `collected` `added` | `scrolls`（当前组合已滚动屏数；详情批次结束时省略） | `task.update` 事件 |
| `jobs_batch` | `seq` `items[]`（每批 ≤ 20） | — | Rust 最终校验 / 薪资解析 / similarity_key / upsert（`boss_job_id` 必填）；采集与断点续采都即时入库并发 `jobs.updated` |
| `login_state` | `seq` `state`（pending / ok / expired / unknown） | `pid`（`pending` 时上报，Rust 据此登记 Chrome 实例）· `cookie_expires_at`（`ok` 时） | `pending` → `BrowserInstances::register` + 续租；`ok` → 等待 `cookies`；到期时间由 Rust 在账号绑定成功后写 `login.cookie_expires_at.<project_id>` |
| `cookies` | `seq` `items[{name,value,domain,expires_at}]` | 条目可带 `path` `secure` `http_only` | 当前方向 `CookieBucket`（登录：调 `getUserInfo` 绑定统一账号；采集：刷新桶并校验账号），不跨方向回退 |
| `done` | `seq` `id` `stats{collected,added,detail_fetched,stopped}` | `partial_file`（采集结束时仍有待补详情，或被停止且有已补全未发出的岗位；断点续采被停止或仍有待补时） | 任务 → done / stopped；`partial_file` 在工作区内才入库并写进 `stats`，续采整单完成才删快照 |
| `error` | `seq` `id` `code` `message` | `detail`（如 `VERIFY_PAGE` 的 `{url}`；`WorkerError` 收尾成功时可含 `partial_file`，Rust 按 §7.6 校验、入库并保留 failed） | 任务 → failed（`error_code` 保留 sidecar 原码）；`VERIFY_PAGE` 只提示人工处理，不触发平台写 breaker；`LOGIN_TIMEOUT` 为登录长轮询耗尽 |
| `ocr_result` | `seq` `id` `text` | `pages` | 写 `raw_text_path` |

**`jobs_batch.items[]` 字段**：`boss_job_id`(string, 必填) · `encrypt_job_id`(string, 必填；列表 API `encryptJobId`，缺失时由 `url` 正则恢复) · `title` · `company` · `city` · `district` · `salary` · `exp` · `edu` · `desc`（≤ 200 KB）· `url` · `security_id` · `skills[]` · `welfare[]` · `brand{industry,scale,stage}` · `hr{name,title}` · `live_status`（open / closed / unknown）· `raw{}`（≤ 64 KB，可裁剪）。

**错误码**：`COOKIE_EXPIRED` · `VERIFY_PAGE` · `LOGIN_TIMEOUT` · `CHROME_LAUNCH_FAILED` · `PARSE_ERROR` · `NETWORK` · `TIMEOUT` · `INTERNAL`。

---

## 附录 C：错误码总表

REST 为 HTTP 状态 + `code`；MCP 无状态码，以 `structuredContent.code` 表达，数字列为等价含义。

| `code` | HTTP | 含义 | 触发 | UI 处理 |
|---|---|---|---|---|
| `VALIDATION` | 400 | 参数校验失败（含路径越界、消息含 URL / 手机号 / 超长；M2 起还包括：简历扩展名不支持 / 超过 10 MiB（`details.field = "file"`，`reason = unsupported_format \| too_large`）、档案项类型 / 标题 / 熟练度 / 详情不合法或含联系方式、批量 id 越界或跨方向、候选状态非法迁移（`details.field = "status"`，带 `from / to / reachable`）、评估条目不合法且整批被拒；M3 起还包括：建议的 `action` / `risk` 取值未知、`action = needs_confirmation` 却标 `safe`（`safe_without_evidence`）、JD 引用不在岗位 JD 里、建议条目与内容块超条数 / 字数上限、`block_id` 不合规则或重复、接受 `avoid` 的条目（`reason = avoid_not_approvable`）、审阅决定引用重复的条目 / 未知决定值 / 空入参、重新绑定没有带任何档案项、所依据的建议不属于该岗位（`job_mismatch`）、`expected_revision` 在没有简历时传入或在已有简历时缺失（`not_found` / `required`）；M5 起还包括：面试的 `mode` / `difficulty` 取值未知、`question_target` 不是 6 / 8 / 10、`plan_json` 的维度数不在 5–12（`details.field = "plan_json.dimensions"`，`reason = "count"`，带 `min` / `max` / `actual`）、维度 `key` 不合规则 / 重复、`weight` 不在 1–100、权重合计不是 100（`reason = "sum"`）、提纲条数与题量不一致（`field = "plan_json.outline"`，`reason = "count"`，带 `expected` / `actual`）或引用了未知维度（`reason = "unknown"`，带 `allowed`）、`based_on_resume` 不是布尔值；`report_json` 的维度集合与方案不一致（`field = "report_json.dimensions"`，`reason = "mismatch"`，带 `missing` / `unexpected`）、逐题点评与库内已问题目集合不一致（`field = "report_json.questions"`，`missing` 为缺的题号、`unexpected` 为多的题号）、`not_applicable` 的 JD 缺口没有给 `reason`（`field = "report_json.jd_gaps[1].reason"`）、JD 引用不在岗位 JD 里（`field = "report_json.jd_gaps[0].jd_quote"`，`reason = "not_in_jd"`）；面试列表 / 读工具的 `status` 不是 `active` / `completed` / `aborted`，id 不是正整数（MCP 侧带 `details = {field, reason: "invalid"}`）） | 所有入口 | 字段提示；审阅页 / 编辑器定位到条目或内容块；确认卡片与 Agent 按 `details.field` 的完整路径定位方案 / 报告里的那一项 |
| `UNAUTHORIZED` | 401 | 缺少或错误的令牌 | REST / WS / MCP | 重新初始化会话 |
| `FORBIDDEN` | 403 | 令牌无效于该作用域（外部 token 写、方向不匹配） | REST / MCP | 提示无权限 |
| `NOT_FOUND` | 404 | 资源不存在（含他方向资源） | REST / MCP | 通用 |
| `REV_CONFLICT` | 409 | `revision` / `expected_revision` 不匹配 | 定制简历保存（MCP 生成 / 覆盖、REST `PUT /api/tailored/:id`，`details` 带 `expected_revision` / `current_revision`）；建议审阅决定与重新绑定（M3，草案已被重新生成）；`finish_interview` consume 时库内已问题目集合与预览时不一致（M5，`details.reason = "asked_changed"`，F-08-5） | "文件已被修改，请刷新"（AC-07-4）；审阅页重新载入最新草案，未保存的改动作废；面试报告重新 `get_interview` 重读后再预览 |
| `TASK_RUNNING` | 409 | 单槽队列占用 | 启动任务 | 指向运行中任务（AC-02-5） |
| `BROWSER_BUSY` | 409 | 浏览器锁被占 | 页面写 / 登录 / 采集 | "浏览器被采集占用"（AC-10-11） |
| `WRITE_IN_PROGRESS` | 409 | 全局执行器正忙（如 MQTT 消息撞上持锁的页面写），等待超过 110 s（小于 Pi 调用 MCP 工具的 120 s 超时；M4 已实现） | MCP replay / REST execute | "上一条发送仍在执行，请稍后重试"（票据保持 approved） |
| `CDP_PORT_IN_USE` | 409 | CDP 端口（默认 9333，`cdp.port`）被**未登记**的程序占用：不是 DevTools 端点，或监听者不是登记的 pid；已登记实例关闭失败 / 关闭后端口仍被占也归此码并保留登记 | 启动登录 / 采集 / 断点续采前的 CDP 预检（M1）。页面动作（M4）不单独预检：只附加本应用登记的实例，登记实例的端口已连不上按 `CHROMEDRIVER_UNAVAILABLE{reason: attach_failed}` 处理 | 提示关闭该实例或在设置中更换端口；**不附加到未知实例**（AC-02-12、ADR-024） |
| `LOGIN_REQUIRED` | 409 | 登录态缺失或已失效，`can_collect=false`（M1）；没有已登记的已登录 Chrome 实例可供 `debuggerAddress` 附加（M4 起：页面通道在尝试点之前判定，尝试行 `released`、`details = {reason: no_browser_instance, login_state: missing}`；「在浏览器中查看」连不上 CDP → `{reason: browser_unreachable}`） | 启动采集 / 断点续采（M1）；页面动作（招呼 / 换微信 / 页面消息）、只读探针、`POST /api/browser/focus`（M4） | 引导重新登录（登录对话框 / `request_login`）；不新启 Chrome 去做页面动作、不熔断（AC-09-3） |
| `ACTION_DISABLED` | 409 | 页面按钮 disabled / 不满足点击条件（尝试点前；`details.reason = chat_button_disabled` / `exchange_button_disabled`；M4 已实现）；面试不在可操作的状态（M5 已实现）：放弃 / 提交报告 / 执行快捷动作时面试已不是 `active`（「面试已结束，无法放弃」/「面试已不在进行中，无法提交报告」/「面试已结束，无法执行该动作」）、快捷动作绑定的 Pi 会话不是当前会话（「面试所在的 Agent 会话不是当前会话，无法执行该动作」）、面试官还没出题就用提示 / 下一题 / 跳过（「面试官还没有提出题目」） | 招呼 / 换微信；面试的放弃 · 快捷动作 · `finish_interview` consume | 说明原因；不重试、不熔断；尝试行 `released`（不扣额度），换微信的会话行记 `wechat_exchange_state = failed`；面试侧不发提示词、不写行、不出报告（已消费的票据不退还） |
| `CONFIRMATION_MISMATCH` | 409 | 重放参数指纹不一致，或票据跨来源 / 跨方向 / 跨岗位 / 跨通道重放；来源不符时 `details.reason = origin_mismatch`，票据不消费 | 写工具 / execute | 要求重新预览 |
| `CONFIRMATION_NOT_APPROVED` | 409 | 票据仍为 pending，未经独立 UI REST approve | MCP replay / REST execute | 等待 UI 批准；不得写入 |
| `CONFIRMATION_REQUIRED` | 428 | 首次调用写工具 | 写工具 / execute | 渲染确认卡片 |
| `CONFIRMATION_GONE` | 410 | 票据过期 / 已拒绝（含 `superseded`）/ 已用 / 未知（含重启后的内存票据） | 写工具 / execute | "已失效，请重新发起" |
| `CONVERSATION_NOT_FOUND` | 409 | 没有会话的岗位调用 `send_message` / `exchange_wechat`（预览与执行的前置同步：会话以本地 DB 为准，平台 `getGeekFriendList` 里有而本地没有则补建，两边都没有才报错；MQTT 消息通道在尝试点之前发现平台好友列表里没有该会话 → 尝试行 `released`、`details.reason = no_platform_conversation`；好友列表超过 5 页且未找到时是未知，改报 `PLATFORM_UNAVAILABLE{reason:"friend_list_truncated"}`，不得报无会话或产生平台写入） | `send_message` / `exchange_wechat` 预览与执行、`GET /api/conversations/:id` | 提示先发默认招呼或同步会话（AC-10-3） |
| `JOB_CLOSED` | 409 | 岗位 `live_status=closed` 的平台写预览或执行 | 所有平台写 | 停止写入；历史读取不受影响 |
| `INTERVIEW_ACTIVE` | 409 | 当前 Pi 会话已有 `active` 面试（M5 已实现）：`create_interview` 的预览与 consume 各查一次，consume 另有部分唯一索引 `interview_sessions_active_pi` 兜底（撞索引由仓库层按错误信息里的索引名映射为本码） | `create_interview` 预览 / consume | 继续或结束当前面试后再创建（对话页横幅指向进行中的那一场）；报错的 consume 已消费票据，须重新预览 |
| `BOSS_ACCOUNT_MISMATCH` | 409 | 账号不一致：方向登录账号 ≠ 全局统一账号（登录绑定、采集开始与收尾时的 `getUserInfo` 校验；M1）；或平台写执行前在**页面上下文**探针 `getUserInfo` 得到的账号 ≠ `boss.account_id`（M4，`details = {bound_account_id, login_account_id}`）。平台写的身份核对只发生在尝试点之前，尝试点之后不再判定身份 | 登录 / 采集 / 平台写预检（预览与执行）/ 页面动作身份探针 | 切回原账号；禁止自动换绑。平台写明确不一致 → 熔断该动作主 scope（§11.6）：预览 / 执行前核对 → 不发票据、不执行、无尝试行；页面身份探针（已有尝试行）→ 零点击、attempt `released`（不扣额度）。仅登录 / 采集阶段（非平台写）不熔断：任务 `failed`、作废该方向登录态并审计 `account.mismatch`，采集已入库的岗位保留（AC-02-8） |
| `COOKIE_NOT_READY` | 409 | 当前方向内存 Cookie 未导出或已本地判定过期；登录任务结束时 sidecar 没有回 `cookies` 事件（M1） | 登录任务（M1）/ 平台写预览 / `conversation/sync` | 引导刷新登录；不记 rejected、不熔断 |
| `COOKIE_EXPIRED` | 409 | 登录态失效：sidecar 登录探针失败，或 `getUserInfo` 读不到账号（M1）；平台读取（`/web/user` 等）确认失效（M4） | 登录 / 采集 / 断点续采（M1）、历史读取、平台写预检 | 任务 `failed` 并作废该方向登录态（丢弃桶 + 删除持久化到期时间），引导重新登录（AC-09-3）；不记平台发送 rejected、不熔断 |
| `VERIFY_PAGE` | 409 | 落在验证页（`/passport/zp/verify` 等；M1 sidecar `error.detail` 带 `{url}`） | 采集 / 登录 / 断点续采 / 平台写页面动作 | 任务 `failed` 并提示人工处理，浏览器保持打开、**不绕过**；已入库岗位与登录态保留。页面写按 §11.6 矩阵熔断（`page_write`，招呼 / 消息同时 `send`）+ 横幅（AC-10-7） |
| `THROTTLED` | 429 | 小于最小发送间隔（`throttle.min_interval_s`，按账号跨方向共享；`details.retry_in_s`） | 招呼 / 消息的预览预检（不发票据）与执行终检（票据已消费、无尝试行） | 显示剩余等待秒数（AC-10-4） |
| `DAILY_LIMIT` | 429 | 当日新招呼达上限（`throttle.daily_greetings`；`details = {count, limit}`；只拦招呼） | 招呼的预览预检与执行终检 | 显示次日恢复 |
| `EVIDENCE_MISSING` | 422 | 缺少证据：`safe` 的建议或事实型内容块没有任何绑定（`reason = no_binding`）；引用的建议条目在当前版本里不存在（`unknown_item`，编号每个版本重新分配）。`details` 定位到 `item_id` / `suggestion_item_id` / `block_id`；面试报告的证据标为回答原文却没有给 `quote`，或 `quote` 不是本场任何一条回答的子串（M5，`reason = "quote_not_in_answer"`，`details.field` 定位到 `report_json.questions[0].weaknesses[0].evidence[0].quote`，`details.question_no` 为题号） | Agent 保存建议草案 · 审阅决定 / 重新绑定 · 定制简历保存（M3 已实现）；`finish_interview` 预览 / consume（M5） | 标记 `needs_confirmation`（AC-07-1）；审阅页定位到条目；面试报告改为逐字引用回答，或把证据来源改成 `to_confirm` |
| `EVIDENCE_NOT_CONFIRMED` | 422 | 证据未确认：绑定的档案项为 pending / rejected（`not_confirmed`，`details.profile_item_ids`）；要接受的条目风险不是 `safe`（`not_safe`，带 `risk`）；正文引用的建议条目未被接受（`not_approved`，带 `decision`）；所依据的草案尚未审阅（`not_reviewed`）；面试报告的证据标为档案事实，却指向未确认的档案项（M5，`reason = "not_confirmed"`，`details.question_no` + `profile_item_ids`） | 同上；定制简历生成前的检查；`finish_interview` 预览 / consume（M5） | 跳转档案确认（AC-03-2）；「我确认这段经历属实」后重新绑定 |
| `EVIDENCE_CROSS_PROJECT` | 422 | 绑定的档案项或所依据的建议属于其他方向——方向内查询里缺席的 id（已删除的档案项同样如此，两者不区分）；面试报告的证据 `ref` 指向别的方向的档案项（M5，`reason = "other_project"`，`details.question_no` + `profile_item_ids`） | 同上；`finish_interview` 预览 / consume（M5） | 拒绝 |
| `EVIDENCE_STALE` | 422 | 评估已过期：评估之后改过文本、未重新绑定就接受（`text_changed`）；正文里建议来源块的文本 ≠ 已接受的文本（`text_hash`，带 `expected_sha256` / `actual_sha256`）；`suggestion_revision` 不是当前版本（`revision`，带 `expected_revision` / `current_revision`） | 审阅决定 · 定制简历保存 | 要求重新绑定（AC-07-5）；重新读取最新草案 |
| `PARSE_FAILED` | 422 | 简历解析失败：`details.reason = encrypted`（需要口令的 PDF）/ `corrupt`（文件损坏或取不出文本层）；两者都**不入库、不落盘**（M2 已实现，ADR-026） | 上传 | 加密：提示解除保护后重新上传；损坏：提示换文件或改传 Markdown / 文本版 |
| `PLATFORM_UNAVAILABLE` | 502 | 平台 / 浏览器不可用（非风控）：HTTP 非 2xx / 非 JSON / 超时、MQTT CONNECT / CONNACK 失败、岗位缺少 MQTT 收件人标识（`mqtt_target_missing`）、页面步骤失败（卡片 / 会话项 / 按钮定位不到或没有坐标、脚本超时、会话失效；`details.reason` 为步骤名）、「在浏览器中查看」失败 | 平台读接口、发送、页面动作、只读探针、`POST /api/browser/focus` | 不熔断；尝试点之前（含预览）可重新预览，页面通道落 `released` 尝试行；点后 `unverified` 进待核对 |
| `PLATFORM_REJECTED` | 502 | 平台明确业务拒绝，三种来源：(a) MQTT PUBLISH 之后下行报文带非零业务码且不含消息负载（`detail.code`，熔断原因 `publish_rejected:<码>`）；(b) 页面点击之后落在安全验证页（`detail.reason = verify_page`）；(c) 平台**读**接口返回风控码 9 / 36 / 37 或其它非 0 码（`details.code`，ADR-023）。前两种是 `completed + rejected` 的尝试结果而不是报错；第三种是报错 | (a) MQTT 招呼 / 消息；(b) 页面招呼 / 消息 / 换微信；(c) 任意 wapi 读取 | (a)(b) 熔断（F-10-10 / §11.6 矩阵）并返回 `rejected`；(c) **不熔断**——预览阶段直接报错、不发票据，尝试点之前 `released`，尝试点之后的核验阶段落 `unverified`。身份不一致不计入此项（见 `BOSS_ACCOUNT_MISMATCH`） |
| `BREAKER_OPEN` | 503 | 对应 scope 已熔断（`details = {scope, reason, tripped_at}`；预览预检与执行终检对所有方向生效，重启不自动解除） | 平台写预览与执行 | 指向最小熔断面板 / 设置页解除（AC-10-12） |
| `PI_UNAVAILABLE` | 503 | Pi 未运行且重启失败；读不到当前 Pi 会话 id（M5：`create_interview` 预览 / consume 先于岗位查找报此码）；Agent 不在当前方向的会话里运行（M5：`POST /api/interviews/:id/to-suggestions`） | 对话、切换方向；面试的创建与转入简历建议 | "Agent 未就绪"（含安装指引）；面试侧提示 Agent 不在当前方向的会话里 |
| `SIDECAR_UNAVAILABLE` | 503 | Python / sidecar 不可用（拉不起，或 `STOP_TIMEOUT` / 协议错误后重启失败） | 启动登录 / 采集 / 断点续采 | 环境检测指引（AC-09-1）；此时不占任务槽位与浏览器锁 |
| `CHROMEDRIVER_UNAVAILABLE` | 503 | `chromedriver.exe` 未找到（设置 `chromedriver.path` → `<HOME>/driver/` → PATH）、启动后即退出或 10 s 内未就绪、端口被其他程序占用且不是 ChromeDriver；与 Chrome 大版本不匹配由环境检测（`GET /api/env`）单独标红，执行时表现为新建会话失败（`details.reason = attach_failed`） | 页面动作 / 只读探针（尝试点之前 → 尝试行 `released`、不熔断）、`GET /api/health` | 环境检测指引（AC-10-7） |
| `INTERNAL` | 500 | 未分类错误 | — | 通用 + 日志 ID |

非错误结果（`ok:true`；MCP `structuredContent` 与 REST 同构）：平台写预览在预览阶段就判定目标已达成时返回 `requires_confirmation: false` + `outcome{status, attempt: null, conversation, warnings}`；执行返回 `outcome`。`outcome.status`（M4 已实现）共八种：`already_greeted`（AC-10-9）· `already_exchanged`（AC-10-6）· `already_sent`（5 分钟窗口，没有尝试行）· `greeting_verified` · `message_verified` · `exchange_verified` · `unverified`（待核对，附「不会自动重发」提示）· `rejected`（平台对本次写入的明确拒绝，执行流程终结并按 §11.6 熔断）。其中三种 `*_verified` 在尝试行里统一记 `result = verified`，故尝试表的 `result` 取值是 `verified / already_greeted / already_sent / already_exchanged / unverified / rejected / not_sent`。`not_sent` 不是工具返回值，而是人工核对 `resolve` 写入的 `platform_write_attempts.result`（释放预占、不熔断）。

**任务终态 `error_code`**（仅用于任务记录 `tasks.error_code` / `TaskView`，不代表用户其余请求失败；Rust 自判的码是 `tasks::service` 与 `storage::repos::tasks` 的 `ERROR_*` 常量）：`TASK_ORPHANED`（启动对账，§12.5）· `LOGIN_TIMEOUT`（登录长轮询耗尽 10 min 租约）· `COOKIE_EXPIRED` · `COOKIE_NOT_READY` · `VERIFY_PAGE` · `CHROME_LAUNCH_FAILED` · `PARSE_ERROR` · `NETWORK` · `TIMEOUT`（采集超过 6 小时上限）· `INTERNAL` · `SIDECAR_EXITED`（运行中 sidecar 进程退出，§12.1）· `SIDECAR_PROTOCOL`（sidecar 输出累计 100 行无法解析）· `SIDECAR_EVENT_LOST`（Rust 的 sidecar 事件订阅 `Lagged`；已丢失事件，任务失败并重启 sidecar）· `STOP_TIMEOUT`（`stop` 后 15 s 内未确认，ADR-024）· `BOSS_ACCOUNT_MISMATCH`。sidecar 上报的码由 `task_error_code` 原样落任务；`SIDECAR_PROTOCOL`、`SIDECAR_EVENT_LOST` 与 `STOP_TIMEOUT` 会立即重启 sidecar，`SIDECAR_EXITED` 之后由下一个任务的 `ensure_sidecar` 重新拉起。

---

## 附录 D：WebDriver 脚本与选择器清单

约定见 §9.7。M4 已实现的 17 个脚本以独立 JS 文件放在 `backend/src/browser/scripts/*.js`，由 `browser/scripts.rs` 用 `include_str!` 嵌入并在首行拼 `/*bossagent:<name>*/` 标记（`scripts::ALL` 列出全部「名字 → 常量」）。标记供 `tests/common/webdriver_mock.rs` 路由与日志识别，测试从不求值 JS；JS 文件本身不含标记，可用 `node --check` 校验语法。等待类脚本走 `POST /session/{id}/execute/async`（事件驱动 + 超时兜底，HTTP 超时 = 期限 + 5 s），其余走 `execute/sync`（HTTP 超时取新会话的 `script` 超时 60 s + 5 s 余量）。所有脚本只返回 JSON 可序列化对象；返回值里没有 Cookie，Rust 不把页面文本写进尝试行、日志与探针报告。

标 ✱ 的选择器是**候选**（多候选兜底，脚本用 `candidates` 上报每个候选的命中数）。**截至 v0.12（2026-12-06）这些候选仍未在真实页面验证**：自动化只连进程内 `webdriver_mock`，真实页面上的命中情况要等 §14.2 M4 #11 的只读探针跑完、把诊断 JSON 回写后才能固化。固化只改 JS 文件里的候选列表，不改 Rust 流程、尝试点语义与「只按 id 命中、只按标记点击」的规则。

| 脚本（标记名） | 执行 | 用途 | 参数（`args`） | 返回与调用方规则 | 期限 |
|---|---|---|---|---|---|
| `detect_page_state` | 同步 | 登录 / 验证页判定（每个页面步骤前后） | — | `{url, loggedIn, verifyPage, loginForm, bodyLength, title}`。URL 含 `/web/user` → 未登录（本地 `COOKIE_EXPIRED{logged_out}`，不熔断）；URL 含 `/passport/zp/verify` 或正文含「安全验证」→ 验证页（`VERIFY_PAGE{verify_page}`，按 §11.6 熔断；验证页优先于登录页）。Rust 只保留截断到 200 字的 URL 与原因键 | 兜底 |
| `read_page_identity` | 异步 | 页面上下文身份探针（只在尝试点之前） | — | `{ok, accountId, code}` 或 `{ok:false, error}`：页面内 `fetch('/wapi/zpuser/wap/getUserInfo.json')`，脚本内 3 s 没有结果按失败返回；Rust 侧规则见 §9.7「身份探针」 | 8 s |
| `wait_for_card` | 异步 | 等待岗位卡片出现 | `[encryptJobId, title, company, timeoutMs]` | `{found, byText, timeout, href, count, cardCount, cardText, candidates}`。只认 `a[href*='/job_detail/<encryptJobId>']`；`byText = true` 是「标题 + 公司」文本兜底命中 → 调用方拒绝点击（`job_card_not_located_by_id`，AC-10-10）；`found = false` → `job_card_not_found` | 10 s |
| `scroll_into_view` | 同步 | 把岗位卡片滚到视口中间 | `[encryptJobId]` | `{ok, found}` | 兜底 |
| `read_card` | 同步 | 读卡片字段（薪资私有区数字就地解码）；只读探针使用 | `[encryptJobId]` | `{found, href, title, company, salary, area, tagCount}` | 兜底 |
| `click_center` | 同步 | 定位目标并算出视口中心坐标，供 W3C Actions 点击 | `[target]`，`target = {encryptJobId?, selector?, text?}`（按 `encryptJobId` → `selector` → `text` 定位；`selector` 可为数组，同一选择器多个命中优先取可见的） | `{found, how, x, y, w, h, visible, occluded, inViewport}`。预检与真实点击共用 Rust 安全分类：必须 `found && visible && inViewport && !occluded`，坐标为有效非负数，字段缺失 / 类型错误也拒绝；否则尝试点之前为 `*_not_clickable`，尝试点之后为 `Clicked::NotPerformed{reason}`（`target_not_found` / `target_not_visible` / `target_outside_viewport` / `target_occluded` / `target_state_unreadable` / `invalid_coordinates`），两种情况都不发 Actions、不做 DOM 兜底，点后只转 `unverified` | 兜底 |
| `dom_click` | 同步 | 回退：对同一目标直接调 DOM `click()` | `[target]`（同上） | `{clicked}`。只有 chromedriver **明确拒绝** Actions 才回退，尝试行与审计记 `fallback_click = true` | 兜底 |
| `wait_for_detail_panel` ✱ | 异步 | 点卡片后等待右侧详情面板并核对是不是目标岗位 | `[encryptJobId, bossJobId, title, company, timeoutMs]` | `{ready, timeout, aligned, present, hrefMatch, idMatch, titleMatch, companyMatch, title, company, jdLength, href, chatButton, candidates}`。`aligned` = 面板里有同一 `encrypt_job_id` 的链接，或 `ka` / data 属性命中 `boss_job_id`（标题 + 公司只是旁证）；未对齐 → `detail_panel_misaligned`，不点「立即沟通」 | 10 s |
| `read_chat_button` ✱ | 同步 | 详情面板「立即沟通」按钮的文案 / 可用性（只读，不点） | — | `{found, selector, clickSelector, text, ka, href, disabled, visible, alreadyGreeted, candidates}`。泛化选择器只用于 `candidates` 诊断；只有文案精确等于「立即沟通」或明确已沟通文案「继续沟通 / 已沟通 / 聊过 / 继续聊」才打 `data-bossagent-chat` 标记，未知 / 缺失 / 仅前缀相似文案由 Rust 独立按 `text` 再分类后以 `chat_button_text_unknown` 拒绝（不信任 `alreadyGreeted`）。`found = false` → `chat_button_missing`；明确已沟通 → 不点击（AC-10-9）；`disabled` → `ACTION_DISABLED{chat_button_disabled}`。`clickSelector` 只指向命中的那个元素 `[data-bossagent-chat="1"]`（读取前清理旧标记），调用方不在整页里按文本模糊找 | 兜底 |
| `open_chat_page` ✱ | 异步 | 聊天页里定位目标岗位的会话列表项（不点击、不切换会话） | `[bossJobId, encryptJobId, title, company, timeoutMs, mark]` | `{aligned, how, listSelector, itemCount, itemText, itemSelector, selectedTitle, selectedJobTitle, inputCandidates, candidates}`。没找到 → `chat_item_not_found`；`how` 只认 `bossJobId` / `encryptJobId`，仅凭文本命中 → `chat_item_not_located_by_id`（AC-10-24）；`mark = true` 时给命中的列表项打 `[data-bossagent-target="1"]` 标记并返回 `itemSelector`，供 Actions 精确点击同一项；切换后 `selectedJobTitle` 是对话头部的旁证（读得到且对不上 → `chat_header_misaligned`） | 8 s |
| `wait_for_chat_input` ✱ | 异步 | 等待聊天页输入框与发送按钮出现 | `[timeoutMs]` | `{inputFound, sendFound, inputSelector, sendSelector, timeout, candidates}`；`sendSelector` 没有选择器命中时为 `text:发送`（按文本找）。缺任一 → `chat_input_missing` | 8 s |
| `type_and_send_chat` ✱ | **写** | 页面消息通道（`channel: page`）：把文本逐字写入输入框，再点击「发送」 | `[text, sendSelector, timeoutMs]` | `{sent: true}` 或 `{sent:false, reason}`（`input_not_found` / `text_mismatch` / `send_not_found` / `timeout` / `error`）。唯一的写脚本（`scripts::WRITE_SCRIPTS`），只在尝试点 `message_send_click` **之后**由 `messaging::execute` 执行，调用之前必须已持久化 `attempted`；正文只作为脚本参数经回环 HTTP 传递，返回值不含正文与页面文本；只读探针从不执行它 | 15 s |
| `read_exchange_state` ✱ | 同步 | 当前打开的会话里「换微信」按钮与交换微信卡片的数量（只读，不点） | — | `{cards, selectorCards, textCards, cardsReadable, scopeSelector, cardCandidates, button_present, button_enabled, button_text, button_selector, button_by_text, buttonCandidates, clickSelector, tooltip, messageItems, candidates}`。权威 `cards` 只取可靠聊天区域内结构选择器命中数，`> 0` → 已换过（AC-10-6）；包含「交换微信」的普通文本只进入 `textCards` 诊断，不计入事实。无可靠聊天区域时返回 `cards = null / cardsReadable = false / scopeSelector = null`，不得回退整页或把不可读当 0；`cards_of` 拒绝缺失 / null / 非法数量及显式 `cardsReadable != true`（兼容旧 mock 时，完全缺少该字段仍可凭有效 `scopeSelector + cards` 读取），不可读在点前保守失败、点后转 `unverified`。没有按钮 → `exchange_button_missing`；不可用 → `ACTION_DISABLED{exchange_button_disabled}`；`clickSelector` 是标记 `[data-bossagent-exchange="1"]` | 兜底 |
| `read_last_outgoing` ✱ | 同步 | 当前会话最后一条本人发出的消息（旁证；只读探针使用） | — | `{found, text, marker, count, candidates}`；Rust 只上报文本长度，不把 `text` 写进报告或日志 | 兜底 |
| `detect_greeting_dialog` ✱ | 异步 | 点「立即沟通」后是否弹出招呼语弹窗，并给出弹窗内「发送」按钮的唯一定位选择器 | `[timeoutMs]` | `{present, selector, candidates}`。没有弹窗 → `present = false`（平台直接建立会话）；有弹窗 → 只在弹层容器内找文案恰为「发送」的按钮，给该元素打 `data-bossagent-greeting-send="1"` 且 `selector` 只返回 `[data-bossagent-greeting-send="1"]`，不再拼接弹层与泛化按钮选择器；每轮先清理旧标记。找不到精确按钮 → `selector` 为空，不点击 | 3 s |
| `detect_exchange_confirm` ✱ | 异步 | 点「换微信」后是否出现确认弹层，并给出确认按钮的定位选择器 | `[timeoutMs]`（`0` = 只看当前有没有弹层） | `{present, selector, layer, candidates}`。确认按钮文案为「确定 / 确认 / 同意 / 同意交换 / 继续」之一，命中元素打标记 `[data-bossagent-exchange-confirm="1"]`，`selector` 即该标记；换微信流程在**点击之前**也用它（`timeoutMs = 0`）看页面上有没有未处理的弹层，有则不点（`exchange_popup_unexpected`） | 5 s |
| `decode_salary` | 同步 | 薪资私有区数字解码（U+E030–U+E039 → 0–9） | `[text]` | `{text}`。目前没有 Rust 调用方（`read_card` 已就地解码），保留备用 | 兜底 |

「期限」是 Rust 调用方传给 `execute/async` 的等待上限（§9.7「等待」）；「兜底」指同步脚本没有自己的期限，只受 HTTP 超时约束。

**真实点击不是脚本**。「立即沟通」、招呼语弹窗里的「发送」、「换微信」、确认弹层里的「确定」都是 WebDriver Actions 对坐标的点击（`Session::click` → `click_center` 取坐标 → Actions → chromedriver 明确拒绝时 `dom_click` 回退），只由 `messaging::execute` 在尝试点之后经 `greet::send` / `message::send` / `wechat::send`（后两者之外的弹层确认在 `page::click_then_confirm`）发出。点岗位卡片、点会话列表项属于只读导航点击（尝试点之前）；只读探针只可能点岗位卡片（`open_detail` 打开时，且只在按 `encrypt_job_id` 精确命中时），计入报告的 `clicks`。

**选择器候选（✱ 全部待验证；每个脚本按列出顺序取首个命中）**：

| 元素 | 候选 | 用在哪 |
|---|---|---|
| 岗位列表页 | `https://www.zhipin.com/web/geek/jobs/?query=<岗位标题>&city=<城市码>`（导航由 Rust 完成；城市码：调用方指定 → 岗位城市 → 全国） | `greet::open`、探针 `greet` |
| 岗位卡片 | 锚点 `a[href*='/job_detail/<encrypt_job_id>']`（放宽 `a[href*='<encrypt_job_id>']`）；容器 `li.job-card-wrapper` · `.job-card-body` · `.job-card-box` · `.job-card-left` · `.job-list-box li`；字段 `.job-name` · `.company-name` · `.salary` · `.job-area` · `.tag-list` | `wait_for_card`、`scroll_into_view`、`read_card` |
| 详情面板 | 容器 `.job-detail-container` · `.job-detail` · `.job-primary` · `.detail-container` · `[class*="job-detail"]`；JD `.job-sec-text` · `.job-detail-section` · `.job-desc` · `.job-sec .text` ✱ | `wait_for_detail_panel` |
| 「立即沟通」 | `.job-detail-container .btn-startchat` · `.btn-startchat` · `a[ka*='startchat']` · `a[ka*='continue']` · `.btn-continue` · `.job-detail-container .op-btn` · `.job-detail-container a.btn` · `.job-detail-container .btn`；文本兜底只认「立即沟通」或已沟通文案 ✱ | `read_chat_button` |
| 招呼语弹窗 | `.dialog-wrap` · `.dialog-container` · `.greet-dialog` · `[class*="greet-dialog"]` · `[class*="greet"]` · `[role="dialog"]` · `.modal` · `[class*="dialog"]`；按钮 `.btn-sure` · `.btn-primary` · `.btn-submit` · `.btn` · `button` · `a.btn` · `a`（文案须恰为「发送」）✱ | `detect_greeting_dialog` |
| 聊天页 | `https://www.zhipin.com/web/geek/chat`；会话列表 `#user-list li` · `.user-list li` · `li[role="listitem"]` · `.chat-user-list li` · `.user-item` · `[class*="friend-list"] li` · `[class*="user-list"] li`；对话头部 `.chat-title` · `.name-box` · `.chat-header .name` · `[class*="chat-title"]` · `.header .name`；头部职位 `.chat-header .job-name` · `.name-box .job-name` · `.chat-title .job-name` · `[class*="header"] [class*="job"]` ✱ | `open_chat_page` |
| 输入框 / 发送 | 输入 `.chat-input` · `.chat-input[contenteditable]` · `[contenteditable="true"]` · `.input-wrap [contenteditable]` · `textarea.chat-input` · `#chat-input`；发送 `.btn-send` · `button.btn-send` · `.send-btn` · `button[class*="send"]` · `a[class*="send"]`（都没有命中时按「发送」文本）✱ | `wait_for_chat_input`、`type_and_send_chat` |
| 「换微信」 | 按钮 `.btn-exchange` · `[ka*='exchange']` · `.exchange-btn` · `button[class*="exchange"]` · `a[class*="exchange"]` · `.chat-op .exchange`（兜底按文本）；确认弹层 `.exchange-tooltip` · `[class*="exchange-tooltip"]` · `[class*="exchange"] [class*="tooltip"]` · `.dialog-wrap` · `.dialog-container` · `[role="dialog"]` · `.modal` · `[class*="dialog"]`；交换卡片 `.exchange-card` · `[class*="exchange-card"]` · `[class*="exchange-wechat"]` · `.exchange-wechat-card` · `[class*="card"][class*="wechat"]`；聊天区域 `.chat-conversation` · `.chat-content` · `.chat-main` · `.chat-box` · `.geek-chat` · `#chat` · `[class*="chat-container"]` · `[class*="chat-wrap"]` ✱ | `read_exchange_state`、`detect_exchange_confirm` |
| 消息条目 / 本人标记 | `.message-item` · `[class*="message-item"]` · `[class*="message-list"] > li`（`read_last_outgoing` 另有 `.chat-message-item` · `.message-content`）；本人 `.item-myself` · `.myself` · `[class*="myself"]` · `[class*="self"]` · `[class*="right"]` · `.is-me` · `[data-self="true"]`；文本 `.message-text` · `.text` · `.content` · `[class*="text"]` ✱ | `read_exchange_state`、`read_last_outgoing` |
| 历史里的交换卡片（平台接口，非页面） | 消息对象顶层或 `body` 下的键 `exchangeCard` · `isExchangeCard` · `wechatExchange` · `wechatExchangeCard` · `exchangeWechat` · `wechatCard`（`zhipin::mask::EXCHANGE_MARKERS`，命中即整体替换为 `[交换微信卡片]`）✱ | `mask_message` |

**人类化点击**：`Session::click` 先用 `click_center` 取中心坐标，再发 W3C Actions `pointerMove`（80–150 ms）→ `pointerDown` → 停顿 50–120 ms → `pointerUp`，随后 `DELETE /session/{id}/actions` 释放动作；同一会话两次点击之间至少间隔 300–900 ms（抖动值取自随机 UUID 的低 3 字节，不引入 `rand`）。只有目标通过统一安全分类、且 chromedriver **明确拒绝** Actions 时才回退 DOM `click()` 并记 `fallback_click = true`；不安全目标两种点击都不执行；连不上 / 超时 / 会话失效原样上抛，不回退（§9.7）。

**只读探针的步骤**（`POST /api/dev/page-probe`，`flow = greet | message | exchange`，可选 `open_detail` / `city`）：`page_guard`（登录页 / 验证页 → 记录并停止，零点击）→ `identity`（只记录账号是否与绑定一致，不阻断、不熔断）→ `greet`：导航列表页 → `wait_for_card` → `scroll_into_view` → `read_card` →（`open_detail`）点卡片 → `wait_for_detail_panel` → `read_chat_button`；`message` / `exchange`：导航聊天页 → `open_chat_page`（不打标记、不点击）→ `wait_for_chat_input` / `read_exchange_state`（`message` 另读 `read_last_outgoing`）。每步记 `{step, ok, error?, data?, ms}`，`data` 是脚本返回的诊断（候选命中数、对齐标志）；会话列表项文本与最后一条消息只上报长度。

---

## 附录 E：Skill 与工具确认矩阵

| Skill | 主要工具（读） | 主要工具（写，需确认） | 平台写（额外防护） | 对应 PRD |
|---|---|---|---|---|
| `job-search` | `search_jobs` `get_job` `get_project` `get_task_status` `get_login_state` | `update_project_config` `request_login` `start_collection`；`stop_collection`（写工具但**免确认**：停止不涉及平台写与业务数据，Agent 可直接执行） | — | §3.2、§3.6 |
| `resume-match`（M2 已随包，`tests/skills.rs` 校验工具名） | `get_resume` `get_profile` `get_project` `search_jobs` `get_job` `list_candidates` | `upsert_profile_items` `confirm_profile_items` `update_project_config` `save_job_assessments` `set_candidate_status` | — | §3.3、§3.5 |
| `tailor-resume`（M3 已随包，`tests/skills.rs` 校验工具名） | `get_job` `search_jobs` `get_profile` `get_resume_suggestions` `list_tailored_resumes` `get_tailored_resume` | `save_resume_suggestions` `save_tailored_resume` | — | §3.7 |
| `hr-communication`（M4 已随包，`tests/skills.rs` 校验工具名） | `get_job` `search_jobs` `get_conversation` `list_conversations` | `send_greeting` `send_message` `exchange_wechat` | 统一账号 · 全局执行器 · 保守预占 · 节流 · 熔断 · 锁 · 全文进入票据指纹（消息）/ 平台默认招呼语（招呼） · 核验 · 审计（§11.6） | §3.9 |
| `mock-interview`（M5 已随包，`tests/skills.rs` 校验工具名） | `get_job` `get_profile` `list_interviews` `get_interview` | `create_interview` `finish_interview` | —（不触达平台：面试只在 Agent 与用户之间进行，报告与建议都落在本地方向内；`finish_interview` consume 以预览时的已问题目集合为准） | §3.8 |

矩阵解读：读工具 `readOnlyHint=true`，直接执行；写工具首次调用返回 `CONFIRMATION_REQUIRED` 的 pending 预览，只有 UI REST approve 后才允许 Agent 重放——唯一例外是 `stop_collection`（免确认）；平台写工具（`send_greeting` `send_message` `exchange_wechat`）额外标 `destructiveHint=true`、`readOnlyHint=false` 并经 §11.6 全部层（M4 已实现；它们不经通用的 `preview_action`，而经 `messaging::preview` / `messaging::execute`，票据带文本哈希）。`tailor-resume` 必须在审阅后重新读取建议，多岗位沟通不得内部排队，每个岗位重新预览确认。

截至 v0.13 的目录共 32 个工具 = 16 读 + 16 写，即 PRD 规划的全量（`tests/mcp_tools.rs`、`tests/pi_smoke.rs` 校验数量；M1 11 个、M2 18 个、M3 23 个、M4 28 个、M5 起 32 个）：读 `list_projects` `get_project` `get_task_status` `get_login_state` `search_jobs` `get_job` `get_conversation` `list_conversations` `get_profile` `get_resume` `get_resume_suggestions` `list_tailored_resumes` `get_tailored_resume` `list_candidates` `list_interviews` `get_interview`；写 `create_project` `update_project_config` `request_login` `start_collection` `stop_collection`（免确认）`upsert_profile_items` `confirm_profile_items` `set_candidate_status` `save_job_assessments` `save_resume_suggestions` `save_tailored_resume` `send_greeting` `send_message` `exchange_wechat` `create_interview` `finish_interview`。面试的两个写工具（M5 已实现）与 `save_resume_suggestions` 同一骨架：预览把完整规范参数（方案含题纲 / 报告全文）写进票据指纹，`create_interview` 的预览与 consume 都只认 Agent 当前 Pi 会话，题纲只经 `get_interview` 回到 Agent、不出 REST / UI（ADR-030）。

---

## 附录 F：settings 键全集

| 键 | 类型 | 作用域 | 默认 | 校验 | 说明 |
|---|---|---|---|---|---|
| `current_project` | int | 全局 | — | 必须存在 | 当前方向 |
| `boss.account_id` | string | 全局 | — | 首次登录后不可由设置 API 修改 | 全方向统一 BOSS 账号稳定 ID |
| `project.<id>.model` | string | 方向 | — | `provider/modelId` 须在 `get_available_models` 中（来源 `agent/pi/models.json`，ADR-021） | Pi 启动 `--model`；启动时经 `set_model` 恢复 |
| `throttle.min_interval_s` | int | 全局 | 60 | 30–3600 | 招呼 / 消息共用的账号级最小尝试间隔（按 `throttle.last_send_ts` 计）；换微信不占此额度（PRD §10-9）。读取时夹到合法范围；M4 起可经 `PUT /api/settings` 写入，M6 起设置页「沟通与浏览器」分区有输入框 |
| `throttle.daily_greetings` | int | 全局 | 10 | 1–50 | 每日新招呼尝试上限（只拦招呼、不拦消息） |
| `throttle.last_send_ts` | string | 全局 | — | Unix 秒整数串 | 最近一次 greeting / message 越过尝试点的时间：T2 事务内写入（尝试点之前的失败不需要退还），补录「未发送」时按预占记录精确回退；换微信不写任何节流键。由服务端维护 |
| `throttle.greeting_count.<yyyy-mm-dd>` | string | 全局 | — | 非负整数串 | 当日（本地日期，取不到本地时区按 UTC）已尝试的新招呼数：T2 写入、补录「未发送」时回退；旧日期的键不清理（每天最多一个）。由服务端维护 |
| `breaker.send.open` | string | 全局 | 缺失 = 关闭 | `true` / `false` | 发送类 scope（招呼 / 消息的主 scope；§11.6）。触发只来自三种明确信号：MQTT PUBLISH 后的业务拒绝码 `publish_rejected:<码>`、点击后落在验证页 `verify_page`、明确账号不一致 `account_mismatch`；由 `trip` 先落库再更新内存镜像，重启不自动解除 |
| `breaker.send.reason` | string | 全局 | — | 固定词汇 | send 首次触发的原因（已打开时保留首次的原因与时间） |
| `breaker.send.tripped_at` | string | 全局 | — | ISO 8601 | send 首次触发时间 |
| `breaker.page_write.open` | string | 全局 | 缺失 = 关闭 | `true` / `false` | 页面动作 scope（换微信的主 scope；招呼 / 消息的页面通道另查它）：验证页 `verify_page`（招呼 / 消息同时打开 `send`）、换微信前的明确账号不一致 `page_identity_mismatch` / `account_mismatch` |
| `breaker.page_write.reason` | string | 全局 | — | 固定词汇 | page_write 首次触发的原因 |
| `breaker.page_write.tripped_at` | string | 全局 | — | ISO 8601 | page_write 首次触发时间 |
| `cdp.port` | int | 全局 | 9333 | 1024–65535 | sidecar 启动 Chrome 的 CDP 端口（BossAgent 自有默认，非来自 BossFlow）；设置页「沟通与浏览器」分区可改（M6）；每次登录 / 采集前先试绑定判断端口空闲（无人监听零延迟），被外部占用 → `CDP_PORT_IN_USE`（§4.4 规则 4）。页面动作不单独做 CDP 预检，只附加本应用登记的实例 |
| `chromedriver.port` | int | 全局 | 9515 | 1024–65535 | Rust 启动 `chromedriver.exe --port`（ADR-022）；端口上已有可用的外部 chromedriver 时直接沿用（退出不结束），被其它程序占用 → `CHROMEDRIVER_UNAVAILABLE`。经 `PUT /api/settings` 或设置页「沟通与浏览器」分区修改（M6） |
| `chromedriver.path` | string | 全局 | 自动检测 | 空串或存在的文件 | 为空时按 `<HOME>/driver/chromedriver.exe` → PATH 检测；与 Chrome 大版本是否一致只在环境检测（`GET /api/env`）里判断，运行时不拦截（不匹配会在新建会话阶段报 `CHROMEDRIVER_UNAVAILABLE`）。自动下载（Selenium Manager）为 P1，未做；经 `PUT /api/settings` 或设置页「沟通与浏览器」分区修改（M6） |
| `pi.package_dir` | string | 全局 | `%APPDATA%\npm\node_modules\@earendil-works\pi-coding-agent` | 目录存在且含 `package.json` | 用户覆盖 Pi 包目录；兜底 `cmd /c npm root -g`（ADR-003） |
| `login.cookie_expires_at.<project_id>` | string | 方向 | — | ISO 8601 | 当前方向 Cookie 登录状态展示（`wt2` / `__zp_stoken__` / `bst` 三者最晚到期）；由登录 / 采集任务在账号校验通过后写入（`bind_account`），Cookie 失效或账号不一致时删除（`invalidate_login`）；设置 API 不可改写。进程重启后内存桶丢失，仅凭此键仍判 `available`（AC-02-1） |
| `filters.meta.cache_json` | string | 全局 | 编译期内置常量（非 seed） | JSON | 筛选项缓存（12 h）；内置回退为编译期常量，不走 V2 迁移（ADR-014） |
| `filters.meta.fetched_at` | string | 全局 | — | ISO 8601 | |
| `mcp.external_token_hash` | string | 全局 | — | sha256 hex | 外部客户端 token（P1） |
| `schema_version` | int | 全局 | 迁移写入 | — | 诊断用 |
| `ui.locale` | string | 全局 | `zh-CN` | 枚举 | 12.4 |
| `ui.theme` | string | 全局 | `system` | `light` / `dark` / `system` | 12.4 |

写入规则：`PUT /api/settings` 按键校验类型与范围，越界 → `VALIDATION`；`boss.account_id`、`throttle.last_send_ts`、`throttle.greeting_count.*`、`login.cookie_expires_at.*`、`filters.meta.*`、`schema_version`、`mcp.external_token_hash` 由服务端维护，设置 API 不可改写（`current_project` / `project.<id>.model` 分别经专用端点修改）；`breaker.*` 只能经 `POST /api/settings/breaker/reset` 清除对应 scope 的 open（写审计 `breaker.reset`，`open` 写回 `false` 并删除 reason / tripped_at）；`breaker.<scope>.open` 只有字面量 `true` 算打开，已打开时再次触发保留首次的原因与时间；`throttle.min_interval_s / daily_greetings` 的调整不追溯已发生的尝试。可写的 8 个键是 `ui.locale` `ui.theme` `throttle.min_interval_s` `throttle.daily_greetings` `cdp.port` `chromedriver.port` `chromedriver.path` `pi.package_dir`；M6 阶段 A 起设置页「沟通与浏览器」分区提供 `throttle.min_interval_s` · `throttle.daily_greetings` · `cdp.port` · `chromedriver.port` · `chromedriver.path` 的输入框（按 BOSS 账号共享、对所有方向生效，范围校验与 REST 一致），连同原有的 `pi.package_dir` 与语言 / 主题，8 个可写键都可以在设置页修改。

---

> 文档结束。修订请同步更新 §0 版本与 PRD 变更记录。
