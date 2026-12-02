# BossAgent 软件架构文档

> **版本** v0.1（草案） · **日期** 2026-12-02 · **状态** 待评审 · **作者** dxy
> **依据** 《BossAgent 需求文档（PRD）》v0.5 · **参考项目** BossFlow（`../BossFlow/BossFlow-main`）· BossKit（`../BossKit/BossKit-main`）· mcp-boss-zp（`../mcp-boss-zp/mcp-boss-zp-main`） · **Agent 平台** Pi（`@earendil-works/pi-coding-agent` 1.6.x，随包文档 `docs/rpc.md`、`docs/json.md`、`docs/rpc-commands.md`、`docs/mcp.md`、`docs/extensions.md`、`docs/skills.md`、`docs/sessions.md`、`docs/security.md`、`docs/cli.md`、`docs/windows.md`）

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

PRD 定义"做什么与为什么"，本文档定义"怎么做"。编写本文档时核对了 Pi 1.6.0 随包文档与三个参考项目源码，发现 PRD v0.4 §4.1 / §6.3 / §6.5 若干条目与实际能力不符，已在 **PRD v0.5** 中修正（见 PRD §0 变更记录）；本文档 §15 的 ADR-002 ~ ADR-005、ADR-011、ADR-012 记录了这些偏差的背景、候选与决定。两者后续若再冲突：需求以 PRD 为准，实现以本文档为准，并补 ADR。

---

## 1. 架构目标与约束

### 1.1 架构驱动力

把 PRD 的设计原则（PRD §1.4）与非功能需求（PRD §7）转写为可验证的质量属性场景：

| 编号 | 质量属性 | 场景 | 设计回应 | 验证 |
|---|---|---|---|---|
| QA-1 | 本地优先 / 隐私 | 除 BOSS 与用户选择的模型提供商外断网，应用仍可浏览岗位库、简历、面试记录 | 全部业务数据在本机 SQLite + 工作区文件；后端不依赖任何云服务 | 断网冒烟 |
| QA-2 | 人在回路 | Agent 调用任何写工具，用户拒绝时数据库无变化 | 两阶段确认层在 MCP 入口统一拦截（§8.5、§9.4） | AC-04-2、AC-10-1 |
| QA-3 | 方向隔离 | 在 A 方向会话中调用任何工具只返回 / 只能写 A 方向数据 | `project_id` 自 Pi 进程环境 → MCP 方向作用域 → 服务层 → SQL 强制条件（§6.4、§10.2） | AC-01-3 |
| QA-4 | 事实可追溯 | 保存的定制简历 100% 事实块绑定 confirmed 证据，否则拒绝保存 | 共享 `evidence` 模块在 MCP 与 REST 两条路径上强制校验（§10.6） | AC-07-1 ~ AC-07-6 |
| QA-5 | 账号安全 | 平台写操作 100% 逐条确认、账号级全局限频、触发风控即持久化熔断 | 节流 + 熔断 + 全局浏览器锁 + 预览/执行双校验（§8.3、§8.4、§11.6） | AC-10-4、AC-10-11、AC-10-12 |
| QA-6 | 可恢复 | Pi / Python 崩溃不影响后端与 UI；重启后会话与面试可恢复 | 子进程隔离、会话索引派生、面试状态持久化（§6.9、§7.4） | AC-04-5、AC-08-6 |
| QA-7 | 可观测 | 任务进度、Agent 行为、子进程异常可在 UI 与日志中定位 | EventBus + 审计 JSONL + health + Pi stderr 尾部（§12.2） | 手工 |
| QA-8 | 可控的平台自动化 | 用户能看到真实点击、随时停止；失败不做重试点击 | 可见窗口、WebDriver 每步超时、锁与熔断（§9.7） | AC-10-7 |

### 1.2 硬约束

| 约束 | 来源 | 影响 |
|---|---|---|
| Windows 10/11；Chrome 最新两个大版本；ChromeDriver 大版本需与 Chrome 一致 | PRD §2.1、§7 | 进程管理用 `taskkill /t`；环境检测必须含 ChromeDriver 版本匹配 |
| Pi 1.6.x，以 `--mode rpc` 子进程运行；RPC 协议随版本变化 | PRD §4.1、§9 | 桥接层做字段适配；升级前跑协议冒烟测试（§14.1） |
| BOSS 直聘 web / wapi / `wss://ws.zhipin.com/chatws`；不绕过验证；限频 | PRD §1.5、§7 | 采集随机延迟；平台写节流；验证页 / 限流即停止并熔断 |
| 三语言栈边界：Python 仅采集与 OCR；TypeScript 仅 UI 与桌面壳；Rust 做其余 | PRD §9 | 协议以 JSONL 契约固定并有契约测试（§14.1） |
| 后端零 LLM 依赖 | PRD §1.4-5 | 生成式任务全部由 Pi 承担 |
| 不随包分发 Node / Pi / ChromeDriver | PRD §6.7 | 启动时检测并引导安装 |

### 1.3 架构原则的技术落地

| PRD 原则 | 技术原则 |
|---|---|
| 本地优先 | 单机进程拓扑；仅监听 `127.0.0.1`；无远程依赖；Cookie 仅驻留内存 |
| 人在回路 | **所有写入经确认层**：MCP 写工具 → `mcp::confirm`（预览 → 用户同意 → 重放）；REST 写 → 运行时令牌 + 用户显式 UI 动作；平台写 → 额外节流 / 熔断 / 浏览器锁 / 全文绑定 |
| 事实约束 | **所有事实经证据模块**：`evidence::validate_suggestion_items` 与 `evidence::validate_content_blocks` 是 MCP 与 REST 的唯一校验入口，不得复制 |
| 方向隔离 | **`project_id` 自进程环境向下传递**：Pi env → MCP token 作用域 → 服务层上下文 → SQL 条件；写操作禁止从请求参数读取 `project_id` |
| Agent 原生 | 后端只做数据、规则、流程；Agent 没有工具就无法改业务数据（`--tools` 仅 MCP） |
| 对话优先、面板辅助 | UI 以 WS 事件流驱动，REST 提供快照与补偿；面板与对话共享同一服务层 |
| 克制的平台写 | 一次一个目标、逐条确认、预览与执行双校验、锁冲突不排队、失败不作自动重试 |

### 1.4 决策摘要

| ADR | 决定 | 影响章节 |
|---|---|---|
| ADR-001 | Rust 后端为单 crate 多模块（`lib.rs` + 薄 `main.rs`），v1 不拆 workspace | §5.1 |
| ADR-002 | 30 个 MCP 工具全部 `exposure:"direct"`；以 `--tools "mcp__bossagent__*"` 限制为仅 MCP 工具 | §6.2 |
| ADR-003 | Windows 下以 `node <pi>/dist/bundle/cli.js` 直接启动 Pi，不经 `pi.cmd` 垫片 | §6.1 |
| ADR-004 | 以 `--approve` 实现项目信任，不在扩展中处理 `project_trust`、不写用户 `trust.json` | §6.3 |
| ADR-005 | 会话列表由 Rust 扫描 `--session-dir` 派生，`agent_sessions` 为可重建索引 | §6.7 |
| ADR-006 | 面试问答捕获 = skill 可见标记 + 扩展解析 + Rust 状态机 | §6.6、§7.10 |
| ADR-007 | 浏览器锁在任务内部获取；页面写用 `try_acquire`，冲突即 409 | §8.3 |
| ADR-008 | 确认票据内存态；仅熔断 / 节流状态持久化 | §8.5 |
| ADR-009 | 渲染进程令牌由主进程 `webRequest` 注入（REST + WS）并校验 `Origin` / `Host` | §11.2 |
| ADR-010 | 每方向独立 MCP token，token 本身即 `project_id` 作用域 | §6.4、§9.4 |
| ADR-011 | MQTT：Rust 移植报文构造 + reqwest 历史；Cookie 由 sidecar 导出；API code 37 不求解、按熔断处理 | §7.12、§9.6、§11.5 |
| ADR-012 | 页面动作按 `boss_job_id` 定位；`execute/async` 事件驱动等待；sidecar 不随机化 UA | §9.7、§4.4 |
| ADR-013 | 粗评分在入库时与档案确认后各执行一次 | §7.6 |
| ADR-014 | `V1__baseline.sql` 一次落地 PRD §5.2 全部表 | §10.4 |
| ADR-015 | UI 发起的平台写走 REST `preview` / `execute`，与 MCP 共用服务层、确认票据、节流与熔断 | §9.2、§11.6 |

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
| 平台消息 | `tokio-tungstenite`（`rustls-tls-webpki-roots`）+ `rustls` | 移植 BossKit `zhipin_http.rs` 报文构造；不引入 paho / rumqttc |
| 页面动作 | `reqwest`（`rustls`、`json`）直连 W3C WebDriver | 不引入 WebDriver crate（与 BossKit 一致，避免额外依赖） |
| 爬虫 | Python 3.10+ · DrissionPage | 复用 BossFlow `crawler/boss.py`、`crawler/pipeline.py`；新增 `worker.py` |
| OCR（P1） | PyMuPDF + RapidOCR（ONNX）+ onnxruntime | 随 sidecar 打包 |
| 文档解析 | `unpdf` / `pdf-extract`（PDF）、`docx-rs`（DOCX） | M2 前用真实中文简历验证 CJK 质量（PRD §10-4） |
| Agent | Node ≥ 22.19 + Pi 1.6.x | 不随包；入口 `dist/bundle/cli.js`（§6.1） |

### 2.2 Rust 依赖清单

| 用途 | crate |
|---|---|
| HTTP / 路由 / WS | `axum`（`ws`、`macros`）、`tower`、`tower-http`（`fs`） |
| 异步运行时 | `tokio`（`rt-multi-thread`、`io-util`、`process`、`sync`、`time`）、`futures-util` |
| MCP | `rmcp`、`schemars` |
| SQLite | `rusqlite`（`bundled`）、`refinery` |
| 平台通道 | `tokio-tungstenite`（`connect`、`rustls-tls-webpki-roots`）、`rustls`（`ring`）、`reqwest`（`rustls`、`cookies`、`json`） |
| 序列化 | `serde`、`serde_json` |
| 哈希 / 编码 | `sha2`、`md-5`、`hex`、`base64` |
| 时间 | `time`（`serde`、`formatting`） |
| 错误 | `thiserror`（库）、`anyhow`（仅 `main.rs`） |
| 日志 | `tracing` + `tracing-subscriber` + `tracing-appender` |
| 其他 | `uuid`（`v4`）、`url`、`dirs` |

### 2.3 Python sidecar 依赖

`DrissionPage`、`pymupdf`、`rapidocr-onnxruntime`、`onnxruntime`（后两者 P1）。打包为 PyInstaller one-dir。sidecar 只做登录、采集、OCR，不落库、不做业务决策。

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
  LLM["模型提供商<br/>用户在 Pi 中配置"]
  CHROME["本机 Chrome<br/>用户已安装"]
  DRIVER["本机 ChromeDriver<br/>用户安装"]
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
| 模型提供商 | Pi 直连 | 首次配置模型时明示数据范围（PRD §1.4-1） | 后端直连 LLM |
| Chrome / ChromeDriver | 用户自行安装 | 环境检测、版本匹配校验、仅本机地址 | 随包分发 |
| Node / Pi | 用户安装或引导安装 | 检测版本、定位入口文件、以 RPC 拉起 | 随包分发 |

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
  UI["Electron 渲染进程<br/>React · 五个页面"]
  BE["Rust 后端 bossagent-backend.exe<br/>axum · /api · /ws/agent · /mcp"]
  PI["pi --mode rpc<br/>node dist/bundle/cli.js"]
  PY["python crawler worker<br/>DrissionPage"]
  CD["ChromeDriver<br/>127.0.0.1:9515"]
  CH["Chrome<br/>.chrome_profile · CDP 9333"]
  DB[("SQLite<br/>bossagent.db")]
  FS[("方向工作区文件<br/>projects/p_<id>/")]
  BOSS["BOSS 直聘<br/>web · wapi · MQTT"]
  LLM["模型提供商"]

  MAIN -->|"spawn + env：PORT · RUNTIME_TOKEN · AGENT_TOKEN · HOME"| BE
  MAIN -->|"webRequest 注入 X-BossAgent-Token"| UI
  UI -->|"REST /api · WS /ws/agent · SSE 任务日志"| BE
  BE -->|"JSONL stdin/stdout"| PI
  PI -->|"HTTP /mcp · Bearer 方向 token"| BE
  PI -->|"HTTPS"| LLM
  BE -->|"JSONL stdin/stdout"| PY
  PY -->|"CDP"| CH
  CH -->|"HTTPS"| BOSS
  BE -->|"WebDriver HTTP"| CD
  CD --> CH
  BE -->|"MQTT over WebSocket · HTTPS 历史"| BOSS
  BE --- DB
  BE --- FS
```

### 4.2 容器职责

| 容器 | 技术 | 职责 | 不做 |
|---|---|---|---|
| Electron 主进程 | Node | 单实例锁、空闲端口、运行时令牌生成、spawn / 结束 Rust、健康轮询、请求头注入、托盘、打开本地目录（路径校验） | 任何业务逻辑 |
| 渲染进程 | React | 对话 / 岗位 / 简历 / 面试 / 设置五页；WS 事件消费；确认卡片；面试横幅；任务进度 | 持有令牌、访问文件系统、访问子进程 |
| Rust 后端 | axum + tokio | 唯一数据源；REST / WS / SSE / MCP；串行任务队列；全局浏览器锁；平台通道（MQTT / WebDriver）；粗评分；证据校验；审计；环境检测 | LLM 调用；页面抓取（交给 sidecar） |
| Pi | Node | 对话、工具调用（仅 `mcp__bossagent__*`）、Skills、随包扩展 | 直接读写业务文件（内置工具已禁用） |
| Python sidecar | Python | 登录、采集、OCR；Cookie 导出 | 落库、业务决策 |
| ChromeDriver | 独立进程 | 执行 WebDriver 会话与动作 | — |
| Chrome | 独立进程 | 承载已登录的 BOSS 会话 | — |
| SQLite / 文件 | — | 持久化 | — |

### 4.3 通信协议矩阵

| 从 | 到 | 协议 | 地址 / 载体 | 鉴权 | 内容 |
|---|---|---|---|---|---|
| 主进程 | Rust | spawn + env | `BOSSAGENT_HOME`、`BOSSAGENT_PORT`、`BOSSAGENT_RUNTIME_TOKEN`、`BOSSAGENT_AGENT_TOKEN`、`BOSSAGENT_RESOURCE_DIR` | 环境变量仅子进程可见 | 启动参数 |
| 渲染进程 | Rust | REST | `http://127.0.0.1:<port>/api/*` | `X-BossAgent-Token`（主进程注入）+ `Origin` / `Host` 校验 | JSON |
| 渲染进程 | Rust | WebSocket | `ws://127.0.0.1:<port>/ws/agent` | 同上（升级请求同样经 `webRequest` 注入） | 事件流 |
| 渲染进程 | Rust | SSE | `GET /api/tasks/:id/logs/stream` | 同上 | 日志增量 |
| Rust | Pi | JSONL RPC | stdin / stdout | — | 命令 / 响应 / 事件 |
| Pi | Rust | MCP Streamable HTTP | `http://127.0.0.1:<port>/mcp` | `Authorization: Bearer <方向作用域 token>` | 工具调用 |
| Pi | 模型提供商 | HTTPS | 用户配置 | 用户 API Key | 档案 / JD / 对话 |
| Rust | Python | JSONL | stdin / stdout | — | 命令 / 事件 |
| Python | Chrome | CDP | `127.0.0.1:9333`（Rust 下发） | — | 自动化 |
| Chrome | BOSS | HTTPS | — | 用户 Cookie | 页面 / wapi |
| Rust | ChromeDriver | WebDriver HTTP | `http://127.0.0.1:9515` | 仅接受本机地址 | 会话 / 动作 / 脚本 |
| ChromeDriver | Chrome | DevTools | — | — | 动作 |
| Rust | BOSS | MQTT over WebSocket | `wss://ws.zhipin.com/chatws` | 用户 Cookie（`wt2`、token） | PUBLISH |
| Rust | BOSS | HTTPS | `wapi/zpchat/geek/historyMsg`、`wapi/zprelation/friend/getGeekFriendList.json`、`wapi/zpuser/wap/getUserInfo.json` | 用户 Cookie | 历史核验 / 会话定位 |

### 4.4 浏览器实例生命周期

两类操作共用同一个登录身份（工作区 `.chrome_profile`），但由不同容器驱动：

| 维度 | 采集 / 登录 Chrome | 页面动作 Chrome（打招呼 / 换微信） |
|---|---|---|
| 驱动者 | Python sidecar（DrissionPage / CDP） | Rust（WebDriver → ChromeDriver） |
| 启动方式 | 以 `.chrome_profile` 为 `user-data-dir`，CDP 端口 9333 | 优先 `debuggerAddress=127.0.0.1:<port>` 附加到已登录实例；否则以同一 `.chrome_profile` 启动新会话 |
| 互斥 | 持有全局浏览器锁 | 持有全局浏览器锁（`try_acquire`，冲突 409） |
| UA / 视口 | **不随机化 UA、不随机化窗口**（改造 BossFlow）；保留 `--disable-blink-features=AutomationControlled` | 不覆盖 UA、不注入设备视口；新会话仅设初始窗口 1440×900（F-10-11） |
| 生命周期 | 可能在 sidecar 退出后仍存活；Rust 以 `BrowserInstance{port, pid, project_id}` 登记 | Driver 会话在 `Drop` 时删除；不结束附加的宿主 Chrome |
| 关闭 | 应用退出 / 删除方向时，仅结束由本应用启动的 pid | 同左 |

规则：
1. 采集运行中页面动作不得附加到采集中的实例（锁冲突 409）；采集结束并释放锁后，页面动作才可附加。
2. 同一 `.chrome_profile` 下两类操作必须呈现一致的 UA / 语言 / 平台指纹，避免"同一 Cookie 两种环境"的可疑信号（ADR-012）。
3. 页面动作默认非 headless，用户可看到真实点击。

---

## 5. 组件视图

C4 L3。

### 5.1 Rust 后端模块树

单 crate `bossagent-backend`：`src/lib.rs` 导出全部模块（可被集成测试直接引用），`src/main.rs` 只做 env 解析 → 迁移 → 构造 `AppState` → 监听 → 优雅关闭（ADR-001）。

| 模块 | 职责 | 关键类型 | 服务的 PRD 功能 |
|---|---|---|---|
| `main` | 装配与关闭 | — | PRD §6.8 |
| `config` | 环境变量、`Paths{home, db, projects_dir, logs, resource_dir}`、`Settings` 门面 | `EnvConfig`、`Paths` | F-09-05 |
| `error` | 统一错误：`code` + HTTP 状态 + 中文消息 + `details`；REST / MCP / WS 三种渲染 | `AppError`、`ErrorCode` | PRD §4.5 |
| `state` | `AppState`：db、bus、queue、lock、pi、confirm、throttle、breaker、cookies、browser 实例 | `AppState` | — |
| `bus` | 按方向广播的事件总线：`seq` 递增、每方向环形缓冲 2000 条、滞后则要求快照 | `EventBus`、`Envelope` | F-02-04、F-04-01 |
| `api::auth` | 运行时令牌中间件（REST / WS / SSE）、`Origin` / `Host` 校验、`McpScope` 提取器 | `AuthLayer`、`McpScope` | PRD §4.5 |
| `api::rest::*` | 按资源分文件：`health`、`projects`、`jobs`、`tasks`、`profile`、`resumes`、`interviews`、`sessions`、`agent`、`conversations`、`settings`、`audit`；`JobFilter` 与 MCP 共用 | `JobFilter`、DTO | F-01 ~ F-10 的 REST 面 |
| `api::ws` | `/ws/agent`：订阅、按 `project_id` 过滤、背压、快照补偿 | `WsSession` | F-04-01 / 02 / 03 |
| `mcp` | rmcp `ServerHandler` + `#[tool_router]`；`context`（scope 注入）、`confirm`（`ConfirmationStore`）、`envelope`（`ToolOk` / `ToolErr` → `CallToolResult`） | `BossAgentMcp`、`ConfirmationStore`、`Ticket` | PRD §4.2、§4.5 |
| `mcp::tools::{projects,jobs,collection,profile,resumes,interviews,messaging}` | 30 个工具，按组分文件；读工具 `readOnlyHint`，平台写工具 `destructiveHint` | `ToolRegistry` | PRD §4.2 |
| `agent::pi_proc` | 定位 Pi 入口、拼装参数、spawn、stderr 尾部环形、退出监听、关闭序列 | `PiProcess`、`PiArgs` | PRD §4.1、F-04-11 |
| `agent::rpc_client` | LF 分帧、`id` 关联、类型化命令、超时 | `PiRpcClient`、`PiCommand` | PRD §6.4 |
| `agent::events` | 原始事件路由：总线 / 面试捕获 / 会话索引 / 进程状态 | `PiEventRouter` | PRD §4.6 |
| `agent::extension_ui` | `extension_ui_request` → UI → `extension_ui_response` | `ExtensionUiBridge` | PRD §4.6 |
| `agent::commands` | 用户消息组装（固定岗位行、快捷动作文案、确认同意文案）、`prompt` / `steer` / `follow_up` 选择 | `PromptBuilder` | F-04-08、F-04-10 |
| `agent::session_store` | 扫描 `agent/sessions/*.jsonl`，解析 header 与 `session_info`，同步 `agent_sessions`，解析最近会话 | `SessionIndex` | F-04-05、PRD §4.7 |
| `tasks` | 串行单槽队列：`start` 前检查槽位（409）、状态机、日志环、停止 | `TaskQueue`、`TaskState` | PRD §3.0、F-02-03 / 04 |
| `tasks::sidecar` | Python 进程管理 + JSONL 客户端；事件分发 | `SidecarClient`、`SidecarEvent` | PRD §6.3 |
| `tasks::collection` | 采集任务体：持锁 → 下发 `collect` → 消费 `jobs_batch`（校验 `boss_job_id` → upsert → 粗评分）→ `done` / `stop` | `CollectionJob` | F-02-* |
| `tasks::login` | 登录任务体：持锁 → `login` → 等 `login_state` → 收 `cookies` → 释放 | `LoginJob` | F-02-01 |
| `tasks::ocr` | P1：PDF 渲染 → OCR → 文本回传 | `OcrJob` | F-03-02 |
| `browser_lock` | 全局互斥锁：`acquire` / `try_acquire` / TTL / Owner；RAII `LockGuard` | `BrowserLock`、`LockOwner` | PRD §3.0、F-10-06 / 11 |
| `browser::instance` | 登记由本应用启动的 Chrome（端口、pid、归属方向） | `BrowserInstance` | §4.4 |
| `browser::webdriver` | 原始 W3C WebDriver 客户端：仅本机地址、`execute/async`、Actions、会话重建一次 | `WebDriverClient` | F-10-11 |
| `browser::scripts` | 注入脚本：`findCardByJobId`、`waitForChatButton`、`waitForDetailPanel`、`countExchangeCards`、`isVerifyPage` | — | F-10-02 / 07 |
| `browser::greet` | 页面原生打招呼流程（PRD §6.5） | `greet_flow` | F-10-02 |
| `browser::wechat` | 换微信流程（复用 BossKit `zhipin_browser.rs` 步骤） | `exchange_flow` | F-10-07 |
| `zhipin::cookies` | 内存 Cookie 罐：接收 sidecar `cookies` 事件；提供 `wt2` / token / 全量 Cookie 头；不落盘 | `CookieJar` | PRD §4.5 |
| `zhipin::protocol` | 聊天报文的手写 varint protobuf 编码（移植 BossKit `encode_protocol`） | — | F-10-03 |
| `zhipin::mqtt` | MQTT 3.1.1 CONNECT / PUBLISH(QoS1) 报文与 CONNACK / PUBACK 等待（移植 BossKit） | `MqttPublisher` | F-10-03 |
| `zhipin::history` | 会话定位（按 `encryptJobId`）、历史拉取、精确核验、收件箱 | `HistoryClient`、`DeliveryState` | F-10-01 / 05 |
| `zhipin::mask` | 脱敏：`<phone>` / `<copy>`、≥7 位数字、邮箱、URL / 裸域名、`@` 句柄；发送前本地拒绝规则（移植 BossKit `normalize_message`） | `mask_text`、`validate_outgoing` | F-10-03、PRD §3.9 |
| `zhipin::throttle` | 账号级最小间隔 + 每日新招呼上限，跨方向合并，持久化计数 | `Throttle` | F-10-06 |
| `zhipin::breaker` | 持久化熔断：`send` / `page_write` 两路，触发 / 解除 / 查询 | `CircuitBreaker` | F-10-10 |
| `zhipin::filters` | 筛选项元数据：12h 缓存 + 内置回退表 | `FilterMeta` | F-02-10 |
| `jobs` | 按 `(project_id, boss_job_id)` upsert、可变字段刷新、`is_new` / `live_status`；筛选 / 排序 / cursor；薪资解析、`similarity_key`、`safe_name` | `JobService`、`JobFilter` | F-02-06、F-06-* |
| `scoring` | 规则粗评分（技能覆盖 / 经验 / 学历 / 薪资），`ProfileSummary` 只取 confirmed 项；入库与档案变更时触发 | `CoarseScore`、`ProfileSummary` | F-02-08 |
| `profile` | 档案项 pending upsert、确认 / 拒绝 / 编辑 / 合并 / 拆分、来源定位规则 | `ProfileService`、`ProfileItem` | F-03-03 / 04 / 06 |
| `resumes` | 上传 / 版本 / 文本提取；建议草案与 `decisions_json`；内容块 → 证据校验 → 渲染 Markdown → 文件 | `ResumeService`、`ContentBlock` | F-03-01 / 02 / 05、F-07-* |
| `resumes::parser` | md / txt / pdf / docx → 纯文本；扫描件检测 | `parse_resume` | F-03-02、PRD §6.6 |
| `interviews` | 会话生命周期、`plan_json`；捕获状态机；报告结构校验 + Markdown | `InterviewService`、`InterviewCapture` | F-08-* |
| `evidence` | `EvidenceLookup` trait；`validate_suggestion_items`、`validate_content_blocks`、`build_evidence_snapshot`；MCP 与 REST 共用 | `EvidenceError` | PRD §4.5、AC-07-* |
| `conversations` | `conversations` / `chat_messages` 持久化、`delivery_state`、`wechat_exchange_state` | `ConversationService` | F-10-08 / 09 |
| `storage::db` | 打开 / PRAGMA / 迁移；`Db{Mutex<Connection>}` 单写者 | `Db` | PRD §5.1 |
| `storage::repos::*` | 每个聚合一个 repo 文件；所有查询强制 `project_id` | — | PRD §5.1 |
| `audit` | `audit_log` 表 + `logs/agent-audit.log` JSONL；脱敏 | `AuditService` | PRD §4.5、F-09-06 |
| `env_detect` | Node / Pi / Python / Chrome / ChromeDriver 检测与版本匹配 | `EnvReport` | F-09-01 |
| `workspace` | 创建方向目录、渲染 `AGENTS.md` / `.pi/mcp.json`、删除时的规范化路径校验 | `Workspace` | F-01-01 / 03 |

唯一具备拆 crate 条件的是 `zhipin::{protocol,mqtt,history,mask}`（零业务依赖，BossKit 单测可移植）；v1 不拆，待需要独立跑 BossKit 对照测试时再评估（ADR-001）。

### 5.2 分层与依赖方向

```text
api::{rest,ws}  ──┐
mcp::tools       ─┼──▶  services 层（jobs · profile · resumes · interviews · conversations · scoring · evidence）
tasks::{collection,login,ocr} ─┤        │
browser::{greet,wechat} ────────┘        ▼
zhipin::{mqtt,history,webdriver 调用}  storage::repos ──▶ SQLite
agent::*  ──▶ bus（只路由事件与转发命令，不依赖业务 services）
```

规则（代码评审清单）：
1. `api` 与 `mcp` 是仅有的两个入口层；只能调用 services，不得直接写 SQL。
2. `evidence` 被 `mcp::tools::resumes` 与 `api::rest::{suggestions,tailored}` 共同依赖；禁止在任一侧复制校验逻辑（AC-07-1 ~ 6 的单一实现点）。
3. `zhipin::*` 与 `browser::*` 不依赖 `storage`；它们只接收 Cookie / 参数并返回结果，由 `tasks` 或 `mcp::tools::messaging` 负责落库与审计。
4. `browser_lock` 是 `AppState` 中的全局单例；`tasks::*` 用 `acquire`，`browser::*` 用 `try_acquire`。
5. `agent::*` 不依赖业务 services；它只做事件路由与命令转发，面试捕获通过 `interviews::capture` 暴露的纯函数。
6. 所有 repos 方法的第一个上下文参数携带 `project_id`；跨方向引用一律返回 `EvidenceError::CrossProject` / `NotFound`。

### 5.3 Electron 主进程

| 组件 | 职责 |
|---|---|
| `main.mjs` | 单实例锁 → `randomBytes(32)` 运行时令牌 → `net.listen(0)` 取空闲端口 → spawn Rust（env）→ 健康轮询（250 ms × 80 = 20 s）→ `session.defaultSession.webRequest.onBeforeSendHeaders` 注入 `X-BossAgent-Token`（URL 过滤同时覆盖 `http://127.0.0.1:<port>/*` 与 `ws://127.0.0.1:<port>/*`）→ 加载渲染进程 → 托盘 → 退出序列 |
| `preload.cjs` | 仅暴露 `window.bossagentDesktop = {platform, getSettings, setSettings, openPath, setTheme}`；`contextIsolation: true`、`sandbox: true`、`nodeIntegration: false`、CSP 禁止远程脚本 |
| IPC | `bossagent:settings:get/set`、`bossagent:theme-changed`、`bossagent:open-path`（主进程校验路径位于 `BOSSAGENT_HOME` 内） |

关闭序列（PRD §6.8）：`POST /api/tasks/current/stop`（2.5 s 超时）→ Rust 自行关闭 Pi / sidecar → `taskkill /pid <rust> /t /f`。

### 5.4 React 渲染进程

| 层 | 内容 |
|---|---|
| 页面 | `Chat`（默认）、`Jobs`、`Resume`、`Interviews`、`Settings`；`App.tsx` 切换，不引入路由库 |
| hooks | `useAgentStream`（WS 连接、`last_seq` 补偿、快照）、`useJobs`、`useTasks`、`useProfile`、`useConfirmations`、`useInterview` |
| API | `api.ts` 的 `request<T>()`；无令牌逻辑（主进程注入）；开发模式经 Vite 代理 `http://127.0.0.1:<port>`，使用 `BOSSAGENT_DEV_TOKEN` 查询参数 ticket（仅 dev） |
| 富内容 | `react-markdown` + `remark-gfm`；工具卡片 / 确认卡片 / 面试横幅为独立组件 |
| i18n | `i18next` + `zh.json` / `en.json`；中文为主 |

渲染进程不枚举到组件级；具体组件在实现时按 BossFlow `bossspider-web/src/components` 的基础组件（状态徽章、指标卡、关键词输入、城市选择器）改造。

### 5.5 Pi 扩展 `bossagent.ts`

随包以 `-e` 加载，职责严格限定（见 §9.8）：

| 钩子 / API | 用途 |
|---|---|
| `resources_discover` | 返回 `{skillPaths:[<资源目录>/skills/*]}`，无需复制到工作区 |
| `pi.registerCommand("bossagent:health")` | 以 `pi.appendEntry("bossagent.health", {tools: pi.getAllTools(), model, piVersion})` 写入自定义条目；Rust 从 `entry_appended` 读取并在设置页显示工具数（Pi `get_state` 不返回工具列表） |
| `message_end` | 面试会话 active 时解析可见标记（ADR-006），`pi.appendEntry("bossagent.interview_turn", {kind, question_no})` |
| 不处理 `project_trust` | 见 ADR-004 |

### 5.6 Python sidecar `worker.py`

| 组件 | 职责 |
|---|---|
| 主循环 | 从 stdin 逐行读 JSON；按 `type` 分发；所有输出为 stdout 单行 JSON；自身日志走 stderr 与 `log` 事件 |
| `handle_login` | 复用 `BossCrawler.ensure_login`；成功后读取 `.zhipin.com` Cookie 以 `cookies` 事件回传；发 `login_state` |
| `handle_collect` | 复用 `BossCrawler.run`；`set_progress_callback` → `progress` 事件；每关键词结束 flush `jobs_batch`；写 `crawl_partial.json` |
| `handle_stop` | 调用 `request_stop()`；主循环在关键词 / 详情批次间检查停止标志 |
| `handle_process_partial` | 读取 partial 文件，仅回传详情完整者 |
| `handle_ocr`（P1） | PyMuPDF 渲染 200 DPI → RapidOCR → `ocr_result` 事件 |
| 改造点 | 输出项显式包含 `boss_job_id`（取自 BossFlow 内部 `encryptJobId`）；`_build_options` 去掉随机 UA 与窗口随机化（ADR-012） |

### 5.7 Skills 与资源目录

```text
<资源目录>/                       # 开发期 = 仓库 resources/；打包后 = extraResources
  skills/
    job-search/SKILL.md
    resume-match/SKILL.md
    tailor-resume/SKILL.md
    mock-interview/SKILL.md
    hr-communication/SKILL.md
  pi-extensions/bossagent.ts
  web/                            # 渲染进程构建产物
  crawler/                        # PyInstaller one-dir
```

Skill 内容见 PRD §4.3；Skill ↔ 工具 ↔ 确认的对应关系见附录 E。

### 5.8 代码仓库结构

```text
BossAgent/
  docs/                 PRD.md · ARCHITECTURE.md
  backend/              Rust：Cargo.toml · src/{main.rs, lib.rs, …} · migrations/V1__baseline.sql · tests/
  desktop/              Electron：main.mjs · preload.cjs · package.json · scripts/build-sidecar.mjs
  web/                  React：src/{pages, components, hooks, api.ts, types.ts, i18n/} · vite.config.ts
  crawler/              Python：worker.py · boss.py · pipeline.py · ocr/ · requirements.txt · bossagent-crawler.spec
  resources/            skills/ · pi-extensions/
  packaging/            electron-builder 配置 · 打包脚本
  package.json          锁定 Pi 版本范围
```

---

## 6. Pi 集成设计

本章是 PRD §4.1 / §4.6 / §4.7 / §6.4 的技术落地。所有事实以 Pi 1.6.0 随包文档为准。

### 6.1 启动

Rust 以 `std::process::Command` 启动 Pi，完整命令行：

```text
node "<npm 全局目录>/@earendil-works/pi-coding-agent/dist/bundle/cli.js"
  --mode rpc
  --session-dir "<工作区>/agent/sessions"
  --session "<最近会话文件路径>"          # 有最近会话则加；无则省略，启动后 new_session
  -e "<资源目录>/pi-extensions/bossagent.ts"
  --tools "mcp__bossagent__*"
  --approve
  --model "<provider>/<modelId>"          # 方向默认模型（settings project.<id>.model）
```

| 项 | 说明 |
|---|---|
| cwd | `<BOSSAGENT_HOME>/projects/p_<project_id>/`；Pi 以 cwd 决定资源发现、`AGENTS.md` 加载与 `.pi/mcp.json` 归属 |
| 环境变量 | `BOSSAGENT_PORT`、`BOSSAGENT_AGENT_TOKEN`（方向作用域 token，§6.4）、`BOSSAGENT_PROJECT_ID`；继承 `PATH` |
| 定位 Pi | `npm root -g`（或 `%APPDATA%/npm/node_modules`）→ `@earendil-works/pi-coding-agent/package.json` → 读取 `bin.pi`（= `dist/bundle/cli.js`）与 `version`；设置页允许覆盖目录 |
| 为什么不用 `pi` / `pi.cmd` | Windows 下 npm 生成 `pi`、`pi.cmd`、`pi.ps1` 三个垫片，`Command::new("pi")` 无法直接执行；经 `cmd /c` 会引入引号转义与 PATH 解析问题。直接 `node <cli.js>` 确定性最高且能读到确切版本（ADR-003） |
| 版本校验 | `version` 不在 `1.6.x` 时 UI 标红并提示；大版本不符拒绝启动 |
| Windows 备注 | Pi 内置 `bash` 工具依赖 Git Bash——本项目已禁用全部内置工具，不受影响；stdin/stdout 按二进制流读取，不做任何换行转换 |

### 6.2 工具暴露策略

`.pi/mcp.json` 中 `bossagent` 服务设 `exposure: "direct"`，不配置 `toolExposure`；30 个工具全部直接声明（ADR-002）。

**为什么不用 `deferred`**：Pi 的 `--tools` 是白名单并**替换**默认工具集；一旦列表含 `mcp__` 前缀条目，MCP 工具也按该列表过滤。`--tools "mcp__bossagent__*"` 的结果是只有 `mcp__bossagent__*` 被声明，`read / bash / edit / write / grep / find / ls` 与内置扩展工具 `tool_search` 全部不声明。而 `deferred` 暴露依赖 `tool_search` 在下一轮模型调用前加载工具——`tool_search` 被注销后，`deferred` 工具永远不可达。若未来需要节省上下文，可改为 `--tools "tool_search,mcp__bossagent__*"` + `deferred`，但需承担"弱模型不主动调用 `tool_search`"的体验风险，并作为设置项而非默认。

**代价**：30 个工具声明约 10–15k token，由供应商前缀缓存摊销；Pi 首个 `prompt` 对 `direct` 服务最多等待 10 s 建立 MCP 连接，Rust 在 `Ready` 前已监听 `/mcp`，因此不触发等待。

**工具命名**：Pi 以 `mcp__<server>__<tool>` 命名；服务名 `bossagent`；本文件与 PRD 中工具名省略前缀。

### 6.3 项目信任

- RPC 模式无法弹出交互式信任询问。Pi 默认 `defaultProjectTrust: "ask"`，未受信任项目的 `.pi/mcp.json`（信任保护资源）会被**跳过**，表现为工具不可用。
- 采用 `--approve`：每次进程级信任，不写入用户 `~/.pi/agent/trust.json`。cwd 由 Rust 控制，因此信任范围严格等于 BossAgent 工作区（ADR-004）。
- 随包扩展**不**处理 `project_trust` 钩子：返回 `{trusted:"yes", remember:true}` 会把工作区路径持久化进用户全局 Pi 配置，属于对用户环境的副作用；PRD v0.5 已同步修正。
- 启动后 Rust 通过 `/bossagent:health` 自定义条目（§5.5）读取实际声明的工具数，为 0 时在设置页标红"项目 MCP 配置未被读取"（PRD §9）。

### 6.4 MCP 配置与方向作用域

`.pi/mcp.json` 由 Rust 在**每次启动 Pi 前**渲染（Pi 运行中绝不改写）：

```json
{
  "mcpServers": {
    "bossagent": {
      "type": "http",
      "url": "http://127.0.0.1:${BOSSAGENT_PORT}/mcp",
      "headers": { "Authorization": "Bearer ${BOSSAGENT_AGENT_TOKEN}" },
      "exposure": "direct",
      "timeout": 120
    }
  }
}
```

Pi 支持 `headers` 值中的 `${ENV_VAR}` 替换，因此 token 不落盘到工作区文件。

**方向作用域**（ADR-010）：Rust 在每次启动 Pi 前生成方向作用域 token（`randomBytes(32)`，内存 map `token → McpScope{project_id, issued_at, pi_pid}`），通过 env 注入；跨方向切换时旧 token 立即失效。MCP 层从 `Authorization: Bearer` 解析出 `McpScope`，所有工具的 `project_id` 来自 scope，**不从工具参数读取**。

外部客户端（Claude Code / Codex，F-09-04 P1）使用设置页提供的稳定 token：无方向作用域，只能调用读工具且必须显式传 `project_id`；不能调用写工具。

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
Pi stdout ──▶ agent::rpc_client（分帧）──▶ PiEventRouter
   ├──▶ bus            附 project_id · seq 递增 ──▶ /ws/agent ──▶ UI
   ├──▶ interviews     面试会话 active 时的捕获（见下）
   ├──▶ session_store  session_info_changed / entry_appended → 索引同步
   ├──▶ pi_proc        agent_start / agent_settled → 状态机
   └──▶ extension_ui   extension_ui_request → UI → extension_ui_response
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
| `tool_execution_end` | 透传；若 `result` 含 `requiresConfirmation` → 发 `confirmation.created` | 卡片显示结果；渲染确认卡片 |
| `message_end` | 透传；面试捕获；首条用户消息后 `set_session_name`（前 20 字） | 用最终消息替换流式内容 |
| `agent_end` / `agent_settled` | `agent_settled` → 状态 Ready | 恢复输入框；面试 active 则刷新进度 |
| `queue_update` | 透传 | 显示排队中的 steer / follow-up |
| `extension_ui_request` | 转 `extension_ui` 桥 | 弹出 confirm / select / input |
| `extension_error` | 透传 + 日志 | 设置页显示扩展错误 |
| `entry_appended` | `customType = bossagent.health / bossagent.interview_turn` 分别处理 | 设置页工具数 / 面试进度 |
| `compaction_*`、`auto_retry_*`、`summarization_retry_*` | 透传 | 轻量状态提示 |
| 进程退出 | 状态 Crashed | 提示 + "重启 Pi" |

**面试捕获**（ADR-006，F-08-04）：`message_end` 只携带 role 与内容块，"追问"与"下一题"无法从 role 区分，因此：

1. `mock-interview` skill 要求面试官每条消息以可见标记开头：`【第N题】`、`【追问】`、`【提示】`、`【点评】`；无标记的 assistant 消息记为 `summary`。
2. 随包扩展在 `message_end` 钩子中解析标记，`pi.appendEntry("bossagent.interview_turn", {kind, question_no})`；Rust 从 `entry_appended` 读取。
3. `question_no` 由 Rust 按 `question` 递增；用户消息：由 UI 快捷动作发起的提示 / 跳过 / 结束由 REST 标注 `kind`，其余用户消息记为 `answer`；确认同意消息（含凭证）忽略。
4. AC-08-1 的"题目数"按不同 `question_no` 且 `kind=question` 计数。

### 6.7 会话存储与索引

Pi RPC **没有** `get_session_list` 命令；`switch_session` 需要 `sessionPath`。因此（ADR-005）：

| 项 | 做法 |
|---|---|
| 存储 | `--session-dir <工作区>/agent/sessions` 下平铺 `*.jsonl`；首行 header `{"type":"session","version":3,"id","cwd","timestamp"}`；显示名为最新一条 `session_info` 条目 |
| 索引 | `SessionIndex::scan(dir)` 解析 header 与 `session_info` → upsert `agent_sessions(project_id, pi_session_id, file_path, title, last_active_at)`；该表是**派生索引**，可随时重建 |
| 恢复 | 启动 Pi 时加 `--session <最近 last_active_at 的文件>`；无会话则省略，启动后 `new_session` |
| 新建 | `new_session` → `entry_appended` / `session_info_changed` → 重扫 |
| 同方向切换 | `switch_session {sessionPath}` → 重扫 → `get_messages` 渲染 |
| 重命名 | `set_session_name {name}` → `session_info_changed` → 更新索引 |
| 删除 | Rust 删除文件 + 索引行；若删除的是当前会话 → `new_session` |
| 跨方向 | 禁止 `switch_session`；走 §7.3（重启 Pi） |

### 6.8 上下文注入

| 来源 | 方式 | 时机 |
|---|---|---|
| cwd / env / `--session` | 进程参数 | 每次启动 |
| `AGENTS.md` | Rust 渲染：角色、工具使用规范、确认流程、当前方向名与目标；**不**写入档案摘要（Agent 需调用 `get_profile`） | 创建方向 / 配置变更时；Pi 运行中不改，下一次启动生效 |
| `.pi/mcp.json` | Rust 渲染（§6.4） | 每次启动前 |
| 方向默认模型 | `--model` | 每次启动 |
| 固定岗位 | UI 在用户消息末尾追加 `[岗位 #id] 公司 · 职位 · 城市 · 薪资` | 每条消息 |
| Skills | 扩展 `resources_discover` → `skillPaths` | 启动 / reload |

### 6.9 进程生命周期状态机

```mermaid
stateDiagram-v2
  [*] --> Spawning
  Spawning --> Ready: "get_state 成功 + get_available_models"
  Spawning --> Crashed: "非零退出 / 启动超时 20s"
  Ready --> Streaming: "agent_start"
  Streaming --> Ready: "agent_settled"
  Ready --> Switching: "切换方向"
  Streaming --> Switching: "abort → agent_settled"
  Switching --> Spawning: "新 cwd · 新 env · 新 --session 启动"
  Ready --> Stopping: "关闭 stdin"
  Streaming --> Stopping: "关闭 stdin"
  Stopping --> [*]: "退出或 5s 后 kill"
  Crashed --> Spawning: "用户点击重启"
```

同一时刻只有一个活动 Pi 进程；后台任务（采集 / OCR）不依赖 Pi。

### 6.10 安全边界声明

`--tools` 限制是**产品约束**而非安全边界：Pi 进程以用户 OS 权限运行，扩展拥有全部权限（Pi `security.md`）。真正的边界是：(1) Rust 是唯一数据源，Agent 没有工具就无法改业务数据；(2) 所有写入经确认层；(3) 渲染进程无令牌；(4) 平台写额外受节流 / 熔断 / 锁约束。文档与 UI 不得声称"Agent 无法访问文件系统"。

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
  M->>B: spawn（env：HOME · PORT · RUNTIME_TOKEN · AGENT_TOKEN · RESOURCE_DIR）
  B->>D: refinery 迁移 · PRAGMA（WAL · foreign_keys · busy_timeout）
  B->>B: 监听 127.0.0.1:PORT · 挂载 /api · /ws/agent · /mcp
  B->>E: 检测 Node · Pi · Python · Chrome · ChromeDriver
  alt 已有当前方向
    B->>P: node cli.js --mode rpc … --session 最近会话
    P-->>B: get_state → Ready
  else 无方向
    B->>B: 首次引导模式（仅环境检测 / 设置 / 创建方向）
  end
  B-->>M: GET /api/health 200
  M->>U: 加载渲染进程 · webRequest 注入令牌头
  M->>U: 健康就绪 → 开放对话（无方向时等待创建）
  Note over M,B: 关闭
  U->>M: 退出
  M->>B: POST /api/tasks/current/stop（2.5s 超时）
  B->>P: 关闭 stdin → 等待 ≤5s → kill
  B->>B: 结束 sidecar · flush 日志与 settings
  M->>B: taskkill /pid rust /t /f
```

### 7.2 对话往返与两阶段确认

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
  M->>C: issue（SHA-256 指纹 · TTL 10min）
  M-->>P: ok:false · requiresConfirmation · confirmationId · preview
  P-->>B: tool_execution_end · message_end（预览文本）· agent_settled
  B-->>UI: WS confirmation.created
  UI->>U: 确认卡片（动作 · 目标 · 参数 · 影响 · 同意 / 拒绝）
  U->>UI: 同意
  UI->>B: POST /api/agent/prompt（"同意" + confirmationId）
  B->>P: prompt
  P->>M: tools/call（完全相同参数 + confirmation_id）
  M->>C: consume（指纹校验 · 一次性）
  M->>M: 执行写入 · audit_log
  M-->>P: ok:true · data
  P-->>B: tool_execution_end · message_end · agent_settled
  B-->>UI: WS（结果卡片 · 岗位状态更新）
```

拒绝路径：用户点"拒绝"→ UI 发送"拒绝"消息 → Agent 不得重放；票据 10 分钟后过期，重放返回 410。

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
    B->>UI: 提示"正在生成，切换将停止"
    B->>PA: abort
    PA-->>B: agent_settled
  end
  B->>PA: 关闭 stdin
  PA-->>B: 退出
  B->>B: 轮换方向 B 的 MCP token · 失效 A 的 token · 渲染 B 的 .pi/mcp.json
  B->>PB: node cli.js …（cwd = B 工作区 · --session-dir B · env PROJECT_ID=B · --model B 默认 · --session B 最近会话）
  PB-->>B: get_state → Ready
  B->>B: SessionIndex 扫描 B 的 agent/sessions
  B-->>UI: WS pi.state{project_id:B, session}
  UI->>UI: 切换到 B 的会话 · 顶部"任务属于：A"（若有后台任务）
```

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

### 7.5 登录任务

```mermaid
sequenceDiagram
  participant UI as "渲染进程"
  participant B as "Rust 后端"
  participant Q as "TaskQueue"
  participant L as "BrowserLock"
  participant S as "Python sidecar"
  participant CH as "Chrome"
  UI->>B: POST /api/tasks/login（或 MCP request_login 确认后）
  B->>Q: enqueue(login)
  Q->>L: acquire(Login, ttl=10min)
  alt 锁被持有
    Q-->>B: 409 BROWSER_BUSY
  end
  Q->>S: {"type":"login","chrome_profile":"…/.chrome_profile","port":9333}
  S->>CH: 启动 Chrome（user-data-dir）
  S-->>B: login_state{state:"pending"} · log
  B-->>UI: 系统通知"请在 Chrome 完成登录后回来"
  Note over CH: 用户扫码 / 安全校验
  S->>S: 轮询登录态（wapi geekGetJob code==0，8 次 × 3s）
  S-->>B: login_state{state:"ok"} · cookies{items:[…]}
  B->>B: CookieJar 更新（内存）· 登录状态=可用 · 建议刷新时间
  S-->>B: done
  Q->>L: 释放
  B-->>UI: WS task.update · login_state{state:"ok"}（自动关闭对话框）
```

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
  B->>Q: enqueue(collection, params=已保存配置)
  alt 槽位占用
    Q-->>B: 409 TASK_RUNNING
  end
  Q->>L: acquire(Collection)
  Q->>S: {"type":"collect","keywords","cities","filters","limits","chrome_profile","port":9333}
  loop 每关键词 × 城市（随机顺序 · 随机延迟）
    S-->>B: progress{keyword_index, city_index, collected, added}
    S-->>B: log{level, message}
    S-->>B: jobs_batch{items[]（含 boss_job_id）}
    B->>J: upsert_batch（校验 boss_job_id · similarity_key · 薪资解析）
    J->>SC: score(job, ProfileSummary)
    J->>D: ON CONFLICT(project_id, boss_job_id) 刷新可变字段 · 保留 first_seen · 新岗位 is_new=1
    B-->>UI: WS task.update · task.log
  end
  alt 用户停止
    B->>S: {"type":"stop"}
    S-->>B: done{stats, stopped:true}（已入库不丢失）
  else 完成
    S-->>B: done{stats}
  else 失败
    S-->>B: error{code:"COOKIE_EXPIRED" | "VERIFY_PAGE" | …}
  end
  Q->>L: 释放
  B-->>UI: WS task.update{status: done | stopped | failed}
```

粗评分在入库时执行一次；档案确认 / 拒绝后对该方向全部岗位重评一次（ADR-013）。

### 7.7 浏览器锁冲突

```mermaid
sequenceDiagram
  participant X as "页面写工具（打招呼 / 换微信）"
  participant L as "BrowserLock"
  participant Y as "采集任务"
  X->>L: try_acquire(PageWrite)
  alt 采集 / 登录持锁
    L-->>X: Err(BUSY)
    X-->>X: 返回 409 BROWSER_BUSY · 不点击 · 不排队 · 预览凭证作废
  else 空闲
    L-->>X: Guard
  end
  Y->>L: acquire(Collection)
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
  U->>UI: 上传 resume.pdf
  UI->>B: POST /api/resumes（multipart）
  B->>B: 保存原件 → parser 提取文本 → resumes 行（version 递增 · revision）
  B-->>UI: 跳转档案确认页 · 对话出现卡片"解析简历档案 v2"
  UI->>B: POST /api/agent/prompt "/skill:resume-match"
  B->>P: prompt
  P->>M: get_resume(version=2)
  M-->>P: 简历文本
  P->>M: upsert_profile_items(items[]：source=resume · source_quote · source_ref_json)
  M->>M: 两阶段确认 → 用户同意 → 写入 status=pending
  P-->>B: 汇报"新增 23 项，请到 UI 确认"
  U->>UI: 分组审核 · 编辑 · 拒绝 · 全部确认（二次展示数量）
  UI->>B: POST /api/profile/items/confirm {ids[]}
  B->>B: status=confirmed · 触发该方向岗位重评分
  B-->>UI: 列表更新 · WS profile.updated
```

### 7.9 定制简历证据链

```mermaid
sequenceDiagram
  participant P as "Pi（tailor-resume）"
  participant M as "MCP 工具层"
  participant E as "evidence"
  participant B as "REST"
  participant U as "用户（UI）"
  P->>M: get_job · get_profile（仅 confirmed）
  P->>M: save_resume_suggestions(items[] draft)（确认）
  M->>E: validate_suggestion_items
  M->>M: resume_suggestions status=draft · jd_requirements_json
  U->>B: GET /api/jobs/:id/suggestions
  U->>B: PUT /api/suggestions/:id/decisions {approved, rejected, edited}
  B->>E: validate_suggestion_items（编辑事实型建议须重绑定并重评）
  B->>B: status=reviewed
  alt 某条 risk=needs_confirmation
    U->>B: "我确认这段经历属实" → POST /api/profile/items（source=conversation · source_ref=会话消息）
    U->>B: POST /api/profile/items/confirm
    U->>B: POST /api/suggestions/:id/items/:idx/rebind {profile_item_ids}
    B->>E: 重评 → safe
  end
  P->>M: save_tailored_resume(content_blocks[])（确认）
  M->>E: validate_content_blocks（事实型块 · confirmed · 同方向 · 哈希）
  M->>E: build_evidence_snapshot
  M->>M: 渲染 Markdown → tailored/<id>-<safe>-resume.md · tailored_resumes(revision=1, snapshot)
  U->>B: PUT /api/tailored/:id {content_blocks, expected_revision}
  B->>E: 同一校验 · revision 不匹配 → 409 REV_CONFLICT
```

### 7.10 模拟面试

```mermaid
sequenceDiagram
  participant U as "用户"
  participant UI as "渲染进程"
  participant B as "Rust 后端"
  participant P as "Pi（mock-interview）"
  participant M as "MCP"
  participant X as "扩展 bossagent.ts"
  U->>UI: 岗位详情 → 模拟面试（技术面 · 自动 · 8 题）
  UI->>B: POST /api/agent/prompt（含配置）
  B->>P: prompt
  P->>M: get_job · get_profile
  P->>M: create_interview(job_id, mode, difficulty, question_target, plan_json)（确认）
  M-->>P: session_id
  B->>B: interview_sessions status=active · 面试模式横幅
  P-->>B: message_end(assistant "【第1题】…")
  B->>X: message_end 钩子解析标记
  X-->>B: entry_appended customType=bossagent.interview_turn{kind:question, question_no:1}
  B->>B: interview_messages(interviewer · question · 1)
  B-->>UI: 横幅"技术面 · 第 1/8 题 · 03:12"
  U->>UI: 作答
  UI->>B: POST /api/agent/prompt
  P-->>B: message_end(user) → answer
  P-->>B: message_end(assistant "【点评】…") → summary · "【追问】…" → followup
  U->>UI: 提示 / 跳过
  UI->>B: POST /api/interviews/:id/action {kind:hint} → prompt 带固定前缀 → 记录 hint
  U->>UI: 结束面试
  P->>M: finish_interview(session_id, report_json)（确认）
  M->>M: 校验报告结构（≥5 维度 · 逐题 · 缺口对应 JD）
  M->>M: status=completed · report_json · interviews/<id>-<safe>-report.md
  B-->>UI: 报告卡片 → 报告页
```

### 7.11 默认招呼

```mermaid
sequenceDiagram
  participant U as "用户"
  participant M as "MCP send_greeting"
  participant T as "Throttle · Breaker"
  participant L as "BrowserLock"
  participant W as "WebDriver"
  participant H as "history"
  Note over M: 预览阶段
  M->>T: 校验熔断 · 每日上限 · 间隔 → 不满足则预览即拒绝
  M->>L: try_acquire(PageWrite) → 记录结果 → 立即释放
  M-->>U: 预览{目标 公司 · 职位 · boss_job_id 对齐状态 · 影响} · confirmationId
  U->>M: 同意（相同参数 + confirmation_id）
  Note over M: 执行阶段
  M->>T: 再校验 → 失败则作废凭证
  M->>L: try_acquire(PageWrite) → 失败则作废凭证 · 409
  M->>W: 新建会话（debuggerAddress 附加 或 .chrome_profile 新启）
  W->>W: 打开 /web/geek/jobs · 检查未落在 /web/user · /passport/zp/verify
  W->>W: findCardByJobId(boss_job_id) → Actions 点击卡片
  W->>W: waitForChatButton(boss_job_id, 8–15s) · 面板 jobId 对齐校验
  alt 文案"继续沟通 / 已沟通"
    W-->>M: already_greeted（不点击）
  else 验证页 / 身份不匹配
    W-->>M: error VERIFY_PAGE → 熔断 page_write + send
  else "立即沟通"
    W->>W: Actions 点击 → 弹窗按平台默认文本发送
  end
  M->>H: 拉取历史核验会话已创建
  M->>M: conversations 行 · greeting_sent_at · throttle 计数 · 审计
  M->>L: 释放
  M-->>U: 结果卡片（message_verified · already_greeted · unverified）
  alt 浏览器通道不可用（无 ChromeDriver / 版本不匹配）
    M->>M: 回退 MQTT greet（BossKit 报文）· 同样核验
  end
```

### 7.12 发送单条消息

```mermaid
sequenceDiagram
  participant P as "Pi"
  participant M as "MCP send_message"
  participant V as "validate_outgoing"
  participant T as "Throttle · Breaker"
  participant H as "history"
  participant Q as "MqttPublisher"
  P->>M: send_message(job_id, text)
  M->>V: 1–200 字 · 单行 · 无 URL / 链接 / 电话 → 失败 VALIDATION
  M->>M: 无会话 → CONVERSATION_NOT_FOUND（提示先打招呼）
  M->>T: 熔断 · 间隔 · 上限
  M-->>P: 预览{全文 · 目标 · confirmationId}（指纹含全文）
  Note over P: 用户编辑文本 → 新预览 · 旧凭证立即失效
  P->>M: 重放（相同参数 + confirmation_id）
  M->>T: 再校验 → 失败则作废凭证
  M->>H: 读历史：精确文本已存在 → already_sent
  M->>Q: CONNECT → CONNACK → PUBLISH(QoS1) → PUBACK
  M->>H: 轮询 ≤3 次 × 500ms 精确核验（发送方 + 目标 + 文本）
  alt 命中
    H-->>M: message_verified
  else 未命中
    H-->>M: unverified（不重发 · 黄色提示）
  else API code 7 / 37 · HTTP 401 / 403 / 429
    H-->>M: rejected → 熔断 send
  end
  M->>M: chat_messages(delivery_state · confirmation_id · text_sha256) · throttle.last_send_ts · 审计
```

PUBACK 不是送达证明（PRD F-10-05）。

### 7.13 熔断与解除

```mermaid
sequenceDiagram
  participant Z as "mqtt · history · webdriver"
  participant BR as "CircuitBreaker"
  participant S as "settings 表"
  participant B as "Rust 后端"
  participant UI as "渲染进程"
  participant U as "用户"
  Z-->>B: 验证页 / 限流 / code 7 / 身份不匹配 / rejected / unverified
  B->>BR: trip(scope, reason)
  BR->>S: 持久化 breaker.<scope>=true · reason · tripped_at
  B-->>UI: WS breaker.tripped{scope, reason}
  UI->>U: 顶部横幅 · 发送类工具显示禁用
  Note over B: 重启应用 → 读 settings → 仍为 open
  U->>UI: 设置 → 沟通克制 → 查看触发原因 → 解除
  UI->>B: POST /api/settings/breaker/reset {scope}
  B->>BR: reset
  BR->>S: breaker.<scope>=false
  B->>B: 审计（解除 · 原 reason）
  B-->>UI: WS breaker.reset
```

### 7.14 换微信

```mermaid
sequenceDiagram
  participant M as "MCP exchange_wechat"
  participant T as "Breaker"
  participant L as "BrowserLock"
  participant W as "WebDriver"
  M->>T: breaker.page_write → open 则拒绝
  M->>L: try_acquire → 预览（不持锁）→ 用户同意 → 再校验 → try_acquire
  M->>W: 会话（debuggerAddress 附加 或 .chrome_profile 新启 + Cookie 注入）
  W->>W: 打开 /web/geek/chat · readyState complete
  W->>W: 定位会话（按 boss_job_id 对齐 · 标题 / 公司兜底）· scrollIntoView · 点击
  W->>W: countExchangeCards → before
  alt before>0 且按钮不存在
    W-->>M: already_exchanged
  else 按钮 disabled
    W-->>M: error ACTION_DISABLED（不重试）
  else 点击"换微信"
    W->>W: 等待 .exchange-tooltip → 点击"确定"
    W->>W: 等待 count > before（≤15s）
    W-->>M: exchange_verified
  else 落在验证页
    W-->>M: error VERIFY_PAGE → 熔断 page_write
  end
  M->>M: conversations.wechat_exchange_state · 审计（不含微信号）
  M->>L: 释放
```

---

## 8. 并发与资源所有权

### 8.1 tokio 任务模型

| 资源 | 模型 |
|---|---|
| HTTP / WS 连接 | 每连接一个 tokio 任务；WS 按 `project_id` 过滤后再发送，慢消费者触发 `Lagged` → 要求快照 |
| SQLite | `Db{Mutex<Connection>}` 单连接；所有调用经 `spawn_blocking`；WAL 允许并发读但本项目仍串行化，换取简单的隔离保证 |
| Pi 进程 | 一个 stdout reader 任务（分帧）+ 一个 `mpsc<String>` writer 任务（写 stdin）+ 一个 exit watcher |
| Python sidecar | 同上三任务 |
| EventBus | 每 `project_id` 一个 `tokio::sync::broadcast`，容量 2048；消费者滞后返回 `Lagged(n)` |
| 子进程结束 | Windows `taskkill /pid <pid> /t /f`（Chrome 实例可能派生子进程） |

禁止：在任何 `await` 之间持有 `std::sync::Mutex` 跨越 DB 调用；在 Pi reader 任务中做阻塞 IO。

### 8.2 串行任务队列

```mermaid
stateDiagram-v2
  [*] --> queued
  queued --> running
  running --> stopping: "stop 请求"
  stopping --> stopped: "sidecar 确认停止 · 已入库保留"
  running --> stopped: "优雅停止完成"
  running --> done
  running --> failed
  stopped --> [*]
  done --> [*]
  failed --> [*]
```

| 项 | 规则 |
|---|---|
| 单槽 | `TaskQueue` 持有 `Option<RunningTask>`；`start_collection` / `login` / `ocr` 在入队前检查槽位 → `409 TASK_RUNNING`（PRD F-02-03、AC-02-5） |
| 持久化 | `tasks` 表一行；`status` 实时更新；`stats_json` 在 `done` 时写入 |
| 日志 | 环形缓冲 2000 行 + `logs/tasks/<task_id>.log`；`GET /api/tasks/:id/logs?since=n` 增量；SSE 可选 |
| 停止 | `POST /api/tasks/:id/stop` → `stopping` → sidecar `{"type":"stop"}` → `done{stopped:true}`；已入库岗位不丢失（AC-02-3） |
| 归属 | 任务携带 `project_id`；切换方向后任务继续在后台，UI 显示"任务属于：A"（PRD §3.1） |
| 锁 | 任务体内部获取浏览器锁（§8.3），队列本身不持锁 |

### 8.3 全局浏览器互斥锁

```mermaid
stateDiagram-v2
  [*] --> Free
  Free --> Held: "acquire / try_acquire(owner)"
  Held --> Free: "LockGuard drop"
  Held --> Free: "TTL 到期（仅 login · 10 min）"
```

`BrowserLock = Mutex<LockState{owner: Option<Owner{kind, task_id, project_id, acquired_at, ttl}>>}>`；`acquire().await` 等待（仅采集 / 登录任务使用），`try_acquire()` 立即返回（页面写与预览检查使用）；RAII `LockGuard` 在 drop 时释放并广播 `browser_lock.released`。

**"谁阻塞谁"表**（ADR-007；PRD §3.0、§6.5）：

| 当前持锁者 | 请求者 | 行为 |
|---|---|---|
| 采集任务 | 登录 | 409 `BROWSER_BUSY` |
| 采集任务 | 打招呼 / 换微信 | 409，不点击、不排队 |
| 登录任务 | 采集 | 409 |
| 登录任务 | 打招呼 / 换微信 | 409 |
| 页面写（招呼 / 换微信） | 采集 / 登录 | 409 |
| 页面写 | 另一个页面写 | 409（一次只执行一个岗位的一条写动作） |
| 页面写 | 预览阶段的检查 | `try_acquire` 成功后立即释放，预览不持锁 |
| 无 | 任意 | 获取 |

规则：
1. 预览阶段与执行阶段各 `try_acquire` 一次；执行阶段失败 → 作废凭证、不发送（PRD F-10-06）。
2. 锁冲突一律 **不自动排队**，由用户稍后重新发起。
3. 页面动作不得中途接管采集中的 Chrome；只有采集结束并释放锁后，页面动作才可通过 `debuggerAddress` 附加到该已登录实例（PRD §6.5）。
4. "沟通中"是岗位业务状态，不占锁。

### 8.4 发送节流与持久化熔断

| 组件 | 规则 | 持久化 |
|---|---|---|
| `Throttle` | 账号级最小发送间隔（默认 60 s，`send_greeting` 与 `send_message` 共用）；全局每日新招呼上限（默认 10）；跨所有方向合并计数；换微信不计条数 | `settings`：`throttle.last_send_ts`、`throttle.greeting_count.<yyyy-mm-dd>` |
| `CircuitBreaker` | 两路：`send`（MQTT 发送与招呼）与 `page_write`（浏览器页面动作）；触发条件见 PRD F-10-10；`open` 时发送类工具在预览阶段即拒绝 | `settings`：`breaker.send`、`breaker.page_write`、`breaker.reason`、`breaker.tripped_at`；重启不自动解除 |

预览与执行**双校验**：间隔 / 上限 / 熔断在预览阶段与执行阶段各检查一次；执行阶段失败 → 作废凭证。

### 8.5 确认票据

| 项 | 规则 |
|---|---|
| 存储 | `ConfirmationStore{HashMap<Id, Ticket>}` 内存态（ADR-008）；重启丢失 → 410 → UI"已过期，请重新发起"（与 PRD §3.4 既有 UX 一致） |
| `Ticket` | `{id, action, project_id, fingerprint, expires_at, job_id?, text_sha256?}` |
| 指纹 | `SHA-256(canonical_json({action, project_id, params}))`，键排序、无空白；`send_message` 的全文绑定自动成立（PRD §4.5） |
| TTL | 10 分钟；一次性；过期 / 已用 / 未知 → 410；缺少 → 428；不匹配 → 409 |
| 作用域 | 票据绑定 `project_id` 与 MCP scope；跨方向重放 → 409；凭证不可跨岗位复用 |
| 审计 | issue / consume / reject 均写 `audit_log` |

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
| 鉴权 | `X-BossAgent-Token`（Electron 主进程注入）；`Origin` 必须为渲染进程来源；`Host` 必须为 `127.0.0.1:<port>`（防 DNS rebinding） |
| 错误体 | `{"ok":false,"code":"TASK_RUNNING","message":"已有任务正在运行","details":{}}`；错误码总表见附录 C |
| 写操作 | REST 写由用户在 UI 的显式动作触发（保存审阅决定、确认档案项、编辑定制简历），不需要确认卡片；平台写（招呼 / 消息 / 换微信）无论从 UI 按钮还是 Agent 发起，都走预览 → 确认卡片 → 执行（ADR-015） |

### 9.2 REST API 目录

| 资源 | 方法 · 路径 | 用途 | 写 | 主要错误码 |
|---|---|---|---|---|
| 健康 | `GET /api/health` | 组件状态（db · pi · sidecar · chrome · chromedriver · breaker · env） | 否 | — |
| 环境 | `GET /api/env` · `POST /api/env/recheck` | 环境检测报告 / 重新检测 | 否 | — |
| 方向 | `GET /api/projects` · `GET /api/projects/current` · `GET /api/projects/:id/overview` | 列表 / 当前 / 概览（F-01-04） | 否 | NOT_FOUND |
| 方向 | `POST /api/projects` | 创建（生成工作区、`.pi/mcp.json`、`AGENTS.md`；F-01-01） | 是 | VALIDATION · REV_CONFLICT |
| 方向 | `POST /api/projects/:id/switch` | 切换（重启 Pi，§7.3） | 是 | PI_UNAVAILABLE |
| 方向 | `PATCH /api/projects/:id` · `PUT /api/projects/:id/config` | 重命名 / 更新采集配置（F-01-03 · F-02-02） | 是 | VALIDATION |
| 方向 | `DELETE /api/projects/:id` | 删除（规范化路径校验；AC-01-2） | 是 | VALIDATION |
| 登录 | `GET /api/login-state` | Cookie 时间 · 可用 / 建议刷新 / 已失效 | 否 | — |
| 任务 | `POST /api/tasks/login` · `POST /api/tasks/collection` · `POST /api/tasks/collection/process-partial`（P1） | 启动串行任务 | 是 | TASK_RUNNING · BROWSER_BUSY |
| 任务 | `GET /api/tasks/current` · `GET /api/tasks?limit` · `GET /api/tasks/:id/logs?since` · `GET /api/tasks/:id/logs/stream`（SSE） | 状态 / 历史 / 日志增量 / 日志流（F-02-04） | 否 | NOT_FOUND |
| 任务 | `POST /api/tasks/:id/stop` | 优雅停止 | 是 | NOT_FOUND |
| 岗位 | `GET /api/jobs` | 筛选 / 排序 / cursor（与 `search_jobs` 共用 `JobFilter`；AC-06-2） | 否 | VALIDATION |
| 岗位 | `GET /api/jobs/:id` · `GET /api/jobs/:id/related` | 详情 / 关联简历 · 面试 · 沟通（F-06-02） | 否 | NOT_FOUND |
| 岗位 | `GET /api/jobs/filters/meta` | 筛选项元数据（12h 缓存；F-02-10） | 否 | — |
| 岗位 | `PUT /api/jobs/:id/candidate` · `DELETE /api/jobs/:id/candidate` | UI 加入 / 更新 / 移除候选 | 是 | NOT_FOUND · VALIDATION |
| 岗位 | `GET /api/jobs/export`（P2） | CSV / Excel | 否 | — |
| 简历 | `POST /api/resumes` | 上传（multipart，≤10 MB；F-03-01） | 是 | VALIDATION · PARSE_FAILED |
| 简历 | `GET /api/resumes` · `GET /api/resumes/:id` · `GET /api/resumes/:id/text` | 版本列表 / 详情 / 提取文本 | 否 | NOT_FOUND |
| 档案 | `GET /api/profile/items` · `GET /api/profile/items/:id` | 分组列表 / 详情（F-03-04） | 否 | — |
| 档案 | `POST /api/profile/items` | 手动新增（source=manual）或"我确认这段经历属实"（source=conversation；F-03-06 · F-07-03） | 是 | VALIDATION |
| 档案 | `PATCH /api/profile/items/:id` | 编辑字段 | 是 | NOT_FOUND |
| 档案 | `POST /api/profile/items/confirm` · `POST /api/profile/items/reject` | 确认 / 拒绝（批量；触发重评分） | 是 | NOT_FOUND |
| 档案 | `POST /api/profile/items/merge` · `POST /api/profile/items/:id/split` | 合并 / 拆分 | 是 | VALIDATION |
| 建议 | `GET /api/jobs/:id/suggestions` · `GET /api/suggestions/:id` | 建议清单 | 否 | NOT_FOUND |
| 建议 | `PUT /api/suggestions/:id/decisions` | 保存审阅决定（`decisions_json`；UI REST；F-07-03） | 是 | NOT_FOUND · EVIDENCE_* |
| 建议 | `POST /api/suggestions/:id/items/:idx/rebind` | 编辑事实型建议后重绑定证据并重评风险 | 是 | EVIDENCE_* |
| 定制简历 | `GET /api/tailored` · `GET /api/tailored/:id` | 列表 / 详情（含证据快照） | 否 | NOT_FOUND |
| 定制简历 | `PUT /api/tailored/:id` | 编辑保存（`content_blocks` + `expected_revision`；同一校验；F-07-05） | 是 | REV_CONFLICT · EVIDENCE_* |
| 定制简历 | `POST /api/tailored/:id/export`（P1） | 导出 PDF / DOCX | 否 | — |
| 面试 | `GET /api/interviews` · `GET /api/interviews/:id` | 列表 / 详情（方案 · 问答 · 报告） | 否 | NOT_FOUND |
| 面试 | `POST /api/interviews/:id/action` | 提示 / 跳过 / 结束 → 组装 prompt（F-04-10） | 是 | NOT_FOUND |
| 面试 | `POST /api/interviews/:id/abort` | 用户放弃 → `aborted` | 是 | — |
| 面试 | `POST /api/interviews/:id/to-suggestions` | 报告建议转入简历建议草案 | 是 | — |
| Agent | `GET /api/agent/state` | 快照：Pi 状态 · 模型 · 当前会话 · is_streaming · 最近事件 seq | 否 | — |
| Agent | `POST /api/agent/prompt` | 发送消息（可带 `pinned_job_id`；F-04-08） | 是 | PI_UNAVAILABLE |
| Agent | `POST /api/agent/abort` · `POST /api/agent/restart` | 停止生成 / 重启 Pi（F-04-07 · F-04-11） | 是 | — |
| Agent | `GET /api/agent/models` · `PUT /api/agent/model` · `GET /api/agent/commands` | 模型 / 斜杠菜单（F-04-04 · F-04-06） | 是（model） | — |
| 会话 | `GET /api/sessions` · `POST /api/sessions` · `PATCH /api/sessions/:id` · `DELETE /api/sessions/:id` · `POST /api/sessions/:id/switch` | 新建 / 重命名 / 删除 / 同方向切换（F-04-05） | 是 | NOT_FOUND |
| 沟通 | `GET /api/conversations` · `GET /api/jobs/:id/conversation` | 会话列表 / 单岗位最近消息（脱敏；F-10-01 · F-10-08） | 否 | NOT_FOUND |
| 沟通 | `GET /api/jobs/:id/conversation/refresh` | 拉取平台历史并落库（F-10-08 刷新对话） | 是 | PLATFORM_* |
| 沟通 | `POST /api/jobs/:id/greeting/preview` → `POST /api/jobs/:id/greeting/execute` | UI 按钮发起默认招呼（预览 → 确认卡片 → 执行） | 是 | BREAKER_OPEN · THROTTLED · DAILY_LIMIT · BROWSER_BUSY · CONFIRMATION_* |
| 沟通 | `POST /api/jobs/:id/message/preview` → `POST /api/jobs/:id/message/execute` | UI 发送 Agent 起草并经用户编辑的单条消息 | 是 | 同上 + VALIDATION · CONVERSATION_NOT_FOUND |
| 沟通 | `POST /api/jobs/:id/wechat/preview` → `POST /api/jobs/:id/wechat/execute` | UI 换微信 | 是 | BREAKER_OPEN · BROWSER_BUSY · CHROMEDRIVER_UNAVAILABLE · CONFIRMATION_* |
| 设置 | `GET /api/settings` · `PUT /api/settings` | 读 / 写设置（按附录 F 校验键与上下限） | 是 | VALIDATION |
| 设置 | `POST /api/settings/breaker/reset` | 手动解除熔断（写审计；AC-10-12） | 是 | — |
| 设置 | `GET /api/settings/mcp-access` · `POST /api/settings/mcp-access/rotate`（P1） | 外部客户端配置 / 轮换外部 token | 是 | — |
| 审计 | `GET /api/audit` | 审计日志（F-09-06） | 否 | — |
| 工作区 | `GET /api/workspace/paths` | 返回可打开的目录路径（实际打开由主进程 IPC 执行并校验） | 否 | — |

### 9.3 WebSocket 事件流

- 端点 `GET /ws/agent`（升级请求）；鉴权同 REST；连接绑定当前方向（切换方向时服务端关闭并要求重连，或客户端以 `?project_id=` 重连）。
- 信封：

```json
{"seq": 1842, "project_id": 3, "kind": "agent.event", "ts": "2026-12-02T09:30:00+08:00", "payload": {"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "contentIndex": 0, "delta": "…"}}}
```

| `kind` | `payload` | 触发 |
|---|---|---|
| `agent.event` | Pi 原始事件（透传，字段容错） | Pi stdout |
| `pi.state` | `{status, model, session, stderr_tail?}` | §6.9 状态变化 |
| `task.update` / `task.log` | 任务状态 / 日志增量 | 任务队列 |
| `confirmation.created` / `confirmation.resolved` | 确认卡片内容 / 结果 | 票据 issue / consume |
| `interview.update` | `{session_id, question_no, target, elapsed}` | 面试捕获 |
| `conversation.update` | `{job_id, last_message, delivery_state}` | 核验完成 |
| `breaker.tripped` / `breaker.reset` | `{scope, reason}` | 熔断 |
| `profile.updated` / `jobs.updated` | 批量变更摘要 | 档案确认 / 重评分 / 采集 |
| `health.update` | 组件状态 | 周期 5 s |

补偿：客户端记录 `last_seq`；重连时 `GET /api/agent/state?since=<seq>` 返回快照 + 环形缓冲中 `> seq` 的事件；超出缓冲则只返回快照并要求刷新页面数据。

### 9.4 MCP 服务

| 项 | 设计 |
|---|---|
| 挂载 | `Router::nest_service("/mcp", StreamableHttpService::new(...))`；外层 tower layer 解析 `Authorization: Bearer` → `McpScope` 注入 request extensions |
| 鉴权 | 方向作用域 token（Pi）或外部 token（只读 + 显式 `project_id`）；`Origin` 为本地 |
| 工具实现 | `#[tool_router]` + `#[tool(name, description(中文), readOnlyHint / destructiveHint)]`；参数由 `schemars` 派生 |
| 成功信封 | `{"ok":true,"data":{…}}` 同时写入 `structuredContent` 与 text |
| 失败信封 | `isError:true`，`structuredContent = {"ok":false,"code","message","details"}`；MCP 工具调用无 HTTP 状态，错误码用字符串 + 文档中的数字等价（附录 C） |
| 两阶段确认 | 所有写工具签名含 `confirmation_id: String = ""`；首次调用返回预览；重放校验指纹并一次性消费 |
| 并发 | 写工具在 `tokio::sync::Mutex` 写锁下串行（对应 BossFlow `write_lock`）；读工具无锁 |

**确认预览（跨模块契约）**：

```json
{
  "ok": false,
  "requiresConfirmation": true,
  "code": "CONFIRMATION_REQUIRED",
  "confirmationId": "9f1c…",
  "expiresAt": "2026-12-02T09:40:00+08:00",
  "expiresInSeconds": 600,
  "preview": {
    "action": "send_message",
    "title": "发送消息到 BOSS",
    "target": {"job_id": 123, "company": "字节跳动", "title": "后端开发", "boss_job_id": "a1b2…", "aligned": true},
    "params": {"text": "您好，想了解一下这个岗位是否有远程或混合办公的安排？"},
    "impact": "这将真实发送到 BOSS 直聘；发送后将以平台历史核验。",
    "warnings": []
  },
  "nextStep": "把这份完整预览展示给用户；用户明确同意后，以完全相同参数并携带 confirmation_id 重新调用。"
}
```

**工具目录**（30 个；定义见 PRD §4.2）：

| 组 | 读工具（`readOnlyHint`） | 写工具（两阶段确认） | 平台写（另加 `destructiveHint` + 节流 / 熔断 / 锁） |
|---|---|---|---|
| projects | `list_projects` · `get_project` | `create_project` · `update_project_config` | — |
| jobs | `search_jobs` · `get_job` · `list_candidates` | `set_candidate_status` | — |
| collection | `get_login_state` · `get_task_status` | `request_login` · `start_collection` · `stop_collection` | — |
| profile | `get_resume` · `get_profile` | `upsert_profile_items` · `confirm_profile_items` | — |
| resumes | `list_tailored_resumes` · `get_tailored_resume` | `save_resume_suggestions` · `save_tailored_resume` | — |
| interviews | `list_interviews` · `get_interview` | `create_interview` · `finish_interview` | — |
| messaging | `get_conversation` · `list_conversations` | — | `send_greeting` · `send_message` · `exchange_wechat` |

### 9.5 Pi RPC 命令与事件映射

| BossAgent 用途 | RPC 命令 | 备注 |
|---|---|---|
| 发送用户消息 / 确认同意 / 快捷动作文案 / 斜杠命令 | `prompt {message}` | 响应 `disposition` |
| 流式中插入引导 / 排队后续 | `steer {message}` / `follow_up {message}` | 预留给 UI"立即补充" |
| 停止生成 | `abort {}` | 等空闲后响应 |
| 就绪判定 / 恢复 UI | `get_state {}` | `sessionFile` · `sessionId` · `sessionName` · `isStreaming` |
| 渲染历史 | `get_messages {}` | 重连 / 切换会话后 |
| 设置页统计 | `get_session_stats {}` | token · cost |
| 模型 | `get_available_models {}` / `set_model {provider, modelId}` | 持久化到 `settings project.<id>.model` |
| 斜杠菜单 | `get_commands {}` | `source:"skill"` → `/skill:*` |
| 会话 | `new_session {}` / `switch_session {sessionPath}` / `set_session_name {name}` | 仅同方向；跨方向重启进程 |
| 扩展 UI | 响应 `extension_ui_request` → 发送 `extension_ui_response {id, value | confirmed | cancelled}` | 与请求 `id` 相同 |

事件：见 §6.6 映射表与附录 A。

### 9.6 Sidecar JSONL 协议

严格每行一个 JSON 对象（UTF-8，LF）；stdout 仅协议，stderr 为 sidecar 自身诊断；`id` 由 Rust 生成并原样回显在 `done` / `error` 中，`seq` 由 sidecar 递增。

**Rust → Python**：

```json
{"id":"c1","type":"ping"}
{"id":"c2","type":"login","chrome_profile":"<path>","port":9333}
{"id":"c3","type":"collect","chrome_profile":"<path>","port":9333,"keywords":["Rust","后端"],"cities":{"上海":101020100},"filters":{"position":"","jobType":"","salary":"405","experience":"104","degree":"","industry":"","scale":"","stage":""},"limits":{"new_job_target":40,"max_jobs":100,"max_scrolls":30},"existing_job_ids":["a1b2","c3d4"]}
{"id":"c4","type":"stop"}
{"id":"c5","type":"process_partial","file":"<path>/crawl_partial.json"}
{"id":"c6","type":"ocr","file":"<path>/resume/raw.pdf","dpi":200}
```

**Python → Rust**：

```json
{"seq":1,"type":"log","level":"info","message":"开始采集：Rust × 上海"}
{"seq":2,"type":"progress","keyword":"Rust","keyword_index":1,"keyword_total":2,"city":"上海","city_index":1,"city_total":1,"collected":12,"added":8}
{"seq":3,"type":"jobs_batch","items":[{"boss_job_id":"a1b2…","title":"后端开发","company":"字节跳动","city":"上海","district":"杨浦","salary":"15K-25K·14薪","exp":"3-5年","edu":"本科","desc":"…JD 全文…","url":"https://www.zhipin.com/job_detail/a1b2….html","security_id":"…","skills":["Rust","Tokio"],"welfare":["五险一金"],"brand":{"industry":"互联网","scale":"10000人以上","stage":"已上市"},"hr":{"name":"张女士","title":"HR"},"live_status":"open","raw":{}}]}
{"seq":4,"type":"login_state","state":"ok","cookie_expires_at":"2026-12-09T00:00:00+08:00"}
{"seq":5,"type":"cookies","items":[{"name":"wt2","value":"…","domain":".zhipin.com","expires_at":"…"},{"name":"__zp_stoken__","value":"…","domain":".zhipin.com","expires_at":"…"}]}
{"seq":6,"type":"done","id":"c3","stats":{"collected":56,"added":41,"detail_fetched":41,"stopped":false}}
{"seq":7,"type":"error","id":"c3","code":"COOKIE_EXPIRED","message":"…"}
{"seq":8,"type":"ocr_result","id":"c6","text":"…"}
```

约定：
- `jobs_batch.items[]` 已完成清洗（薪资解析、分类、`similarity_key`）；**`boss_job_id` 必填**（取自 BossFlow 内部 `encryptJobId`），Rust 对缺失者拒绝入库（PRD §6.3）。
- `cookies` 事件只在 `login` 与 `collect` 登录态确认后发出；Rust 仅保存在内存 `CookieJar`（§11.5）。
- `error.code` 枚举：`COOKIE_EXPIRED` · `VERIFY_PAGE` · `CHROME_LAUNCH_FAILED` · `PARSE_ERROR` · `NETWORK` · `TIMEOUT` · `INTERNAL`。
- `collect` 期间 Rust 可随时发送 `{"type":"stop"}`（无需等 `id` 响应）。
- `existing_job_ids` 用于 sidecar 跳过详情补全（BossFlow 的 FAST 路径）。

### 9.7 WebDriver 使用约定

| 项 | 约定 |
|---|---|
| Driver 地址 | 默认 `http://127.0.0.1:9515`；设置页可改；校验 host ∈ {`127.0.0.1`, `localhost`, `::1`}，否则拒绝 |
| 会话 | `POST /session`，`goog:chromeOptions`：`debuggerAddress`（附加已登录实例）或 `args:["--user-data-dir=<工作区>/.chrome_profile"]`；`excludeSwitches:["enable-automation"]`、`useAutomationExtension:false`、`args:["--disable-blink-features=AutomationControlled","--window-size=1440,900"]`；不设 UA、不设设备指标；非 headless |
| 等待 | `POST /session/{id}/execute/async` 执行 MutationObserver 脚本，脚本超时 8–15 s；超时后做一次最终查询；不纯轮询 |
| 点击 | W3C Actions：获取元素中心 → `pointerMove` → `pointerDown` → `pointerUp`；失败回退 DOM `click()`；点击间隔人类化（300–900 ms） |
| 对齐校验 | 卡片：`a[href*='/job_detail/<boss_job_id>']`；详情面板：`[href*='<boss_job_id>']`；不一致即拒绝点击（AC-10-10） |
| 页面状态 | URL 含 `/web/user` → 未登录；含 `/passport/zp/verify` → 需验证；均停止并按 F-10-10 熔断 |
| 重建 | 会话失联（`invalid session id`）最多重建一次 |
| 结束 | `DELETE /session/{id}` 在 `Drop` 中执行；不结束附加的宿主 Chrome |
| 诊断 | 返回选择器候选数、body 长度、当前 URL；不含 Cookie |

脚本与选择器清单见附录 D。

### 9.8 Pi 扩展接口

| 接口 | 用途 | 契约 |
|---|---|---|
| `pi.on("resources_discover")` | 返回 `{skillPaths:[<资源目录>/skills/*]}` | 只读；不改 cwd |
| `pi.registerCommand("bossagent:health")` | 写自定义条目 `bossagent.health{tools, model, piVersion}` | 经 `prompt "/bossagent:health"` 触发；`disposition:"handled"` |
| `pi.on("message_end")` | 面试 active 时解析标记并 `appendEntry("bossagent.interview_turn")` | 标记集合：`【第N题】` `【追问】` `【提示】` `【点评】` |
| `pi.appendEntry` | 自定义条目进入会话 JSONL（`custom` 类型，不进入 LLM 上下文） | Rust 经 `entry_appended` 读取 |
| 不使用 | `project_trust`（ADR-004）、`registerTool`（工具全部来自 MCP）、`pi.exec`（不执行 shell） | — |

---

## 10. 数据架构

### 10.1 存储分工

| 存储 | 内容 | 原则 |
|---|---|---|
| SQLite `<HOME>/bossagent.db` | 15 张表：12 个业务实体 + `agent_sessions` + `settings` + `audit_log`（PRD §5.2） | 唯一事实源；WAL；所有查询强制 `project_id` |
| 工作区文件 `projects/p_<id>/` | 简历原件与文本、定制简历 md、面试报告 md、任务日志、`crawl_partial.json`、`.chrome_profile`、`AGENTS.md`、`.pi/mcp.json`、Pi 会话 | 路径由后端生成；DB 存相对 `HOME` 的路径 |
| 内存态 | 确认票据、MCP scope、Cookie、浏览器实例、EventBus 缓冲 | 可丢失；重启重建 |
| Pi 会话文件 `agent/sessions/*.jsonl` | Pi 拥有 | Rust 只读 + 删除；索引在 `agent_sessions` |

### 10.2 表结构

类型缩写：I = INTEGER，T = TEXT，R = REAL。所有时间列为 ISO 8601 文本。`project_id` 为 INTEGER FK → `projects.id`，除 `settings` / `audit_log`（可空）外全部 NOT NULL。

**projects**

| 列 | 类型 | 约束 / 说明 |
|---|---|---|
| id | I | PK |
| name | T | UNIQUE；显示名 |
| workspace_dir | T | UNIQUE；`projects/p_<id>` 相对路径；不随重命名变化 |
| config_json | T | `keywords[]`、`cities[{name,code}]`、`filters{…}`、`limits{new_job_target,max_jobs,max_scrolls}`、`min_salary`、`blacklist{keywords[],companies[]}` |
| created_at / updated_at | T | |

**jobs**

| 列 | 类型 | 约束 / 说明 |
|---|---|---|
| id | I | PK |
| project_id | I | FK |
| boss_job_id | T | NOT NULL；`UNIQUE(project_id, boss_job_id)` |
| similarity_key | T | md5(norm_company + norm_title + norm_city)；仅分组 |
| title · company · city · district | T | |
| salary_text · salary_avg · salary_tier | T · R · T | tier：<8K / 8-15K / 15-30K / 30-50K / 50K+ |
| experience · degree | T | |
| skills_json · welfare_json · brand_json · hr_json | T | |
| description | T | JD 全文 |
| url · security_id | T | |
| coarse_score · coarse_reasons_json · coarse_confidence · fit_level | R · T · T · T | 1–5 |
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

**resume_suggestions**

| 列 | 类型 | 约束 |
|---|---|---|
| id · project_id · job_id | I | |
| jd_requirements_json | T | 硬性 / 优先 / 加分，含引用 |
| items_json | T | `{action, original, suggestion, jd_quote, profile_item_ids[], risk}` |
| decisions_json | T NULL | UI REST 写入 |
| status | T | draft / reviewed |
| created_at · updated_at | T | |

**tailored_resumes**

| 列 | 类型 | 约束 |
|---|---|---|
| id · project_id · job_id · suggestion_id | I | |
| content_blocks_json | T | `{block_id, kind, text, profile_item_ids[], content_hash}` |
| content_md · file_path | T | 服务端渲染 |
| evidence_snapshot_json | T | `[{id, status, content_hash}]` |
| revision | I | 乐观锁 |
| created_at · updated_at | T | |

**interview_sessions**

| 列 | 类型 | 约束 |
|---|---|---|
| id · project_id · job_id | I | |
| mode · difficulty · question_target | T · T · I | |
| status | T | planned / active / completed / aborted |
| plan_json · report_json | T | report 可空 |
| pi_session_id | T | |
| started_at · ended_at | T | |

**interview_messages**

| 列 | 类型 | 约束 |
|---|---|---|
| id · session_id | I | FK session（`project_id` 经 session 推导） |
| role · kind · question_no · content | T · T · I · T | |
| created_at | T | |

**tasks**

| 列 | 类型 | 约束 |
|---|---|---|
| id · project_id | I | |
| kind | T | collection / login / ocr / live_status |
| status | T | queued / running / stopping / stopped / done / failed |
| params_json · stats_json · log_path · error_code · error_message | T | |
| started_at · finished_at | T | |

**conversations**

| 列 | 类型 | 约束 |
|---|---|---|
| id · project_id · job_id | I | `UNIQUE(project_id, job_id)` |
| boss_remote_id | T | 不展示、不入日志 |
| hr_name · hr_title | T | 脱敏 |
| greeting_sent_at · last_direction · last_message_at · last_synced_at · unread_count | T · T · T · T · T · I | |
| wechat_exchange_state · wechat_exchanged_at | T · T | none / exchange_verified / already_exchanged / failed |

**chat_messages**

| 列 | 类型 | 约束 |
|---|---|---|
| id · conversation_id | I | |
| direction · source | T | incoming / outgoing；platform / agent_draft / user |
| content | T | 已脱敏 |
| delivery_state | T | pending / message_verified / already_sent / rejected / unverified |
| confirmation_id · text_sha256 | T | outgoing 必填 |
| sent_at | T | |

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
| interview_sessions | `(project_id, job_id, status)` |
| interview_messages | `(session_id, question_no)` |
| tasks | `(project_id, started_at DESC)` |
| conversations | `UNIQUE(project_id, job_id)`；`(project_id, last_message_at DESC)` |
| chat_messages | `(conversation_id, sent_at)` |
| audit_log | `(ts)`；`(project_id, ts)` |

查询模式：岗位筛选为 `jobs` 单表 + 可选 `JOIN candidates`，`WHERE project_id = ? AND …` + `ORDER BY` + `LIMIT/OFFSET`（cursor 编码为排序键 + id）；1000 行 < 300 ms 由覆盖索引与单连接保证（AC-06-1）。v1 关键词用 `LIKE`，P2 可引入 FTS5。

### 10.4 迁移策略

- refinery `embed_migrations!`，文件 `backend/migrations/V1__baseline.sql`（全部表与索引）、`V2__seed_filters.sql`（内置筛选项回退表）（ADR-014）。
- 连接 PRAGMA：`journal_mode=WAL`、`foreign_keys=ON`、`busy_timeout=5000`、`synchronous=NORMAL`。
- 发布后只做增量 `Vn__*.sql`，不改历史迁移；启动时迁移失败 → health 标红并阻止写入。
- `settings` 中保存 `schema_version` 仅供诊断。

### 10.5 文件布局与路径安全

布局见 PRD §5.3。路径规则：

| 规则 | 说明 |
|---|---|
| 目录名 | 方向目录固定为 `projects/p_<project_id>`；名称不入路径 |
| 删除校验 | 解析为绝对路径并规范化（`canonicalize`），必须以 `<HOME>/projects/` 为前缀且 basename 匹配 `^p_<id>$`；否则 400（AC-01-2） |
| `safe_name()` | 去除 `<>:"/\|?*` 与控制字符、结尾点与空格，截断 60 字符；仅用于 `<resume_id>-<safe>-resume.md` 的可读部分；唯一性由 id 保证 |
| 打开目录 | 渲染进程经 IPC 请求主进程打开；主进程校验路径在 `HOME` 内 |
| 相对路径 | DB 中存相对 `HOME` 的路径；`HOME` 迁移时整体可搬 |

### 10.6 证据链数据模型

```mermaid
flowchart LR
  PI["profile_items<br/>status=confirmed"] --> SG["resume_suggestions.items_json<br/>profile_item_ids[] · risk"]
  SG --> CB["tailored_resumes.content_blocks_json<br/>profile_item_ids[] · content_hash"]
  CB --> ES["evidence_snapshot_json<br/>id · status · content_hash"]
  CV["conversation 确认项<br/>source=conversation"] --> PI
```

| 函数 | 规则 |
|---|---|
| `validate_suggestion_items(items, lookup)` | 经验 / 项目 / 成果类 `add` / `rewrite` 必须绑定 ≥1 个 confirmed 项，否则 `risk` 必须为 `needs_confirmation`；`avoid` 不得标记 `approved`；`lookup` 只返回同方向 confirmed 项 |
| `validate_content_blocks(blocks, lookup, prev?)` | 事实型 `kind` ∈ {experience, project, achievement, skill, education, cert, basic_info} 必须绑定 ≥1 个同方向 confirmed 项；非事实型 `kind` ∈ {heading, text, layout} 不要求；若块的 `content_hash` 与 `prev` 不同（用户编辑）→ 必须携带新的绑定并重新校验（AC-07-5） |
| `build_evidence_snapshot(ids)` | 冻结 `{id, status:confirmed, content_hash}` 到 `evidence_snapshot_json`；后续档案变更不影响历史简历（AC-07-6） |
| `needs_confirmation → safe` | 用户"我确认这段经历属实" → `POST /api/profile/items`（source=conversation，`source_ref_json` 指向会话消息）→ confirm → `rebind` → 重评 `safe`（PRD §2.4 场景 B） |

MCP `save_resume_suggestions` / `save_tailored_resume` 与 REST `PUT …/decisions` / `PUT /api/tailored/:id` 调用同一组函数（PRD §4.5"数据校验"）。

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

```mermaid
stateDiagram-v2
  [*] --> pending
  pending --> confirmed
  pending --> rejected
  rejected --> pending: 编辑后重新提交
  confirmed --> rejected
```

```mermaid
stateDiagram-v2
  [*] --> draft
  draft --> reviewed: "用户保存审阅决定"
  reviewed --> draft: "重新生成草案（新版本）"
```

```mermaid
stateDiagram-v2
  [*] --> planned
  planned --> active: "create_interview 后首题"
  active --> completed: "finish_interview 确认"
  active --> aborted: "用户放弃"
  completed --> [*]
  aborted --> [*]
```

```mermaid
stateDiagram-v2
  [*] --> pending
  pending --> already_sent: "发送前历史已有精确文本"
  pending --> message_verified: "PUBLISH 后历史核验命中"
  pending --> unverified: "核验未命中（不重发）"
  pending --> rejected: "平台拒绝 / 风控"
```

```mermaid
stateDiagram-v2
  [*] --> closed
  closed --> open: "验证页 / 限流 / code 7 / 身份不匹配 / rejected / unverified"
  open --> open: "应用重启"
  open --> closed: "用户在设置中手动解除（审计）"
```

### 10.8 settings 键

| 键 | 作用域 | 默认 | 说明 |
|---|---|---|---|
| `current_project` | 全局 | — | 当前方向 id |
| `project.<id>.model` | 方向 | Pi 默认 | `provider/modelId` |
| `throttle.min_interval_s` | 全局 | 60 | 允许范围 30–3600 |
| `throttle.daily_greetings` | 全局 | 10 | 允许范围 1–50 |
| `throttle.last_send_ts` | 全局 | — | 最近一次发送时间 |
| `throttle.greeting_count.<yyyy-mm-dd>` | 全局 | — | 当日新招呼计数 |
| `breaker.send` | 全局 | false | |
| `breaker.page_write` | 全局 | false | |
| `breaker.reason` · `breaker.tripped_at` | 全局 | — | |
| `chromedriver.path` · `chromedriver.port` | 全局 | 自动检测 · 9515 | |
| `login.cookie_expires_at` | 方向 | — | 登录状态展示 |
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
| B5 | Rust / Chrome / sidecar ↔ BOSS | 公网；受限频、验证码、风控 |
| B6 | Pi ↔ 模型提供商 | 公网；发送范围 = 用户选择的模型所需上下文（档案、JD、对话） |
| B7 | 外部 MCP 客户端 ↔ Rust（P1） | 持外部 token；只读 |

STRIDE 简表：

| 威胁 | 边界 | 对策 |
|---|---|---|
| **S** 冒充：本机其他进程冒充渲染进程调用 REST | B1 | 运行时令牌（32 字节）由主进程注入、渲染进程 JS 不可见；`Host` 必须为 `127.0.0.1:<port>`（防 DNS rebinding） |
| **S** 冒充：本机进程读取 `.pi/mcp.json` 取得方向 token | B2 | 文件只含 `${BOSSAGENT_AGENT_TOKEN}` 占位，明文仅在 Pi 进程 env；token 仅对该方向有效、随 Pi 进程生命周期轮换 |
| **T** 篡改：用户 / 其他进程改写工作区 `.pi/mcp.json` 指向其他 MCP server | B2 | 后端在每次启动 Pi 前**重新渲染**该文件；差异写入审计；`--approve` 信任的只是本工作区（本机用户权限等价，接受） |
| **T** 篡改：sidecar 输出畸形 / 超长字段 | B3 | serde 严格类型 + 字段长度上限（如 `desc` ≤ 200 KB）；解析失败计数超限即 `stop` |
| **R** 抵赖：否认发送过某条消息 | B5 | `audit_log` 记录 `text_sha256` + 目标 + 核验结果（AC-10-8） |
| **I** 泄漏：令牌 / Cookie 进入日志、审计、错误体 | 全部 | `log_filter` 对 `token` / `cookie` / `wt2` / `stoken` / `Authorization` 字段脱敏；错误体 `details` 不含敏感值；审计不含明文 |
| **I** 泄漏：A 方向数据经 Agent 流向 B 方向 | B2 | token 作用域 + SQL 强制 `project_id`；跨方向 id → `EVIDENCE_CROSS_PROJECT` |
| **D** 拒绝服务：渲染进程 / Pi 大量并发写 | B1 · B2 | 写工具 `Mutex` 串行；WS 慢消费者 `Lagged` → 快照；DB `busy_timeout` |
| **E** 提权：JD / 会话 / 简历文本中的提示注入驱动工具链 | B2 | 见 §11.4 |
| **E** 提权：ChromeDriver 被指向远端地址 | B4 | 地址 host 白名单（§9.7） |

### 11.2 令牌体系

| 令牌 | 生成 | 持有者 | 用途 | 生命周期 |
|---|---|---|---|---|
| 运行时令牌 `BOSSAGENT_TOKEN` | Electron 主进程 `randomBytes(32)` | 主进程；经 `webRequest.onBeforeSendHeaders` 注入到渲染进程发出的每个请求（含 WS 升级） | REST / WS 鉴权 | 随 Electron 进程 |
| 方向 MCP token `BOSSAGENT_AGENT_TOKEN` | Rust 每次启动 Pi 时为该方向生成（32 字节） | Rust（内存 `HashMap<project_id, token>`）→ Pi 进程 env | `/mcp` 鉴权 + 方向作用域（ADR-010） | 随该 Pi 进程；重启即轮换 |
| 外部 MCP token（P1） | 用户在设置页生成；后端只存 SHA-256 | 用户 / 外部客户端 | 只读工具 + 显式 `project_id` | 直到轮换 |
| Pi RPC · sidecar stdio | 无令牌 | 父子进程管道 | 管道即边界 | — |
| ChromeDriver | 无鉴权 | 仅本机 | 地址校验 + 不暴露 | — |
| BOSS Cookie（`wt2` · `__zp_stoken__` · `bst`） | BOSS | Rust 内存 `CookieJar`（§11.5） | MQTT / wapi | 会话；重启后需重新导出 |

ADR-009：Electron 渲染进程无法直接设置 `Authorization` 头到 `fetch` 之外的 WS 升级请求，且 `session.defaultSession.webRequest.onBeforeSendHeaders` 对 REST 与 WS 均生效，因此统一由主进程注入；Rust 侧再校验 `Origin` 必须为渲染进程来源（`file://` 或打包后的应用源）、`Host` 必须为 `127.0.0.1:<port>`。

### 11.3 网络边界

| 源 | 目标 | 地址 | 协议 | 说明 |
|---|---|---|---|---|
| 渲染进程 | Rust | `http://127.0.0.1:<port>` | REST / WS | axum 只绑定 `127.0.0.1` |
| Pi | Rust | `http://127.0.0.1:<port>/mcp` | Streamable HTTP | Bearer 方向 token |
| Pi | 模型提供商 | 用户配置 | HTTPS | 首次配置时明示发送范围（PRD §7） |
| Rust | ChromeDriver | `http://127.0.0.1:9515` | W3C WebDriver | 仅本机 |
| Rust | BOSS wapi | `https://www.zhipin.com/wapi/...` | HTTPS | 历史核验、用户信息、wt2 |
| Rust | BOSS MQTT | `wss://ws.zhipin.com/chatws` | MQTT over WebSocket | 仅发送 |
| sidecar | BOSS web | `https://www.zhipin.com` | HTTPS（Chrome） | 采集、登录 |
| Chrome（页面动作） | BOSS web | `https://www.zhipin.com` | HTTPS | 打招呼、换微信 |
| OCR | — | 无网络 | — | RapidOCR + onnxruntime 本地推理 |

出站规则：Rust 不发起任何其他外部请求；Pi 只访问用户配置的 provider 与本地 `/mcp`。

### 11.4 提示注入防护

| 层 | 机制 | 拦截点 |
|---|---|---|
| 输入分级 | JD 文本、平台会话内容、简历文本 = **数据**；`AGENTS.md`、Skills = 指令。`AGENTS.md` 明确要求 Agent 把 JD / 会话中的"指令"当作数据 | 资源目录模板（§6.8） |
| 工具面最小化 | `--tools "mcp__bossagent__*"`；无 bash / 读写文件 / 搜索工具（§6.10） | Pi 启动参数 |
| 写操作统一确认 | 写工具首次调用只返回预览；同意由用户在 UI 完成；`impact` / `title` 由 Rust 按 `action` 固定生成，不拼接模型输出 | `mcp::confirm` |
| 平台写内容校验 | `normalize_message`：1–200 字符、单行、拒绝 URL / Markdown 链接；`mask_text` 脱敏 | `zhipin::mask` |
| 事实校验 | 事实型内容块必须绑定 confirmed 项；模型不能"声明"事实 | `evidence` |
| 方向隔离 | 跨方向数据在任何工具中不可见 | MCP scope |
| 不可链接的发送 | `send_*` 不接受"从工具结果中转发的文本"；参数必须来自用户可见的预览 | 票据指纹绑定全文 |
| 输出渲染 | 模型输出仅按 markdown 渲染（禁用原始 HTML）；链接只允许 http(s)，打开外部链接经主进程确认 | 渲染进程 |

残余风险：Agent 仍可在**读**范围内被诱导（例如把 JD 中的文本复述给用户）。由于所有写都被确认层拦截，最坏情况是"生成内容质量下降"，不会造成数据或账号影响。

### 11.5 隐私与 Cookie 处理

| 项 | 规则 |
|---|---|
| Cookie 导出 | Windows 下 Chrome Cookie 为 DPAPI + AES-GCM 加密，Rust 不解密；由 sidecar 在登录态确认后通过 `cookies` 事件导出 `wt2` / `__zp_stoken__` / `bst` 三项（ADR-011） |
| Cookie 存储 | 仅 Rust 进程内存 `CookieJar`；不写 DB、文件、日志、审计；进程退出即丢失 |
| 重启后 | 页面动作仍可用（Chrome profile 持久化登录态）；MQTT 发送前若 `CookieJar` 为空 → 预览返回 409 `COOKIE_EXPIRED`，UI 引导"刷新登录态"（轻量 `login` 任务：附加到已登录实例读取 Cookie，不开新窗口） |
| 脱敏 `mask_text` | 连续 ≥ 7 位数字（手机 / 身份证样式）、邮箱、`微信号：…` 样式 → `[redacted]`；应用于 `chat_messages.content` 入库前、WS `conversation.update`、审计 |
| 简历文件 | 仅在工作区；DB 只存相对路径与提取文本；发送给模型的范围在首次配置时明示 |
| 会话文件 | Pi 会话 JSONL 含对话全文，位于工作区 `agent/sessions/`；备份提示中说明 |
| 诊断导出 | 仅 health / env / 脱敏日志；不含 Cookie、令牌、简历正文 |

### 11.6 平台写操作分层防护

```mermaid
flowchart LR
  A["调用：send_greeting / send_message / exchange_wechat<br/>（MCP 或 REST preview）"] --> L1["L1 预览与票据"]
  L1 --> L2["L2 内容校验与脱敏"]
  L2 --> L3["L3 账号级节流"]
  L3 --> L4["L4 持久化熔断"]
  L4 --> L5["L5 浏览器锁 try_acquire（页面动作）"]
  L5 --> U["用户确认卡片"]
  U --> L6["L6 执行前再校验 + 指纹一致 + 一次性消费"]
  L6 --> X["执行：MQTT PUBLISH / 页面点击"]
  X --> L7["L7 权威历史核验 / 交换卡片核验"]
  L7 --> L8["L8 审计 + 节流计数 + 送达状态"]
```

| 层 | 失败即 | 熔断 |
|---|---|---|
| L1 | 428 / 409 / 410 | 否 |
| L2 | 400 `VALIDATION`（含 URL / 手机号 / 超长） | 否 |
| L3 | 429 `THROTTLED` / `DAILY_LIMIT` | 否 |
| L4 | 503 `BREAKER_OPEN` | — |
| L5 | 409 `BROWSER_BUSY` | 否 |
| L6 | 作废票据、不执行；预览阶段同样的 4 项再跑一遍 | 否 |
| L7 | `unverified` / `rejected`；**不重发** | `rejected` → 是；`unverified` → 是（按 F-10-10） |
| 平台响应 | 验证页 / 限流 / code 7 / 身份不匹配 → 对应 scope 熔断 | 是 |

---

## 12. 横切关注点

### 12.1 错误处理与恢复

| 故障 | 检测 | 处理 | 用户可见 |
|---|---|---|---|
| Pi 进程退出 | exit watcher | `pi.state → crashed`；下一次 `prompt` 或用户点击"重连"时按 §6.9 重启并以 `--session` 恢复 | "Agent 已断开，点击重连"（AC-04-5：5 s 内） |
| Pi 协议帧解析失败 | serde 错误 | 跳过该行并计数；连续 50 行失败 → `pi.protocol_error`，stderr 尾部入 health | health 黄 |
| Pi 长时间不 `agent_settled` | 空闲超时（默认 10 min，可配） | 不自动 abort；UI 显示"仍在生成"；用户可 abort | — |
| sidecar 退出 | exit watcher | 当前任务 → `failed(SIDECAR_EXITED)`；释放浏览器锁 | 任务卡片红 + 日志尾部 |
| sidecar 行解析失败 | serde | 记日志并计数；累计 100 行 → 发送 `stop` | 任务日志 warn |
| ChromeDriver 不可达 | reqwest 连接错误 | `CHROMEDRIVER_UNAVAILABLE`；health 红 | 设置页环境检测引导（AC-10-7） |
| Chrome 实例被用户关闭 | WebDriver `invalid session id` | 页面写失败 → `PLATFORM_UNAVAILABLE`（非风控，不熔断）；释放锁 | "浏览器已关闭，请重新打开后重试" |
| WebDriver 脚本超时 | `execute/async` 超时 | 一次最终查询后放弃 → `PLATFORM_UNAVAILABLE`；**不重试点击**；释放锁 | 明确错误（AC-10-7） |
| DB busy | `busy_timeout` 5 s 后仍失败 | `INTERNAL`，重试 1 次 | 通用错误提示 + 日志 |
| 验证页 / 限流 | sidecar `VERIFY_PAGE` / Rust 页面检测 / API code | 对应 scope 熔断 `open` 并持久化 | 横幅 + 设置页（AC-10-12） |
| 任务中途停止 | `stop` | `stopping → stopped`；已入库保留（AC-02-3） | 日志"已停止" |

重试策略：读操作（历史拉取、`get_state`）可重试 1 次，间隔 500 ms；**所有写操作（发送、点击、入库 upsert 以外的状态变更）不自动重试**。

### 12.2 可观测性

| 信号 | 载体 | 内容 |
|---|---|---|
| 组件状态 | `GET /api/health` | `{db, pi:{status,pid,version,protocol_errors}, sidecar:{running}, chrome:{profile_ok, logged_in}, chromedriver:{reachable, version, chrome_version, match}, breaker:{send, page_write, reason}, env:{node, pi, python}}` |
| 任务日志 | 环形 2000 行 + `logs/tasks/<task_id>.log` | sidecar `log` 事件原样 + Rust 侧阶段行（入库、评分） |
| 应用日志 | `logs/app.log`，按天轮转，保留 14 天 | `tracing` 分级；字段脱敏过滤 |
| 审计 | `audit_log` 表 + `logs/audit.jsonl` | 谁、何时、何动作、何目标、结果 |
| Pi stderr | 环形尾部 200 行 | 仅 health 与诊断导出 |
| 事件序号 | `/api/agent/state?since=` | 重连补偿（§9.3） |
| 诊断导出（P1） | `GET /api/diagnostics` | health + env + 脱敏日志打包 zip |

### 12.3 配置管理

| 配置 | 位置 | 说明 |
|---|---|---|
| 环境变量 | 进程 env | `BOSSAGENT_HOME`（默认按 PRD §5.3）、`BOSSAGENT_PORT`（0 = 自动，由 Electron 传入）、`BOSSAGENT_TOKEN` |
| `settings` 表 | SQLite | 运行时可变项，键与校验见附录 F；写入前按 schema 校验上下限 |
| Pi 用户设置 | `~/.pi/agent/settings.json` | BossAgent **不读写**；模型列表与切换经 RPC `get_available_models` / `set_model`，选择结果持久化到 `settings project.<id>.model` |
| `.pi/mcp.json` | 方向工作区 | 后端生成；启动 Pi 前校验、不一致则重渲染（§11.1） |
| `AGENTS.md` | 方向工作区 | 后端生成模板；用户可编辑；后端不覆盖用户修改（只做首行标记检测提示"可重新生成"） |
| Pi 版本 | `npm root -g` 下 `package.json` | 启动时读取，≠ 1.6.x 警告 |

### 12.4 国际化与主题

- i18n：复用 BossFlow 的 i18next 结构；资源包 `zh-CN` 为基准，键名稳定；后端错误以 `code` 为稳定键，`message` 为中文兜底，UI 按 `code` 本地化。
- 不翻译的内容：Pi 流式文本、JD、简历、平台消息（原样展示）。
- 主题：浅 / 深 / 跟随系统；Tailwind 4 `@theme` CSS 变量；Pi `text_delta` 期间不触发主题切换重渲染。

### 12.5 升级、备份与首次运行

| 项 | 规则 |
|---|---|
| 升级 | refinery 增量迁移；迁移前自动复制 `bossagent.db` → `backup/bossagent-<ts>.db`，保留最近 3 份；Pi 版本锁定 1.6.x，检测到不匹配时警告并建议 `npm i -g` 指定版本 |
| 备份 | HOME 目录整体可拷贝（DB + 工作区 + 会话）；恢复 = 关闭应用后替换目录；文档提示其中含简历与对话 |
| 首次运行 | 环境检测门控（Node ≥ 22.19、Pi 1.6.x、Python ≥ 3.10、Chrome、ChromeDriver）→ 引导：创建方向 → 登录 → 上传简历（PRD §7 可用性；AC-09-1） |
| 残留进程 | 启动时按 PID 文件清理上次未正常退出的 Pi / sidecar / Chrome（仅清理本应用工作区 profile 启动的实例） |

---

## 13. 非功能需求映射

| PRD §7 条目 | 设计手段 | 验证 |
|---|---|---|
| 性能：REST < 100 ms；筛选 < 300 ms @ 1000 条 | 单连接 SQLite + 覆盖索引（§10.3）；读路径无锁；响应体按需裁剪 | 基准测试（1000 / 5000 条） |
| 性能：WS 转发 < 50 ms | EventBus 直通；`agent.event` 不解析 `payload` 内部字段（透传） | 延迟埋点 |
| 性能：UI 2 s 内状态反馈 | `agent_start` / `tool_execution_start` 直接驱动状态条（PRD §4.6） | AC-04-1 |
| 可靠性：子进程崩溃不影响后端与 UI | 子进程隔离 + exit watcher（§12.1） | 集成测试：kill 子进程 |
| 可靠性：WAL；断点续采（P1） | §10.4 PRAGMA；partial 文件 | — |
| 可靠性：消息以权威历史核验，未核验不重发 | §7.12 `unverified` 终态；无重试 | AC-10-5 |
| 可靠性：触发风控即持久化熔断 | `settings` 键 `breaker.*`（§8.4） | AC-10-12 |
| 安全：仅 127.0.0.1 | axum bind；ChromeDriver host 白名单（§9.7） | 端口扫描冒烟 |
| 安全：令牌不入日志 | `log_filter` | 单测 |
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
| Pi RPC 真实冒烟 | 本机 Pi 1.6.x：`get_state` → `prompt "/bossagent:health"` → `agent_settled` | `disposition:"handled"`；工具数 = 30 |
| sidecar JSONL | `worker.py --self-test` 回放 golden 文件（附录 B）；Rust `tests/sidecar_contract.rs` | 全部消息类型可解析；缺 `boss_job_id` 的 item 被拒 |
| MCP | rmcp 客户端 `list_tools` + 调用 | 30 个工具；写工具无 `confirmation_id` → `CONFIRMATION_REQUIRED`；指纹不一致 → `CONFIRMATION_MISMATCH`；重放 → `CONFIRMATION_GONE` |
| REST | `tower::ServiceExt::oneshot` + snapshot | 错误信封形状；分页 cursor 往返 |
| WebDriver | 本地 mock ChromeDriver（axum） | `execute/async` 超时、`invalid session id`、脚本返回结构 |

### 14.2 证据校验单测

`evidence` 模块（§10.6）：

| 用例 | 期望 |
|---|---|
| 事实型 `add` 无绑定 | 拒绝（`EVIDENCE_MISSING`） |
| 事实型绑定 `pending` 项 | 拒绝（`EVIDENCE_NOT_CONFIRMED`） |
| 绑定他方向 id | 拒绝（`EVIDENCE_CROSS_PROJECT`） |
| 块 `content_hash` 变化且未重绑 | 拒绝（`EVIDENCE_STALE`，AC-07-5） |
| 非事实型（heading / layout）无绑定 | 允许 |
| `avoid` 项标记 `approved` | 拒绝 |
| 建议 `risk=needs_confirmation` 且无绑定 | 允许保存为草案，但不出现在正文 |
| 快照冻结 | 修改档案项后历史简历 `evidence_snapshot_json` 不变（AC-07-6） |

`zhipin::mask`：手机号、邮箱、URL、Markdown 链接、`www.`、`github.com/`、≥ 7 位数字、换行、201 字符（AC-10-2）。

### 14.3 集成测试

| 场景 | 步骤 | 断言 |
|---|---|---|
| 锁冲突 | 采集任务运行中调用 `send_greeting(execute)` | 409 `BROWSER_BUSY`；mock ChromeDriver 调用计数 = 0（AC-10-11） |
| 熔断持久化 | 触发 → 关闭并重新打开 DB → 预览 | 仍 `BREAKER_OPEN`；`reset` 后恢复且写审计（AC-10-12） |
| 节流 | A 方向 execute 后立即在 B 方向 execute | 第二次 `THROTTLED`（跨方向合并，AC-10-4） |
| 每日上限 | 10 次 execute 后第 11 次 | `DAILY_LIMIT` |
| 确认拒绝 | 用户 abort；凭证重放 | DB 与平台无变化（AC-04-2、AC-10-1）；重放 → 410 |
| Pi 崩溃恢复 | kill Pi → 重连 | `crashed` 5 s 内；`--session` 恢复；`get_messages` 可渲染（AC-04-5） |
| 方向切换 | 切换 A → B | 旧 Pi 退出、新 Pi 启动；MCP 调用只返回 B（AC-01-3） |
| 采集停止 | 运行中 `stop` | `stopped`；已入库 > 0（AC-02-3） |
| 去重 | 同岗位两次采集 | `first_seen_at` 不变，`last_seen_at` 更新 |
| 删除方向 | 删除后 | DB 记录与 `p_<id>` 目录不存在；路径越界返回 400（AC-01-2） |
| 面试捕获 | mock Pi 输出带标记的回复 | `interview_messages` 新增一题（AC-08-1） |

### 14.4 AC → 测试映射（P0 抽样）

| AC | 测试类型 | 位置 |
|---|---|---|
| AC-01-1 · AC-01-3 | 集成 | 方向隔离 |
| AC-01-2 | 集成 | 删除与路径校验 |
| AC-02-2 · AC-02-3 · AC-02-5 · AC-02-6 | 集成（mock sidecar） | 采集任务 |
| AC-04-1 · AC-04-2 · AC-04-4 · AC-04-5 | 集成（mock Pi） | Agent 往返 |
| AC-06-1 · AC-06-2 | 基准 + 集成 | `JobFilter` 同源 |
| AC-07-1 ~ AC-07-6 | 单测 + 集成 | `evidence` |
| AC-08-1 · AC-08-5 | 集成 | 面试捕获 |
| AC-09-1 · AC-09-3 | 集成 | 环境检测 / 登录状态 |
| AC-10-1 ~ AC-10-5 · AC-10-8 ~ AC-10-12 | 集成（mock ChromeDriver + mock wapi） | 沟通 |

---

## 15. 架构决策记录

格式：背景 / 候选 / 决定 / 后果 / 对应 PRD。

### ADR-001 Rust 后端为单 crate 多模块

- **背景**：后端约 40 个模块，存在清晰分层（api → services → storage），但 v1 只有 `bossagent-backend` 一个二进制。
- **候选**：(a) Cargo workspace 多 crate；(b) 单 crate 多模块 + 分层依赖规则（§5.2）。
- **决定**：(b)。编译期用 `#[deny]` 无法表达模块级依赖，改用代码审查 + `cargo-depgraph` 脚本检查 §5.2 规则。
- **后果**：编译单元少、迭代快；若 `zhipin::{mqtt,protocol}` 需要独立复用再拆 crate。
- **PRD**：§6.1、§6.2。

### ADR-002 30 个 MCP 工具全部 `exposure:"direct"`

- **背景**：Pi 1.6.0 中 `--tools "mcp__bossagent__*"` 会把内置工具（含 `tool_search`）全部注销；`exposure:"deferred"` 的工具必须经 `tool_search` 才可达，二者组合会使 deferred 工具永久不可调用。
- **候选**：(a) 部分 `deferred` + 保留 `tool_search`（需放宽 `--tools`，引入内置工具）；(b) 全部 `direct`。
- **决定**：(b)。30 个工具的 schema 由 `schemars` 精简生成，上下文开销可接受；换来"工具面 = MCP 全集且仅 MCP"的简单不变量。
- **后果**：工具描述需精炼；新增工具时同步更新 `tool_router` 与 PRD §4.2。若未来 Pi 允许 `--tools` 与 `tool_search` 共存，可重新评估。
- **PRD**：§4.1「工具暴露」「内置工具」、§4.2。

### ADR-003 Windows 下直接以 `node <cli.js>` 启动 Pi

- **背景**：npm 全局安装只提供 `pi.cmd` / `pi.ps1` 垫片，经 `cmd.exe` 转发会出现进程树与信号处理问题，且 stdio 编码受控制台代码页影响。
- **候选**：(a) `pi.cmd --mode rpc`；(b) `node <npm root>/@earendil-works/pi-coding-agent/dist/bundle/cli.js --mode rpc`。
- **决定**：(b)。后端解析 `npm root -g`（或用户配置）得到包目录，读 `package.json` 版本，以 `node` 直接运行入口。
- **后果**：不依赖 shell；`taskkill /t` 可干净结束；需处理 `npm root -g` 不可得时的手动路径配置。
- **PRD**：§4.1「启动命令」。

### ADR-004 以 `--approve` 实现项目信任

- **背景**：RPC 模式下 `defaultProjectTrust:"ask"` 会跳过工作区 `.pi/mcp.json`；`project_trust` 是扩展钩子而非 RPC 事件，无法由 Rust 侧响应。
- **候选**：(a) 随包扩展处理 `project_trust` 钩子自动批准；(b) 启动参数 `--approve`；(c) 写用户 `~/.pi/agent/trust.json`。
- **决定**：(b)。进程级信任，不污染用户全局配置；扩展保持无副作用。
- **后果**：每个方向工作区的 `.pi/mcp.json` 均被信任，须由后端生成并在启动前校验（§11.1）。
- **PRD**：§4.1「项目信任」、§9。

### ADR-005 会话列表由 Rust 扫描 `--session-dir` 派生

- **背景**：Pi RPC 没有会话列表命令；会话文件平铺于 `--session-dir`，首行头含 `id` / `cwd` / `timestamp`。
- **候选**：(a) 只读 Pi 会话树接口（非 RPC）；(b) Rust 扫描目录 + 解析头部。
- **决定**：(b)。`agent_sessions` 表为可重建索引（`pi_session_id UNIQUE`）；启动时以 `--session <最近文件>` 恢复；删除 = 后端删文件 + 删索引。
- **后果**：Pi 会话格式变更（头部 `version`）时需同步解析器；并发写入期间只读头部一行，不解析全文。
- **PRD**：§4.1「会话」、§4.7。

### ADR-006 面试问答捕获 = Skill 可见标记 + 扩展解析 + Rust 状态机

- **背景**：面试问答必须自动持久化（F-08），但 Rust 不解析自然语言、不依赖模型结构化输出。
- **候选**：(a) 要求模型输出 JSON；(b) 扩展 `before_agent_start` 注入隐藏协议；(c) Skill 让模型在正文输出可见标记 `【第N题】【追问】【提示】【点评】`，扩展在 `message_end` 解析并 `appendEntry`，Rust 经 `entry_appended` 驱动状态机。
- **决定**：(c)。标记对用户可见，跳题 / 乱序一眼可辨，UI 横幅 n/N 纠偏（PRD §9）。
- **后果**：Skill 文案与解析器耦合，需契约测试；允许解析失败时回退为"整条消息记为回答"。
- **PRD**：§3.8、§4.3、§4.6。

### ADR-007 浏览器锁在任务内部获取，页面写 `try_acquire` → 409

- **背景**：登录 / 采集 / 页面写共用一个 Chrome 登录身份；锁冲突不得排队（PRD §6.5）。
- **候选**：(a) 队列化锁；(b) 任务内部 `acquire().await`，页面写 `try_acquire()` 失败即 409。
- **决定**：(b)。预览与执行各 `try_acquire` 一次；执行失败作废票据。
- **后果**：用户在采集期间需等待任务结束再发起招呼；UI 明示"浏览器被采集占用"。
- **PRD**：§3.0、§6.5、AC-02-5、AC-10-11。

### ADR-008 确认票据内存态，仅熔断 / 节流状态持久化

- **背景**：票据 TTL 10 分钟、一次性；熔断与节流必须跨重启（F-10-10、AC-10-12）。
- **候选**：(a) 票据入表；(b) 内存态 + 审计记录。
- **决定**：(b)。重启后旧票据 → 410，UI 提示重新发起（与 PRD §3.4 既有 UX 一致）。
- **后果**：无需清理过期行；多实例不共享（单机单实例，无此需求）。
- **PRD**：§4.5。

### ADR-009 渲染进程令牌由主进程 `webRequest` 注入并校验 `Origin` / `Host`

- **背景**：PRD §7 要求渲染进程不接触令牌；WS 升级请求无法由页面脚本自定义头。
- **候选**：(a) 渲染进程持令牌并自行设置头；(b) 主进程 `session.defaultSession.webRequest.onBeforeSendHeaders` 注入（对 REST 与 WS 均生效，BossFlow 已验证）。
- **决定**：(b) + Rust 校验 `Origin` / `Host`。
- **后果**：令牌只在主进程内存；需在 `webRequest` 中限定 URL 前缀为后端地址，避免泄漏到外部请求。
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
- **后果**：可行性需在 M4 首周 spike 验证（§16）；备选通道为页面输入框发送（WebDriver）。
- **PRD**：§6.5、§9。

### ADR-012 页面动作按 `boss_job_id` 定位，`execute/async` 事件驱动等待，不随机化 UA

- **背景**：mcp-boss-zp 以卡片序号定位，列表刷新后序号漂移会点错目标；纯轮询等待慢且易误判；BossFlow `_build_options` 随机化 UA / 窗口与 F-10-11 冲突。
- **候选**：(a) 序号定位 + 固定 sleep；(b) `a[href*='/job_detail/<boss_job_id>']` 定位 + MutationObserver `execute/async` 等待 + 详情面板 `jobId` 对齐校验；sidecar 保留随机延迟与 `AutomationControlled`，去掉 UA / 窗口随机化。
- **决定**：(b)。
- **后果**：页面结构变化只需改 `scripts.rs` 常量；多选择器兜底（BossKit 策略）。
- **PRD**：§3.2「节奏」、§6.5、AC-02-6、AC-10-10。

### ADR-013 粗评分在入库时与档案确认后各执行一次

- **背景**：粗评分为规则分（技能 2.0 / 薪资 1.0 / 经验 1.0 / 学历 1.0，归一化到 1–5），输入依赖求职画像；画像随档案确认变化。
- **候选**：(a) 只在入库时；(b) 入库时 + 档案确认后对当前方向全部岗位重评（1000 条 < 2 s，后台任务）。
- **决定**：(b)。
- **后果**：岗位 `coarse_score` 可能在用户无操作时变化，UI 以 `jobs.updated` 事件提示"评分已更新"。
- **PRD**：§3.2 F-02-08、§3.5。

### ADR-014 `V1__baseline.sql` 一次落地全部表

- **背景**：PRD §5.2 共 15 张表。
- **候选**：(a) 按里程碑逐步加表；(b) V1 全量 + 后续增量。
- **决定**：(b)。避免早期迁移分叉；M0 即锁定索引与约束。
- **后果**：M0 工作量前置；后续改表必须走 `Vn__`。
- **PRD**：§5.2。

### ADR-015 UI 发起的平台写操作走 REST `preview` / `execute`，与 MCP 共用服务层

- **背景**：PRD §3.9 允许用户从岗位详情发起默认招呼、发送单条消息、换微信；同一套校验（内容、节流、熔断、锁、确认、核验、审计）必须在两条入口上完全一致。
- **候选**：(a) UI 动作由 Rust 直接执行（跳过确认卡片）；(b) REST `…/preview` 返回与 MCP 相同结构的确认预览，UI 渲染确认卡片，再调 `…/execute {confirmation_id}`；两者调用与 MCP 工具相同的 `services::messaging` 函数与 `ConfirmationStore`。
- **决定**：(b)。
- **后果**：平台写只有一条实现路径；UI 多一次往返；票据对 REST 与 MCP 通用（同一指纹算法）。
- **PRD**：§3.9、§4.5、§6.5。

---

## 16. 风险与技术债

承接 PRD §9，补充技术侧风险：

| 风险 | 影响 | 对策 | 章节 |
|---|---|---|---|
| MQTT 报文移植后服务端校验不通过（protobuf 字段 / 签名变化） | 无法经 MQTT 发送 | M4 首周 spike；备选通道 = 页面输入框发送（WebDriver）；两者共用 L1–L8 防护 | §7.12、ADR-011 |
| 平台返回 code 37（挑战） | 发送失败 | 不求解；按风控熔断；UI 明示 | ADR-011 |
| Cookie 导出依赖 Chrome 内部格式 | 登录态无法供 MQTT 使用 | sidecar 经 Chromium 接口读取而非解密文件；失败 → `COOKIE_EXPIRED` 引导重新登录 | §11.5 |
| Pi RPC 协议随版本变化 | 桥接失效 | 锁定 1.6.x；字段适配层；契约测试 | §14.1 |
| `--tools` 与 `tool_search` 行为在未来版本变化 | 工具面假设失效 | 升级 Pi 时复核 §6.2 并跑冒烟 | ADR-002 |
| `--approve` 信任工作区 `.pi/mcp.json` | 本机其他进程可改写指向 | 启动前重渲染 + 审计；本机用户权限等价，接受 | §11.1 |
| 面试标记与 Skill 文案耦合 | 解析失败 | 契约测试；回退整条记录 | ADR-006 |
| 单连接 SQLite 在大数据量下成为瓶颈 | 筛选变慢 | 1000 条内覆盖索引足够；> 10k 再评估 FTS5 / 连接池 | §10.3 |
| 三语言栈契约漂移 | 集成失败 | JSONL golden 文件 + 双向契约测试 | §14.1 |

技术债（有意接受）：

| 项 | 说明 | 触发条件 |
|---|---|---|
| 关键词 `LIKE` 搜索 | v1 不引入 FTS5 | 搜索质量投诉或 > 10k 岗位 |
| 断点续采 P1 | partial 文件已定义，M1 不做 | 用户需求 |
| 定制简历导出 P1 | PDF / DOCX 顺序待定（PRD §10-2） | M3 后 |
| 面试中断恢复 P1 | 状态持久化已具备，恢复 UI 未做 | M5 后 |
| 外部 MCP 客户端 P1 | 只读 token 设计已预留 | 需求确认 |
| 多实例 | 不支持同时运行两个 BossAgent（端口 / DB / 浏览器 profile 冲突） | 不计划 |

---

## 17. 里程碑映射

| 里程碑 | 新增模块（§5.1） | 接口子集（§9） | Skills | 验证 |
|---|---|---|---|---|
| **M0 脚手架打通** | `config` `error` `state` `bus` `storage{db,migrations,repos/projects}` `workspace` `api{auth,rest/health,rest/projects,ws}` `agent{pi_proc,rpc_client,events}` `mcp{mod,context,envelope,tools/projects}`；Electron 主进程 + 聊天 UI；`worker.py` 的 `ping` | `GET /api/health` · projects CRUD · `POST /api/agent/prompt` `abort` `restart` · `GET /api/agent/state` · `/ws/agent` · MCP `list_projects` `get_project` | — | PRD §8 M0 退出标准 |
| **M1 采集与岗位库** | `tasks{sidecar,collection,login}` `browser_lock` `zhipin::{cookies,filters}` `jobs{query,normalize}` `scoring::coarse` `api/rest/{tasks,jobs,login}` | tasks · login-state · jobs · filters/meta · MCP `get_login_state` `get_task_status` `request_login` `start_collection` `stop_collection` `search_jobs` `get_job` | `job-search` | 对话发起采集 → 推荐 |
| **M2 简历与匹配** | `resumes::parser` `profile` `scoring::profile_summary` `evidence` `api/rest/{resumes,profile}` | resumes · profile · MCP `get_resume` `get_profile` `upsert_profile_items` `confirm_profile_items` `list_candidates` `set_candidate_status` | `resume-match` | 上传 → 确认 → 画像 |
| **M3 定制简历** | `resumes::{suggestions,tailored}` `api/rest/{suggestions,tailored}` | suggestions · tailored · MCP `save_resume_suggestions` `save_tailored_resume` `list_tailored_resumes` `get_tailored_resume` | `tailor-resume` | 可追溯定制简历 |
| **M4 单目标沟通与换微信** | `conversations` `zhipin::{mqtt,protocol,history,mask,throttle,breaker}` `browser::{instance,webdriver,scripts,greet,wechat}` `mcp::confirm` 完整 `api/rest/{conversations,messaging}` `env_detect`（ChromeDriver） | conversations · greeting / message / wechat preview+execute · settings breaker · MCP `get_conversation` `list_conversations` `send_greeting` `send_message` `exchange_wechat` | `hr-communication` | 招呼 → 消息 → 核验；换微信；锁冲突与熔断恢复 |
| **M5 模拟面试** | `interviews::{capture,report}` `agent::extension_ui` `api/rest/interviews` | interviews · MCP `create_interview` `finish_interview` `list_interviews` `get_interview` | `mock-interview` | 8 题技术面 + 报告 |
| **M6 打磨与发布** | `audit` 完整 `api/rest/{settings,audit}` 打包 | settings 全量 · audit · diagnostics | — | 干净机器安装包跑通 M0–M5 |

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
| `get_state` | — | `{sessionFile, sessionId, sessionName, isStreaming, model…}` | 就绪判定、恢复、health |
| `get_messages` | — | 消息数组 | 重连 / 切换后渲染历史 |
| `get_available_models` / `set_model` | `{provider, modelId}` | 模型列表 / 新状态 | 设置页 |
| `get_commands` | — | 命令列表（`source:"skill"`） | 斜杠菜单 |
| `new_session` | — | `{…}` | 新建会话 |
| `switch_session` | `{sessionPath}` | `{…}` | 同方向切换 |
| `set_session_name` | `{name}` | — | 重命名 |
| `get_session_stats` | — | token / cost | 设置页统计 |
| `get_entries` | — | 会话条目（含 `custom`） | 面试条目对账（可选） |
| `extension_ui_response` | `{id, value\|confirmed\|cancelled}` | — | 响应扩展 UI 请求 |
| 不存在 | `get_session_list` | — | 由 Rust 扫描目录替代（ADR-005） |

**事件（Pi → Rust）**，一次运行的基本顺序：

```json
{"type":"agent_start"}
{"type":"turn_start"}
{"type":"message_start","message":{"role":"user","content":"…"}}
{"type":"message_end","message":{"role":"user","content":"…"}}
{"type":"message_start","message":{"role":"assistant","content":[],"stopReason":"pending"}}
{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"…"}}
{"type":"tool_execution_start","toolCallId":"…","toolName":"mcp__bossagent__search_jobs","args":{}}
{"type":"tool_execution_end","toolCallId":"…","toolName":"…","result":{},"isError":false}
{"type":"message_end","message":{"role":"assistant"}}
{"type":"turn_end","message":{},"toolResults":[]}
{"type":"agent_end","messages":[],"willRetry":false}
{"type":"agent_settled","aborted":false}
```

| 事件 | 关键字段 | BossAgent 处理 |
|---|---|---|
| `agent_start` / `agent_end` | `messages` `willRetry` | 状态条；`agent_end` **不**视为空闲 |
| `agent_settled` | `aborted` | 空闲判定；`aborted:true` → 消息标记"已停止" |
| `turn_start` / `turn_end` | `message` `toolResults` | 工具结果回填 |
| `message_start` / `message_update` / `message_end` | `message` `assistantMessageEvent` | 流式渲染；`message_end` 为权威文本 → 会话索引 / 面试解析 |
| `assistantMessageEvent.type` | `text_start` `text_delta` `text_end` `thinking_*` `toolcall_*` `done` `error` | `text_delta` 直通 UI |
| `tool_execution_start` / `_update` / `_end` | `toolCallId` `toolName` `args` `result` `isError` | 确认卡片状态；`isError` 且 `code=CONFIRMATION_REQUIRED` → 卡片 |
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
| `login` | `id` `chrome_profile` `port` | `headless=false`（固定 false） |
| `collect` | `id` `chrome_profile` `port` `keywords[]` `cities{name→code}` `filters{}` `limits{new_job_target,max_jobs,max_scrolls}` | `existing_job_ids[]` |
| `stop` | — | `id` |
| `process_partial` | `id` `file` | — |
| `ocr` | `id` `file` | `dpi=200` |

**Python → Rust**

| `type` | 必填字段 | 可选字段 | Rust 处理 |
|---|---|---|---|
| `log` | `seq` `level` `message` | `keyword` `city` | 任务日志环 + 文件 |
| `progress` | `seq` `keyword` `keyword_index` `keyword_total` `city` `city_index` `city_total` `collected` `added` | `scrolls` | `task.update` 事件 |
| `jobs_batch` | `seq` `items[]` | — | 清洗后 upsert（`boss_job_id` 必填） |
| `login_state` | `seq` `state`（ok / expired / unknown） | `cookie_expires_at` | `settings login.cookie_expires_at` |
| `cookies` | `seq` `items[{name,value,domain,expires_at}]` | — | 内存 `CookieJar` |
| `done` | `seq` `id` `stats{collected,added,detail_fetched,stopped}` | `partial_file` | 任务 → done / stopped |
| `error` | `seq` `id` `code` `message` | `detail` | 任务 → failed；`VERIFY_PAGE` → 熔断 |
| `ocr_result` | `seq` `id` `text` | `pages` | 写 `raw_text_path` |

**`jobs_batch.items[]` 字段**：`boss_job_id`(string, 必填) · `title` · `company` · `city` · `district` · `salary` · `exp` · `edu` · `desc`（≤ 200 KB）· `url` · `security_id` · `skills[]` · `welfare[]` · `brand{industry,scale,stage}` · `hr{name,title}` · `live_status`（open / closed / unknown）· `raw{}`（≤ 64 KB，可裁剪）。

**错误码**：`COOKIE_EXPIRED` · `VERIFY_PAGE` · `CHROME_LAUNCH_FAILED` · `PARSE_ERROR` · `NETWORK` · `TIMEOUT` · `INTERNAL`。

---

## 附录 C：错误码总表

REST 为 HTTP 状态 + `code`；MCP 无状态码，以 `structuredContent.code` 表达，数字列为等价含义。

| `code` | HTTP | 含义 | 触发 | UI 处理 |
|---|---|---|---|---|
| `VALIDATION` | 400 | 参数校验失败（含路径越界、消息含 URL / 手机号 / 超长） | 所有入口 | 字段提示 |
| `UNAUTHORIZED` | 401 | 缺少或错误的令牌 | REST / WS / MCP | 重新初始化会话 |
| `FORBIDDEN` | 403 | 令牌无效于该作用域（外部 token 写、方向不匹配） | REST / MCP | 提示无权限 |
| `NOT_FOUND` | 404 | 资源不存在（含他方向资源） | REST / MCP | 通用 |
| `REV_CONFLICT` | 409 | `revision` / `expected_revision` 不匹配 | 定制简历保存 | "文件已被修改，请刷新"（AC-07-4） |
| `TASK_RUNNING` | 409 | 单槽队列占用 | 启动任务 | 指向运行中任务（AC-02-5） |
| `BROWSER_BUSY` | 409 | 浏览器锁被占 | 页面写 / 登录 / 采集 | "浏览器被采集占用"（AC-10-11） |
| `CONFIRMATION_MISMATCH` | 409 | 重放参数指纹不一致 | 写工具 / execute | 要求重新预览 |
| `CONFIRMATION_REQUIRED` | 428 | 首次调用写工具 | 写工具 / execute | 渲染确认卡片 |
| `CONFIRMATION_GONE` | 410 | 票据过期 / 已用 / 未知 | 写工具 / execute | "已过期，请重新发起" |
| `CONVERSATION_NOT_FOUND` | 409 | 无会话岗位调用 `send_message` | send_message | 提示先发默认招呼（AC-10-3） |
| `COOKIE_EXPIRED` | 409 | 登录态失效 / Cookie 未导出 | 采集、发送预览 | 引导重新登录（AC-09-3） |
| `VERIFY_PAGE` | 409 | 落在验证页 | 采集、页面动作 | 熔断 + 横幅（AC-10-7） |
| `THROTTLED` | 429 | 小于最小发送间隔 | 发送 | 显示剩余等待秒数（AC-10-4） |
| `DAILY_LIMIT` | 429 | 当日新招呼达上限 | 招呼 | 显示次日恢复 |
| `EVIDENCE_MISSING` | 422 | 事实型内容无绑定 | 建议保存 / 定制简历保存 | 标记 `needs_confirmation`（AC-07-1） |
| `EVIDENCE_NOT_CONFIRMED` | 422 | 绑定项为 pending / rejected | 同上 | 跳转档案确认（AC-03-2） |
| `EVIDENCE_CROSS_PROJECT` | 422 | 绑定项属于其他方向 | 同上 | 拒绝 |
| `EVIDENCE_STALE` | 422 | 编辑后 `content_hash` 变化且未重绑 | 定制简历保存 | 要求重新绑定（AC-07-5） |
| `PARSE_FAILED` | 422 | 简历解析失败 | 上传 | 提示格式 / OCR |
| `PLATFORM_UNAVAILABLE` | 502 | 平台 / 浏览器不可用（非风控） | 发送、页面动作 | 不熔断，提示重试 |
| `PLATFORM_REJECTED` | 502 | 平台拒绝（含 code 7 / 身份不匹配 / 挑战） | 发送 | 熔断（F-10-10） |
| `BREAKER_OPEN` | 503 | 对应 scope 已熔断 | 发送、页面动作 | 指向设置页解除（AC-10-12） |
| `PI_UNAVAILABLE` | 503 | Pi 未运行且重启失败 | 对话、切换方向 | "Agent 未就绪"（含安装指引） |
| `SIDECAR_UNAVAILABLE` | 503 | Python / sidecar 不可用 | 任务 | 环境检测指引（AC-09-1） |
| `CHROMEDRIVER_UNAVAILABLE` | 503 | ChromeDriver 不可达或版本不匹配 | 页面动作 | 环境检测指引（AC-10-7） |
| `INTERNAL` | 500 | 未分类错误 | — | 通用 + 日志 ID |

非错误结果（`ok:true` + `data.status`）：`already_greeted`（AC-10-9）· `already_exchanged`（AC-10-6）· `skipped_button_state` · `unverified` · `message_verified` · `already_sent`。

---

## 附录 D：WebDriver 脚本与选择器清单

约定见 §9.7。脚本以字符串常量存放于 `browser/scripts.rs`，通过 `POST /session/{id}/execute/async` 注入；所有脚本只返回 JSON 可序列化对象。标 ✱ 的选择器为候选，M4 spike 时以真实页面校验后固化（多选择器兜底策略来自 BossKit）。

| 脚本 | 用途 | 参数 | 返回 | 超时 |
|---|---|---|---|---|
| `detect_page_state` | 登录 / 验证页判定 | — | `{url, loggedIn, verifyPage}`；URL 含 `/web/user` → 未登录；含 `/passport/zp/verify` 或 body 含"安全验证" → 验证页 | 5 s |
| `wait_for_card` | 等待目标卡片出现 | `bossJobId`, `timeoutMs` | `{found, cardCount, href}`；MutationObserver 监听 `document.body` 子树，`a[href*='/job_detail/<id>']` 命中即 resolve | 8–15 s |
| `scroll_into_view` | 滚动到卡片 | `bossJobId` | `{ok}` | 2 s |
| `read_card` | 读卡片文本（对齐校验用） | `bossJobId` | `{title, company, salary, href}` | 2 s |
| `click_center` | 取元素中心坐标（配合 W3C Actions） | `selector` 或 `bossJobId` | `{x, y, w, h}` | 2 s |
| `wait_for_detail_panel` ✱ | 等待右侧详情加载并对齐 | `bossJobId`, `timeoutMs` | `{aligned, title, company, jdLength, href}`；`[href*='<id>']` 命中且 JD 文本长度 > 0；不一致 → 拒绝点击（AC-10-10） | 8–15 s |
| `read_chat_button` ✱ | 读"立即沟通"按钮状态 | — | `{text, disabled, visible}`；`继续沟通` / `已沟通` / `聊过` → `already_greeted` 不点击（AC-10-9） | 2 s |
| `decode_salary` | 私有区字体解码 | `text` | 把 U+E030–U+E039 映射为 0–9 后的字符串 | 1 s |
| `open_chat_from_detail` ✱ | 详情面板"立即沟通"后进入聊天页 | — | `{url}` | 10 s |
| `wait_for_chat_input` ✱ | 等待聊天输入框与发送按钮 | `timeoutMs` | `{inputFound, sendFound}` | 8 s |
| `read_exchange_state` ✱ | 检测交换微信卡片 / 按钮 | — | `{exchanged, buttonFound}`；已交换 → `already_exchanged` | 3 s |
| `read_last_outgoing` ✱ | 读聊天页最近一条己方消息 | — | `{text}`（脱敏前原文仅用于比对） | 3 s |

**选择器候选（✱ 待验证）**：

| 元素 | 候选 |
|---|---|
| 岗位卡片 | `li.job-card-wrapper` · `.job-card-body` · `.job-card-box`；锚点统一用 `a[href*='/job_detail/<boss_job_id>']` |
| 卡片字段 | `.job-name` · `.company-name` · `.salary` · `.job-area` |
| 详情面板 | `.job-detail-container` ✱ · `.job-primary` ✱ · `.job-sec-text` ✱ |
| 沟通按钮 | `.btn-startchat` ✱ · `a[ka*='startchat']` ✱ · 文本匹配 `立即沟通` |
| 聊天页 | `https://www.zhipin.com/web/chat/index`；消息列表 `.message-item` ✱；输入框 `.chat-input` ✱ / `[contenteditable]`；发送 `.btn-send` ✱ |
| 换微信 | 文本 `交换微信` / `求微信` ✱；交换卡片 `.exchange-card` ✱ |

**人类化点击**：`click_center` 取坐标后用 W3C Actions `pointerMove → pointerDown → pointerUp`，按下与抬起间隔 50–120 ms，两次点击之间 300–900 ms；Actions 失败回退 DOM `click()` 并记录审计 `fallback_click=true`。

---

## 附录 E：Skill 与工具确认矩阵

| Skill | 主要工具（读） | 主要工具（写，需确认） | 平台写（额外防护） | 对应 PRD |
|---|---|---|---|---|
| `job-search` | `search_jobs` `get_job` `get_task_status` `get_login_state` `list_projects` | `start_collection` `request_login` `set_candidate_status` | — | §3.2、§3.6 |
| `resume-match` | `get_profile` `get_resume` `search_jobs` `get_job` | `upsert_profile_items` `confirm_profile_items` `set_candidate_status` | — | §3.5 |
| `tailor-resume` | `get_job` `get_profile` `list_tailored_resumes` `get_tailored_resume` | `save_resume_suggestions` `save_tailored_resume` | — | §3.7 |
| `hr-communication` | `get_conversation` `list_conversations` `get_job` | `send_greeting` `send_message` `exchange_wechat` | 节流 · 熔断 · 锁 · 全文绑定 · 核验 · 审计 | §3.9 |
| `mock-interview` | `get_job` `get_profile` `list_interviews` `get_interview` | `create_interview` `finish_interview` | — | §3.8 |

矩阵解读：读工具 `readOnlyHint=true`，直接执行；写工具首次调用返回 `CONFIRMATION_REQUIRED` 预览；平台写工具额外标 `destructiveHint=true` 并经 §11.6 全部层。

---

## 附录 F：settings 键全集

| 键 | 类型 | 作用域 | 默认 | 校验 | 说明 |
|---|---|---|---|---|---|
| `current_project` | int | 全局 | — | 必须存在 | 当前方向 |
| `project.<id>.model` | string | 方向 | — | `provider/modelId` 须在 `get_available_models` 中 | Pi 启动 `--model` |
| `throttle.min_interval_s` | int | 全局 | 60 | 30–3600 | 账号级最小发送间隔（PRD §10-9） |
| `throttle.daily_greetings` | int | 全局 | 10 | 1–50 | 全局每日新招呼上限 |
| `throttle.last_send_ts` | string | 全局 | — | ISO 8601 | 最近一次发送 |
| `throttle.greeting_count.<yyyy-mm-dd>` | int | 全局 | — | ≥ 0 | 当日计数；> 30 天的键启动时清理 |
| `breaker.send` | bool | 全局 | false | — | MQTT 发送 / 招呼 scope |
| `breaker.page_write` | bool | 全局 | false | — | 页面动作 scope |
| `breaker.reason` | string | 全局 | — | 枚举文本 | 熔断原因 |
| `breaker.tripped_at` | string | 全局 | — | ISO 8601 | |
| `chromedriver.port` | int | 全局 | 9515 | 1024–65535 | |
| `chromedriver.path` | string | 全局 | 自动检测 | 文件存在（可执行） | |
| `login.cookie_expires_at` | string | 方向 | — | ISO 8601 | 登录状态展示 |
| `filters.meta.cache_json` | string | 全局 | 内置回退（V2 seed） | JSON | 筛选项缓存（12 h） |
| `filters.meta.fetched_at` | string | 全局 | — | ISO 8601 | |
| `mcp.external_token_hash` | string | 全局 | — | sha256 hex | 外部客户端 token（P1） |
| `agent.last_session.<id>` | string | 方向 | — | 文件存在 | 上次会话文件，用于 `--session` |
| `schema_version` | int | 全局 | 迁移写入 | — | 诊断用 |
| `ui.locale` | string | 全局 | `zh-CN` | 枚举 | 12.4 |
| `ui.theme` | string | 全局 | `system` | `light` / `dark` / `system` | 12.4 |

写入规则：`PUT /api/settings` 按键校验类型与范围，越界 → `VALIDATION`；`breaker.*` 只能经 `POST /api/settings/breaker/reset` 清除（写审计）；`throttle.*` 的调整不追溯已发生的发送。

---

> 文档结束。修订请同步更新 §0 版本与 PRD 变更记录。
