# MQTT 可行性 Spike（求职者侧发消息）

> **状态** 待运行——脚本与单元测试已就位，真实登录态的运行与 §5 结果记录由人工完成 · **日期** 2026-12-04 · **依据** ARCH ADR-011（v0.3 评审修订）、ARCH §16 首行风险 · **范围** M1 S9.2（实施计划 D4，time-box 1–2 天） · **去向** 结论回写 ADR-011 修订 + ARCH §16 该行关闭（S9.3）
> **代码** `backend/tests/mqtt_spike.rs`（`#[ignore]`；协议 / 解析 / 握手 / 帧读写的单元测试随常规 `cargo test` 运行）。仅测试依赖 `tokio-rustls`（ring）+ `webpki-roots`，生产依赖不变。

## 1. 背景与要回答的问题

PRD 把 `send_message` 的默认通道定为 `channel: mqtt`，并约定「若 M1 末 spike 判定 MQTT 不可行则 `page` 升为默认」；ARCH ADR-011 决定由 Rust 移植 MQTT CONNECT / PUBLISH、历史经 HTTPS、Cookie 由 sidecar 导出、**code 37（挑战）不求解**。本 spike 用真实账号在 M1 末回答：

| 问题 | 内容 | 决定什么 |
|---|---|---|
| **A** | 只带 sidecar 导出的三个 Cookie（`wt2` / `__zp_stoken__` / `bst`），HTTPS 读 `getUserInfo` / `get/wt` / 会话列表能否通过，还是被风控（code 37 / 跳转安全验证页）；生产请求头与浏览器 XHR 请求头各试一轮 | 后续阶段能否脱离浏览器拿到 `userId` / `token` / `wt2` 与目标会话 |
| **B** | `wss://ws.zhipin.com/chatws` 的 MQTT CONNECT 能否拿到 CONNACK 0；哪种子协议 / 用户名形态可行；服务端是否回显 `Sec-WebSocket-Protocol` | MQTT 通道是否可行；M4 用哪种握手形态、能否直接用 `tokio-tungstenite::connect_async` |
| **C** | 发一条真实消息：PUBACK 是否回来、`historyMsg` 能否核验到精确外发文本 | go / no-go（ADR-011 要求「1 对 1 会话发 1 条并经历史核验」） |

两条参考路径的形态不同，spike 依次尝试：

- **BossKit Python 求职者侧**（`scripts/zhipin_transport.py`，线上在用）：paho-mqtt 带自定义头 `Cookie` / `Origin` / `User-Agent` / `Sec-WebSocket-Protocol: <wt2>`，而 paho 自带 `Sec-WebSocket-Protocol: mqtt`——请求里实际有**两条**子协议头，线上等价于 `mqtt, <wt2>`；MQTT 用户名 `<token>|0`，密码 `wt2`；CONNECT `0xC2`、keepalive 30 s；PUBLISH 主题 `chat` QoS 1；发后轮询历史核验。
- **BossKit Rust 招聘者侧**（`src/zhipin_http.rs`）：子协议 `mqtt`，用户名 `token`，密码 `wt2`。

报文编码与 BossKit 逐字节一致（单元测试用 BossKit 的真实测试向量钉住）：负载 = Protobuf `Message{type=1, chat_message{from, to, body}}`，`message_id = userId + 当前毫秒`。

## 2. 运行方法

前提：本机 Chrome 已登录 BOSS 直聘（本人账号），`cargo` 在 `backend/` 下运行。

1. **取 Cookie**：Chrome DevTools（F12）→ Application → Cookies → `https://www.zhipin.com`，复制 `wt2`、`__zp_stoken__`、`bst` 三项的值，写到**仓库之外**的 JSON 文件，例如 `%TEMP%\boss-cookies.json`：
   ```json
   {"wt2": "…", "__zp_stoken__": "…", "bst": "…"}
   ```
   测试读取后**立即删除**该文件（内容不合法也删）；放在仓库内的路径会被直接拒绝、不读。脚本不会打印任何 Cookie / token / wt2 的值，只打印长度与掩码。
2. **第一轮（只验证 A / B，不发消息）**：
   ```powershell
   cd backend
   $env:BOSSAGENT_SPIKE_COOKIE_FILE = "$env:TEMP\boss-cookies.json"
   cargo test --test mqtt_spike -- --ignored --nocapture
   ```
   从 `SPIKE[A·…] N. 公司 · 职位 · encryptJobId …` 行里挑一个目标会话，记下序号（脚本只打 encryptJobId 的掩码，所以第二轮一般用序号）。
3. **第二轮（发一条真实消息）**：重新生成 Cookie 文件后
   ```powershell
   $env:BOSSAGENT_SPIKE_SEND = "您好，我对这个职位很感兴趣，方便的话希望进一步沟通"
   $env:BOSSAGENT_SPIKE_TO_INDEX = "1"      # 或 $env:BOSSAGENT_SPIKE_TO = "<encryptJobId>"
   cargo test --test mqtt_spike -- --ignored --nocapture
   ```
   消息 1..=200 字符，不要带链接 / 电话。每轮最多发 **1 条**；同一会话已有完全相同文本时不会再发。跑完清掉环境变量，避免下次误发：`Remove-Item Env:BOSSAGENT_SPIKE_SEND, Env:BOSSAGENT_SPIKE_TO_INDEX`。
4. 把输出里的 `SPIKE[...]` 行抄进 §5（这些行不含敏感值）。测试的非零退出码只表示该阶段没有通过（A 没读通 / B 没有 CONNACK 0 / C 未核验），输出本身就是记录。

## 3. 触及的接口与副作用

| 阶段 | 请求 | 次数上限 | 副作用 |
|---|---|---|---|
| A | HTTPS `GET /wapi/zpuser/wap/getUserInfo.json`、`GET /wapi/zppassport/get/wt`、`GET /wapi/zprelation/friend/getGeekFriendList.json?page=1` | 生产请求头 3 次；未全部通过再按浏览器请求头 3 次 | 无（只读） |
| B | `wss://ws.zhipin.com/chatws` 握手 + MQTT CONNECT | 每个变体 1 次，最多 4 次；拿到 CONNACK 0 即停 | 短暂在线，断开前发 DISCONNECT |
| C | `GET /wapi/zpchat/geek/historyMsg?bossId=…&c=20&page=1`（发送前 1 次、发送后 ≤ 3 次）+ MQTT PUBLISH 1 条 | 仅在设置 `BOSSAGENT_SPIKE_SEND` 时 | **向目标会话发出一条真实消息** |

B 的变体顺序：① `mqtt, <wt2>` + 用户名 `<token>|0`（Python 求职者侧线上形态）→ ② `<wt2>` + `<token>|0`（仅当 wt2 是合法子协议 token）→ ③ `mqtt` + `<token>|0` → ④ `mqtt` + `<token>`（Rust 招聘者侧形态）。密码恒为 `wt2`。

## 4. 输出怎么读

- `SPIKE Cookie 头 N 项 · M 字符；wt2 x***（L 字符）；发送消息：是|否` —— 只有长度与掩码。
- `SPIKE[A·生产请求头|A·浏览器请求头] <接口> → HTTP <状态>（跳转安全验证页） · code <n> · zpData 字段 […]`
  - `code 0` 且通过生产规则 `check_api_code` → 该读通过；
  - `code 37`（以及 9 / 36）= 风控 / 挑战，**不求解**，按 §6 处理；HTTP 302 到 `security-check` 同理；
  - `判定：…` 是生产代码对该响应的判定，即 M4 实际会看到的错误。
- `SPIKE[A·…] N. 公司 · 职位 · encryptJobId x***（L 字符） · uid K 位数字 · friendSource S` —— 会话列表，序号即 `BOSSAGENT_SPIKE_TO_INDEX`。
- `SPIKE[B] 变体：…` → `HTTP 101 · 响应头 […] · 回显子协议 mqtt|x***（L 字符）|无` → `CONNACK rc <n>（T ms）`
  - `rc 0` 连通；`1` 协议版本不接受；`2` client id 被拒；`3` 服务端不可用；`4` 用户名 / 密码错误；`5` 未授权。非 101 的 HTTP 状态 = 握手被拒；`等待 CONNACK 超时` = 10 s 内无回应。
  - `回显子协议`：客户端请求了子协议而服务端 101 响应没带 `Sec-WebSocket-Protocol` 时，tungstenite 会以 `NoSubProtocol` 失败——这是本 spike 手写 WebSocket 客户端的原因。结果为 `无` → M4 不能直接用 `tokio-tungstenite::connect_async`（需自定义握手或沿用这里的客户端）；为 `mqtt` → 可直接用。
- `SPIKE[B] 连通形态：…` —— 第一个拿到 CONNACK 0 的变体，即 M4 实现形态。
- `SPIKE[C] PUBLISH chat：负载 N 字节 · packet id 1 · message_id …` → `收到 PUBACK（… ms）` → `第 k 次拉取历史：核验到精确外发文本`。没有 PUBACK 或历史里一直没有该文本都会如实记录。
- `SPIKE[结论] go | 连通可行（未发送） | 部分 | no-go`，判定规则见 §6。

## 5. 结果记录（待运行后填写）

运行日期 / 账号类型（个人求职者）：＿＿＿＿ · 请求头形态：生产 ☐ 浏览器 ☐

| 项 | 结果 | 备注 |
|---|---|---|
| A · getUserInfo | HTTP ＿ · code ＿ | |
| A · get/wt（`zpData.wt2`） | HTTP ＿ · code ＿ | MQTT 密码来源：get/wt ☐ Cookie ☐ |
| A · getGeekFriendList | HTTP ＿ · code ＿ · N 项 | |
| B · ① `mqtt, <wt2>` + `<token>\|0` | HTTP ＿ · 回显子协议 ＿ · CONNACK rc ＿ · ＿ ms | |
| B · ② `<wt2>` + `<token>\|0` | 未执行 / 同上 | 仅当 wt2 是合法 token |
| B · ③ `mqtt` + `<token>\|0` | 未执行 / 同上 | 前一变体已连通则不执行 |
| B · ④ `mqtt` + `<token>` | 未执行 / 同上 | |
| C · PUBACK | 收到（＿ ms）/ 未收到 | |
| C · 历史核验 | 第 ＿ 次核验到 / 未核验到 | |
| code 37 出现的位置 | 无 / A / C | 不求解 |
| **结论** | go / no-go / 部分 | 回写 ADR-011 |

## 6. go / no-go 判定与 M4 默认通道

- **go**：B 拿到 CONNACK 0 **且** C 的消息经历史核验 → M4 `send_message` 默认通道保持 `channel: mqtt`（PRD），`channel: page` 作为并列通道；M4 按 `连通形态` 实现。
- **no-go**：A 已读通，但所有变体都拿不到 CONNACK 0（握手被拒 / rc 4–5 / 超时）→ 按 PRD 约定 `page` 升为默认通道，MQTT 不进 M4 范围。
- **部分**：连通但未核验（无 PUBACK、历史始终没有该文本、发送后读历史变成 code 37 / 401 / 403）→ 默认通道按 no-go 处理，细节记入 §5；ADR-011 修订时注明「连通但不可核验」。
- **只连通、未发送**：不足以定论，需第二轮。
- **A 在两种请求头下都被拦**（code 37 / 安全验证页）：三个导出的 Cookie 不足以直连读接口，MQTT 结论无从得出 → M4 默认通道先按 `page`，并在 ADR-011 修订里记录 Cookie 导出范围需要重新评估。
- 无论哪种结果：code 37 不求解（ADR-011 / §11.6 熔断口径不变）。

## 7. 后续

- S9.3：填写 §5，把结论写成 ADR-011 修订并关闭 ARCH §16「MQTT 连通性」风险行；若 `回显子协议 无`，在 ARCH §2 / §7.12 注明 M4 不能直接用 `tokio-tungstenite::connect_async`。
- M4 `zhipin::mqtt`（ARCH §5）：按 `连通形态` 实现，复用本文件的报文编码（单元测试已钉住字节），历史核验走 `ZhipinClient`。
