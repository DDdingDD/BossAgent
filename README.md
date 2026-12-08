# BossAgent

BossAgent 是一个**本地优先、以 Pi Agent 对话为操作中心**的 Windows 求职工作台，面向 BOSS 直聘岗位采集、岗位分析、简历定制、模拟面试和受监督的 HR 沟通。

项目采用 Electron + React 桌面界面、Rust 后端和 Python 采集 sidecar。Rust 负责数据、规则、进程生命周期与安全检查，不集成 LLM；简历分析、岗位推荐等生成式工作由用户配置的 Pi Agent 和模型提供商完成。

> **开发状态**：截至 2026-12-08，M0「脚手架打通」、M1「采集与岗位库」、M2「简历与匹配」、M3「定制简历」、M4「单目标沟通与换微信」、M5「模拟面试」以及 M6 的三个阶段（阶段 A：设置页 / 审计 / 诊断 / Pi 配置导入；阶段 B：确认卡片、重试折叠与失败横幅、面试中断恢复界面、会话未读数、首启引导清单；阶段 C：随包采集 sidecar、应用图标、安装包）代码已落地，Windows 安装包已在开发机完成打包验收。真实 ChromeDriver 与页面选择器、真实平台消息链路、真实模型端到端流程、真实 Pi 配置导入、干净机器上的安装，以及打包版的真实登录与采集仍待人工验证，尚不属于正式发布版本。完整需求与验收状态见[需求文档](docs/PRD.md)和[架构文档](docs/ARCHITECTURE.md)。

## 当前功能

- **求职方向管理**：每个方向拥有独立的工作区、岗位库、配置和 Pi 会话。
- **Pi 对话**：流式消息、模型配置（可选用「从我的 Pi 配置导入」把 Pi CLI 里已有的 provider 只读复制过来）、会话管理，以及由 MCP 提供的 BossAgent 工具。模型自动重试产生的多条错误消息在界面上折叠为一条，连接或模型出错时给出分类说明与「重新发送上一条」。
- **受确认的写操作**：Agent 发起业务写入时生成预览，由用户批准或拒绝；批准后以后端校验和参数重放完成写入。确认卡片用一句话说明要做的动作、目标和关键参数，岗位可以点开，不在对话页时侧栏显示待确认数量。
- **首启引导与 HR 新消息**：新方向在对话页顶部显示「开始使用 · 还差 N 步」的引导清单（创建求职方向 → 选择模型 → 登录 BOSS 直聘 → 上传简历，ChromeDriver 为可选项），每步的「去处理」直达对应位置，必做步骤完成后自动隐藏，也可按方向「不再提示」。HR 发来新消息时，岗位列表行与「与 HR 沟通」小节显示「HR 新消息 ×N」，打开会话即清零。
- **BOSS 登录与采集**：默认应用内扫码登录、外部 Chrome 备用入口、统一账号绑定、串行任务、实时进度、停止任务和断点续采。
- **本地岗位库**：岗位清洗与标准化、确定性粗评分、列表筛选、详情与相似岗位查询。
- **任务与审计**：独立的任务事件流、任务日志、启动时孤儿任务对账，以及可按求职方向 / 动作 / 结果筛选并翻页的审计日志查看器。
- **简历与档案**：上传 Markdown / 文本 / PDF / DOCX 简历，Agent 抽取结构化档案，用户逐条确认后形成求职画像；岗位匹配分析与候选管理。
- **建议审阅与定制简历**：把岗位固定到对话，Agent 拆解 JD 并保存建议草案；在「简历 → 建议审阅」逐条接受、拒绝、编辑或重新绑定档案项；Agent 按已接受的建议生成定制简历，并在结构化编辑器里微调保存。每条事实都可追溯到已确认的档案项或已接受的建议。
- **受监督的 HR 沟通**：在岗位详情查看与单个岗位 HR 的脱敏对话。「发送默认招呼」「换微信」以及 Agent 起草的单条消息都要先出确认卡片、经用户批准后才真实发送，一次只执行一个岗位的一条写动作。发送前按最小发送间隔与每日招呼上限节流，发送后以平台记录核验送达；核验不了的进入「待核对」由用户补录，系统不自动重发。平台明确拒绝或进入安全验证页时按范围熔断，需在设置中手动解除。
- **模拟面试**：在岗位详情点「模拟面试」，选择面试模式、难度、题量和是否基于简历追问，Agent 扮演面试官逐题提问。问答随对话自动记录，重启应用后回到原会话可以继续；如果重启后 Pi 停在了别的会话上，对话页会提示「另一场模拟面试还在进行」，点「回到面试」切回去即可（所在会话已删除时只能放弃）；对话页的面试横幅提供「提示 / 下一题 / 跳过 / 结束面试 / 放弃」。结束后 Agent 提交报告（维度评分与总分、逐题点评、JD 缺口、改进建议、简历建议），同样要先在确认卡片里批准；「面试」页查看历史与报告（含雷达图），报告同时保存为工作区 `interviews/` 目录下的 Markdown 文件，其中的简历建议可以转入「建议审阅」流程。新建或切换会话、切换求职方向会中止进行中的面试（已记录的问答保留，不出报告）。
- **设置页**：环境检测；分求职方向的登录状态表；「沟通与浏览器」（最小发送间隔、每日招呼上限、Chrome 调试端口、ChromeDriver 路径与调试端口）；按发送 / 页面写两个范围分别展示、需手动解除的熔断面板；待核对列表；数据目录位置、备份提示与「导出诊断包」；审计日志。
- **随包技能**：`job-search`、`resume-match`、`tailor-resume`、`hr-communication`、`mock-interview` 五个 skill；当前实现 32 个 MCP 工具（16 读 + 16 写），即最终规划的全部工具。
- **安装包**：Windows NSIS 安装包（未签名）随带 Rust 后端、采集 sidecar（`worker.exe`）、Pi 扩展与技能和页面资源，使用安装包不需要安装 Python；Node.js 与 Pi 仍由用户自行安装，应用在环境检测与首启引导里给出指引。

以下能力仍属于后续里程碑，**当前尚未实现**：

| 里程碑 | 规划能力 |
| --- | --- |
| M2 / M3 的 P1 项 | 定制简历导出为 PDF / DOCX、打招呼话术、扫描件 OCR |
| M4 的 P1 项 | ChromeDriver 自动下载 |
| M5 的 P2 项 | 语音面试（P2）。P1 的面试中断恢复界面已随 M6 阶段 B 交付 |
| M6 的发布收尾 | 代码签名；干净机器上的安装验收（随包 sidecar、应用图标、安装包与免安装目录的构建已在 M6 阶段 C 交付；设置页 / 审计 / 诊断 / Pi 配置导入在阶段 A，确认卡片、重试折叠、面试中断恢复界面、会话未读数与首启引导清单在阶段 B） |

## 技术栈与目录

| 目录 | 职责 | 技术 |
| --- | --- | --- |
| `backend/` | REST、WebSocket、MCP、SQLite、任务与进程管理 | Rust 2024、Axum、rmcp、rusqlite |
| `web/` | 桌面应用的渲染界面 | React 18、TypeScript、Vite 6、Tailwind 4 |
| `desktop/` | Electron 主进程、预加载脚本和 Windows 打包（`desktop/scripts/` 里有后端 / sidecar 构建与图标生成脚本） | Electron 37、electron-builder |
| `crawler/` | BOSS 登录与岗位采集 sidecar（安装包里是 PyInstaller 冻结后的 `worker.exe`） | Python、DrissionPage（真实模式主线程预载）、PyInstaller |
| `resources/` | Pi 扩展与随包 skills | TypeScript、Markdown |
| `docs/` | 产品需求、架构设计、ADR 和验证记录 | Markdown |

核心调用关系：

```text
React 渲染进程 ←→ Electron 主进程 ←→ Rust 后端 ←→ SQLite
                                      ├─ JSONL RPC ←→ Pi Agent
                                      ├─ JSONL     ←→ Python sidecar ←→ Chrome
                                      └─ WebDriver ←→ ChromeDriver ←→ Chrome（受监督的沟通）
```

开发模式下，Vite 提供页面并代理 `/api` 和 `/ws`；生产构建中，Rust 同源托管 `web/dist`。后端仅监听回环地址，Electron 主进程向获准请求注入运行时令牌，渲染进程不接触该令牌。

## 环境要求

- Windows 10/11
- Node.js **>= 22.19**
- Rust **>= 1.94**（含 Cargo）
- Python **>= 3.10**（只有以源码方式运行 sidecar 和构建安装包时需要；安装包随带 sidecar）
- Chrome
- ChromeDriver（仅页面通道的沟通功能需要）：大版本须与本机 Chrome 一致，放在 `BOSSAGENT_HOME/driver/chromedriver.exe`、加入 `PATH`，或在设置页「沟通与浏览器」里填写 `chromedriver.path`；缺失或不匹配时设置页的环境检测会标红
- 全局安装 `@earendil-works/pi-coding-agent` **1.6.x**

安装 Pi 并检查版本：

```bash
npm install -g @earendil-works/pi-coding-agent@1.6
npm run check:pi
```

以源码方式运行 sidecar（开发期）需要安装 Python 依赖；仅运行 sidecar 自检时不需要：

```bash
python -m pip install -r crawler/requirements.txt
```

Node、Pi 和 Chrome 不随应用分发，由用户自行安装。采集 sidecar 随安装包分发（PyInstaller one-dir 的 `worker.exe`），安装包不要求本机 Python；只有从源码运行时才用本机 Python 运行 `crawler/worker.py`。

## 本地启动

以下命令均从仓库根目录执行。

```bash
npm install --prefix web
npm install --prefix desktop
npm run check:pi
npm run dev
```

`npm run dev` 会依次构建 Rust 后端、选择可用端口、启动带 API/WebSocket 代理的 Vite，并启动 Electron。请使用此入口进行应用开发，不要只启动独立的 Vite 服务。

首次使用：

1. 在设置页检查环境，创建求职方向。首次打开时，对话页顶部的首启引导清单会按顺序列出 创建求职方向 → 选择模型 → 登录 BOSS 直聘 → 上传简历，每步的「去处理」直达对应位置，必做步骤完成后自动隐藏。
2. 配置模型提供商、API Key 和模型，并显式选择该方向的默认模型；保存模型配置会重启 Pi。已经在 Pi CLI 里配置过模型的，可以用「从我的 Pi 配置导入」预览并勾选要复制的 provider：只读取 Pi 的 `models.json` 与 `auth.json`，只写入 BossAgent 自己的配置目录，不改动 Pi 的配置。
3. 登录 BOSS 直聘。桌面端默认在应用内打开官方扫码窗口；扫码后由无窗口的临时 Chrome 保存当前方向的登录态，重启后仍可采集。也可选择“使用 Chrome 登录”备用入口。登录与采集共用单任务槽和浏览器锁，冲突时立即返回忙状态，不排队等待。
4. 配置关键词、城市、筛选条件与采集上限，启动采集；可在任务面板查看进度、日志或停止任务。
5. 在岗位库筛选和查看结果，或在对话中通过 `job-search` 技能查询岗位。Agent 发起采集等写操作时，需要先在确认卡片中批准。
6. 在「简历」页上传简历，核对并确认 Agent 抽取出的档案项。为某个岗位定制简历时，在岗位详情里点「生成定制简历」：Agent 拆解 JD 并保存建议草案（需在确认卡片中批准），随后到「简历 → 建议审阅」逐条处理，再点「继续：让 Agent 生成定制简历」；生成的简历可在「定制简历」标签下编辑并保存为工作区 `tailored/` 目录中的 Markdown 文件。
7. 需要与某个岗位的 HR 沟通时，在岗位详情的「与 HR 沟通」里查看对话、发送默认招呼或换微信；让 Agent 起草的消息先在确认卡片里显示全文，可编辑后再批准发送。页面通道（默认招呼、换微信）要求当前方向有一个由本应用启动并保持登录的 Chrome 窗口——请用「使用 Chrome 登录」入口登录；应用内扫码登录不留下这样的窗口，此时页面通道会提示重新登录。消息默认经 MQTT 通道发送，不占用浏览器。
8. 想为某个岗位做模拟面试时，在岗位详情点「模拟面试」，选好模式、难度、题量后发送预填的提示词（发送前可修改）。Agent 读取 JD 与已确认的档案给出面试方案，在确认卡片上批准后开始逐题提问；逐题作答，需要时用对话页顶部的面试横幅请求提示、跳到下一题或结束面试。结束后批准 Agent 提交的报告，在「面试」页查看总分、雷达图和逐题点评。

### 开发环境变量

| 变量 | 用途 | 默认值 |
| --- | --- | --- |
| `BOSSAGENT_HOME` | 本地数据与工作区根目录 | `文档/BossAgent` |
| `BOSSAGENT_BACKEND_PORT` | 开发模式后端端口 | 自动选择空闲端口 |
| `BOSSAGENT_VITE_PORT` | 开发模式 Vite 端口 | 自动选择空闲端口 |

## 检查与测试

```bash
# Rust：格式、静态检查与测试
cargo fmt --manifest-path backend/Cargo.toml -- --check
CARGO_INCREMENTAL=0 cargo clippy --manifest-path backend/Cargo.toml --all-targets -j 3 -- -D warnings
CARGO_INCREMENTAL=0 cargo test --manifest-path backend/Cargo.toml -j 3 --no-fail-fast

# Web：类型检查、单元测试与生产构建
npm --prefix web run typecheck
npm --prefix web test
npm --prefix web run build

# Python sidecar：无需真实浏览器的自检
python crawler/worker.py --self-test

# Electron 主进程纯函数与打包脚本：登录窗口的 URL / Cookie 转换、下载来源判定与文件名清洗、随包文件清单、图标生成
node --test desktop/boss-login.test.mjs desktop/download-policy.test.mjs
node --test desktop/asar-files.test.mjs desktop/scripts/make-icon.test.mjs

# 面试回合标记解析器（随包 Pi 扩展的一部分，纯 ESM、零依赖）
node --test resources/pi-extensions/interview-turn.test.mjs
```

上面的 `CARGO_INCREMENTAL=0 ...` 写法适用于 Git Bash；在其他 Windows 终端中需按对应 shell 设置环境变量。非增量、三并发任务的设置用于降低本工作区构建时的磁盘压力。

运行单个测试：

```bash
cargo test --manifest-path backend/Cargo.toml --lib test_name
cargo test --manifest-path backend/Cargo.toml --test task_collection test_name
npm --prefix web test -- src/hooks/useTaskStream.test.ts
npm --prefix web test -- -t "snapshot"
```

真实 Pi 协议冒烟测试默认被忽略，需要本机可用的 Pi 1.6.x：

```bash
cargo test --manifest-path backend/Cargo.toml --test pi_smoke -- --ignored
```

MQTT spike 同样默认被忽略。它会使用真实 BOSS 登录态，设置发送变量后还可能发送真实消息；**不要在未明确确认测试目的和参数的情况下运行**。如需执行，先阅读 [MQTT spike 说明](docs/spikes/MQTT-SPIKE.md)，Cookie 文件必须放在仓库外。spike 里的 WebSocket 客户端与 MQTT 报文编码已提升为后端生产代码（`backend/src/zhipin`），该实跑用例现在只用于在真实平台上验证握手与拒绝形态。

## 构建与打包

打包命令均从仓库根目录执行。`dist:dir` 与 `dist:win` 会先构建随包的采集 sidecar：第一次需要联网，在仓库根的 `.venv-sidecar/` 里安装 PyInstaller（需要 Python 3.10+，可用环境变量 `BOSSAGENT_SIDECAR_PYTHON` 指定基础解释器），之后复用该环境。应用图标由脚本生成，生成物 `desktop/build/icon.ico` 与 `icon.png` 已提交入库（`npm --prefix desktop run icon` 可重新生成）。

```bash
# 只做 Web 生产构建 + Rust release 二进制（不生成安装包）
npm run build

# 免安装目录版：sidecar → Web → 后端 → electron-builder，产物在 desktop/release/win-unpacked/
npm --prefix desktop run dist:dir

# NSIS 安装包：同样三步后生成 desktop/release/ 下的安装包
npm --prefix desktop run dist:win
```

构建产物位于 `web/dist`、`backend/target/release`、`crawler/dist/worker/` 和 `desktop/release/`。`build:sidecar` 在 `.venv-sidecar/` 里安装 `crawler/requirements-build.txt`、按 `crawler/bossagent-worker.spec` 冻结 sidecar，并对产出的 `worker.exe` 强制执行 `--self-test`、`--import-check` 与一次 `ping` 协议冒烟，任一失败即构建失败；`.venv-sidecar/`、`crawler/build/` 与 `crawler/dist/` 不入版本库。

安装目录的布局：`BossAgent.exe`（Electron 运行时）、`resources/app.asar`（Electron 主进程模块）、`resources/web/`（页面）、`resources/backend/bossagent-backend.exe`（Rust 后端）、`resources/resources/`（运行时资源目录：随包 sidecar `crawler/worker.exe`、Pi 扩展与技能）与 `resources/crawler/`（sidecar 源码，作回退）。M6 阶段 C 的实测体积：后端约 30.7 MB、随包 sidecar 约 35.5 MB、免安装目录约 343 MB（其中 Electron 运行时约 195 MB）、安装包约 112 MiB。

安装包未做代码签名（没有证书）。Windows SmartScreen 对未签名安装包的「未知发布者」提示属于预期，需要选择「仍要运行」；干净机器上的实际提示留待发布验收时确认。

### 发布验收

M6 阶段 C 的打包验收（构建、随包后端的协议冒烟、打包版的设置页与对话页脚本走查）已在开发机完成。以下各项仍需人工完成，建议在干净机器或虚拟机上逐项核对：

- 安装包可以安装并首次启动（未签名时先过 SmartScreen 提示）；首启引导清单出现，环境检测里「采集 sidecar」为随包的 `worker.exe`。
- 应用内扫码登录与岗位采集在打包版上可用（随包 sidecar 里的 DrissionPage 与开发环境的小版本不同，以这一项为准）。
- 用真实模型走一遍 对话 → 确认卡片 → 采集 / 面试。
- 可选：安装 ChromeDriver 后环境检测全部通过。
- 关闭应用后任务管理器里没有残留的 `BossAgent.exe`、`bossagent-backend.exe`、`worker.exe` 与 Pi 进程。
- 设置页「导出诊断包」弹出系统「另存为」对话框并保存到所选位置；「打开数据目录」打开数据根目录。

## 数据、隐私与安全边界

- 默认业务数据位于 `BOSSAGENT_HOME`，包括 SQLite 数据库、方向工作区、Pi 会话和日志。备份前请关闭应用并整体复制该目录；其中可能含有简历、岗位和对话等敏感信息。设置页「数据与备份」列出数据根目录、数据库、各方向工作区、日志、模型配置和随包资源的位置，并可导出诊断包：只包含白名单内的诊断文件并逐行打码，不含 API Key、Cookie、消息明文和运行时令牌，但可能含岗位名称与本机文件路径；它不能代替备份。
- **本地存储不等于本地推理**。档案、JD 和对话等内容可能随用户发起的任务发送给所配置的模型提供商，请根据隐私要求选择模型。
- Cookie 按求职方向隔离并仅驻留进程内存，不提供跨方向回退；应用内扫码使用非持久化的隔离 Electron session，Cookie 只经主进程直传后端，不进入 React 或应用数据库。运行时令牌不会传给渲染进程、子进程、URL 或日志。
- 所有 Agent 发起的业务写入都经过服务端确认状态机，UI 批准本身不会直接完成业务写入。
- 向 HR 发送的招呼 / 消息和换微信请求一次只针对一个岗位、每条单独确认，且真实发送后无法撤回。越过尝试点（真实点击或发出报文）之后系统不会重试、换通道或补发。对话内容在入库与展示前脱敏；应用不读取、不输出对方的微信号，也不保存消息明文到尝试记录与审计日志。
- 项目不绕过验证码或安全验证，不进行高频采集、批量打招呼、群发或自动回复。平台自动化仅限用户自己的账号，并应遵守适用平台规则；遇到验证或限流信号会停止相关操作。
- 自动化测试使用假 sidecar、BOSS mock、mock Pi、进程内的 MQTT / ChromeDriver mock 和受控浏览器夹具，不应启动或结束用户的真实 Chrome 或任意真实进程。

## 文档

- [产品需求文档（PRD）](docs/PRD.md)：产品范围、功能需求、优先级与验收标准。
- [软件架构文档](docs/ARCHITECTURE.md)：进程拓扑、接口契约、数据设计、安全模型、ADR 和验证记录。
- [MQTT spike 说明](docs/spikes/MQTT-SPIKE.md)：真实平台消息通道的限时可行性验证。
- [CLAUDE.md](CLAUDE.md)：面向 AI 编程助手的开发命令、架构约束与测试规则。

需求与实现文档冲突时，需求以 PRD 为准，实现以架构文档为准；架构决策变化需要同步更新 ADR。
