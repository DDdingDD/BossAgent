# MQTT 可行性 Spike（求职者侧发消息）

> **状态** 待运行——脚本与单元测试已就位，真实登录态的运行与 §5 结果记录由人工完成 · **日期** 2026-12-04 · **依据** ARCH ADR-011（v0.3 评审修订）、ARCH §16 首行风险 · **范围** M1 S9.2（实施计划 D4，time-box 1–2 天） · **去向** 结论回写 ADR-011 修订 + ARCH §16 该行关闭（S9.3）
> **代码** `backend/tests/mqtt_spike.rs`（`#[ignore]`；解析 / 输入校验的单元测试随常规 `cargo test` 运行）。**M4 起传输层已是生产代码**：握手 / 帧读写 `zhipin::ws`、MQTT / Protobuf 编解码 `zhipin::protocol`、握手形态与 CONNECT / PUBLISH `zhipin::mqtt`（报文字节与 tungstenite 互通的单元测试在这三个模块里）；spike 只剩 HTTPS 读、逐个形态报告、发送后的历史核验。`tokio-rustls`（ring）+ `webpki-roots` 随之进入生产依赖（ADR-029）。

## 1. 背景与要回答的问题

PRD（v0.12 及以前）把 `send_message` 的默认通道定为 `channel: mqtt`，并约定「若 M1 末 spike 判定 MQTT 不可行则 `page` 升为默认」；v0.13 起 M4 未等实跑就把两条通道都做成并列的正式通道（ADR-029），默认通道不变，实跑结论不再自动切换默认通道（见 §6）；ARCH ADR-011 决定由 Rust 移植 MQTT CONNECT / PUBLISH、历史经 HTTPS、Cookie 由 sidecar 导出、**code 37（挑战）不求解**。本 spike 用真实账号在 M1 末回答：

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
- `SPIKE[B] 形态 <n>：<形态说明> → <结果>`，每个形态一行，拿到 CONNACK 0 即停
  - 成功：`HTTP 101 · 响应头 […] · 回显子协议 mqtt|x***（L 字符）|无`
  - 失败：生产 `MqttError` 的文本——`MQTT CONNACK 拒绝（rc <n>）`（`1` 协议版本不接受；`2` client id 被拒；`3` 服务端不可用；`4` 用户名 / 密码错误；`5` 未授权）/ `MQTT 等待 CONNACK超时`（10 s 内无回应）/ `MQTT WebSocket 握手未返回 101（HTTP <s>）` = 握手被拒 / `MQTT 建连失败：…` = TCP / TLS 层未连通。101 之后的失败（CONNACK 被拒 / 超时）会在后面追加 ` · 响应头 […] · 回显子协议 …`，握手被拒的没有。
  - `回显子协议`：生产客户端 `zhipin::ws` 不依赖服务端回显 `Sec-WebSocket-Protocol`（tungstenite 的 `connect_async` 在不回显时会以 `NoSubProtocol` 失败，所以不用它，ADR-029）。这里只记录事实，供 ADR-011 修订参考。
- `SPIKE[B] 连通形态 <n>：<形态说明>` —— 第一个拿到 CONNACK 0 的形态；生产客户端会把它缓存在进程内，下次先试它。
- `SPIKE[C] PUBLISH chat → 收到 packet id 一致的 PUBACK（… ms）| 平台明确拒绝（业务码 <n>）| 没有拿到可判定的 PUBACK；继续用历史核验（… ms）` → `第 k 次拉取历史：核验到精确外发文本 | N 条消息，没有精确外发文本 | 失败：…`。没有 PUBACK 或历史里一直没有该文本都会如实记录。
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

- **go**：B 拿到 CONNACK 0 **且** C 的消息经历史核验 → `send_message` 的默认通道保持 `channel: mqtt`（PRD v0.13），`channel: page` 是并列的正式通道；实跑命中的形态只用于校准 `zhipin::mqtt` 的形态顺序与 ADR 记录。
- **no-go**：A 已读通，但所有变体都拿不到 CONNACK 0（握手被拒 / rc 4–5 / 超时）→ MQTT 通道在真实平台上不可用。M4 已把两条通道做成并列的正式通道（ADR-029），系统不自动降级：用户在预览时选 `channel: page`；是否把默认通道改为 `page` 另提 PRD 修订，不在本 spike 内切换。
- **部分**：连通但未核验（无 PUBACK、历史始终没有该文本、发送后读历史变成 code 37 / 401 / 403）→ 按 no-go 处理（同上），细节记入 §5；ADR-011 修订时注明「连通但不可核验」。
- **只连通、未发送**：不足以定论，需第二轮。
- **A 在两种请求头下都被拦**（code 37 / 安全验证页）：三个导出的 Cookie 不足以直连读接口，MQTT 结论无从得出 → 同 no-go（用户改用 `channel: page`，默认通道的调整另提 PRD 修订），并在 ADR-011 修订里记录 Cookie 导出范围需要重新评估。
- 无论哪种结果：code 37 不求解（ADR-011 / §11.6 熔断口径不变）。

## 7. 后续

- 待人工运行后：填写 §5，把结论写成 ADR-011 修订并关闭 ARCH §16「MQTT 连通性」风险行；若所有形态都拿不到 CONNACK 0，按 §6 记录结论，并另行提出把 `send_message` 默认通道改为 `page` 的 PRD 修订。
- M4 `zhipin::mqtt` 已落地（ARCH §5，ADR-029）：四种形态逐个尝试并缓存首个可用形态，所以 spike 的 `连通形态` 只用于校准认知与 ADR 记录，不需要改实现；历史核验走 `zhipin::history`。
