#!/usr/bin/env node
// BossAgent 测试用 Pi 1.6 RPC 模拟器（ARCH §6.5、附录 A；真实行为以 pi-coding-agent/docs/rpc*.md 为准）。
//
// - stdin/stdout JSONL：**严格按字节 \n 分帧**，剥离前导 CR，忽略空行；响应按 id 关联，可乱序。
// - 剧本在启动时从 `<PI_CODING_AGENT_DIR>/mock-scenario` 读取（模拟 Pi 启动时读取配置、无热重载）：
//     ready（默认）  ：模型清单非空；是否 Ready 由 Rust 侧是否持久化用户模型选择决定
//     nomodel        ：模型清单为空、未选模型 → NoModel
//     exit           ：写一行 stderr 后以退出码 3 结束（启动即崩溃）
//     handled        ：prompt 直接返回 disposition:"handled"（斜杠命令）
//     ready-start-gate / ready-stop-gate：在启动 / stdin EOF 退出处等待测试写入门闩文件，
//     ready-session-change-gate：在 new_session / switch_session 改状态前等待 mock-session-change-release，
//                    用于确定性地覆盖「RPC 窗口里创建面试」（文件位于 PI_CODING_AGENT_DIR）。
// - 特殊消息：含 "tool" → 发出 tool_execution_* 事件；含 "confirm" → 工具结果为确认信封（isError:true）；
//   含 "health" → entry_appended(bossagent.health)；含 "slow" → 拉长流式时间（abort 测试）；含 "boom" → 中途 exit(7)。
// - 脚本回复：每次 prompt 先取 `<PI_CODING_AGENT_DIR>/mock-replies.json` 的第一条（取走即从文件里删掉），没有则用固定回复。
//   回复带面试标记（【第N题】【追问】【提示】【点评】）时，用扩展目录下的 interview-turn.mjs（与随包扩展同一个文件）
//   拆段，并在 assistant message_end **之前**发出 entry_appended(bossagent.interview_turn)——与 Pi 1.6.x 先通知扩展、
//   后通知 RPC 订阅者的顺序一致；解析器没加载却收到带标记的回复 → exit(9)。
// - get_state 额外回显 env 键名 / argv / cwd，供白名单测试断言。

import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import { pathToFileURL } from "node:url";
import { randomUUID } from "node:crypto";

// ---------- 输出 ----------
const emit = (record) => new Promise((resolve) => process.stdout.write(JSON.stringify(record) + "\n", resolve));
const err = (line) => process.stderr.write(`[mock-pi] ${line}\n`);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const now = () => new Date().toISOString();

async function waitForGate(kind) {
  const dir = process.env.PI_CODING_AGENT_DIR;
  if (!dir) throw new Error(`${kind} gate requires PI_CODING_AGENT_DIR`);
  writeFileSync(join(dir, `mock-${kind}-entered`), String(process.pid));
  const release = join(dir, `mock-${kind}-release`);
  while (!existsSync(release)) await sleep(10);
}

// ---------- argv ----------
const argv = process.argv.slice(2);
const arg = (name) => {
  const i = argv.indexOf(name);
  return i >= 0 ? argv[i + 1] : undefined;
};
const sessionDir = arg("--session-dir");
let currentFile = arg("--session");
const extension = arg("-e");
const toolsPattern = arg("--tools") ?? "";
const modelArg = arg("--model");
const approve = argv.includes("--approve");

// 面试回合解析器：mock 不执行 bossagent.ts，直接导入它旁边的 interview-turn.mjs（测试把它复制到扩展目录）
let parseInterviewTurn = null;
if (extension) {
  const parserFile = join(dirname(extension), "interview-turn.mjs");
  if (existsSync(parserFile)) {
    ({ parseInterviewTurn } = await import(pathToFileURL(parserFile).href));
  }
}

// ---------- 剧本与模型 ----------
const agentDir = process.env.PI_CODING_AGENT_DIR ?? "";
const scenarioFile = agentDir ? join(agentDir, "mock-scenario") : null;
let scenario = "ready";
try {
  scenario = readFileSync(scenarioFile, "utf8").trim() || "ready";
} catch {
  scenario = "ready";
}

const COST = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };
const MODELS = [
  { id: "mock-sonnet", name: "Mock Sonnet", api: "anthropic-messages", provider: "mock", baseUrl: "http://127.0.0.1:9", reasoning: false, input: ["text"], contextWindow: 200000, maxTokens: 8192, cost: COST },
  { id: "mock-opus", name: "Mock Opus", api: "anthropic-messages", provider: "mock", baseUrl: "http://127.0.0.1:9", reasoning: true, input: ["text"], contextWindow: 200000, maxTokens: 32000, cost: COST },
];
const AVAILABLE = scenario === "nomodel" ? [] : MODELS;
let model = AVAILABLE.find((m) => `${m.provider}/${m.id}` === modelArg) ?? AVAILABLE[0] ?? null;

// ---------- 会话状态 ----------
const cwd = process.cwd();
let sessionId = randomUUID();
let sessionName = null;
let messages = [];
let streaming = false;
let abortRequested = false;
let entrySeq = 0;

function sessionDirFor(dir) {
  return join(sessionDir, "--" + dir.replace(/^[\\/]+/, "").replace(/[\\/:]/g, "-") + "--");
}

function createSessionFile() {
  const dir = sessionDirFor(cwd);
  mkdirSync(dir, { recursive: true });
  const file = join(dir, `${now().replace(/[:.]/g, "")}_${sessionId}.jsonl`);
  writeFileSync(file, JSON.stringify({ type: "session", version: 3, id: sessionId, timestamp: now(), cwd }) + "\n");
  return file;
}

function appendEntry(entry) {
  appendFileSync(currentFile, JSON.stringify({ id: `e${++entrySeq}`, parentId: null, timestamp: now(), ...entry }) + "\n");
}

/** 取走脚本回复队列（`<agentDir>/mock-replies.json`，字符串数组）的第一条；没有可用回复 → null。 */
function takeReply() {
  if (!agentDir) return null;
  const file = join(agentDir, "mock-replies.json");
  let list;
  try {
    list = JSON.parse(readFileSync(file, "utf8"));
  } catch {
    return null;
  }
  if (!Array.isArray(list) || list.length === 0) return null;
  const [first, ...rest] = list;
  writeFileSync(file, JSON.stringify(rest));
  return typeof first === "string" ? first : null;
}

function readSessionName(file) {
  try {
    const lines = readFileSync(file, "utf8").split("\n").filter(Boolean);
    let name = null;
    let id = null;
    for (const line of lines) {
      const v = JSON.parse(line);
      if (v.type === "session" && v.id) id = v.id;
      if (v.type === "session_info" && typeof v.name === "string") name = v.name;
    }
    return { id, name };
  } catch {
    return { id: null, name: null };
  }
}

// ---------- 响应 ----------
const respond = (id, command, data) => emit({ id, type: "response", command, success: true, data });
const respondErr = (id, command, error) => emit({ id, type: "response", command, success: false, error });

// ---------- 事件序列 ----------
async function runTurn(text) {
  const slow = /slow/.test(text);
  const finish = async (aborted) => {
    streaming = false;
    await emit({ type: "agent_settled", aborted });
  };
  await emit({ type: "agent_start" });
  await emit({ type: "turn_start" });

  const user = { role: "user", content: [{ type: "text", text: text }], timestamp: now() };
  await emit({ type: "message_start", message: user });
  await emit({ type: "message_end", message: user });
  appendEntry({ type: "message", message: user });
  messages.push(user);
  await emit({ type: "entry_appended", entry: { type: "message", message: user, id: `e${entrySeq}`, parentId: null, timestamp: now() } });
  if (abortRequested) return finish(true);

  await sleep(slow ? 3000 : 150);
  if (abortRequested) return finish(true);

  const reply = takeReply() ?? `你说的是「${text}」。这是 mock 回复，含 U+2028与 U+2029分隔符。`;
  const assistant = { role: "assistant", content: [{ type: "text", text: "" }], timestamp: now() };
  await emit({ type: "message_start", message: assistant });
  // 按 80 个字符切块流式输出（u 标志：不拆开代理对）
  for (const chunk of reply.match(/[\s\S]{1,80}/u) ?? []) {
    if (abortRequested) return finish(true);
    await sleep(slow ? 600 : 40);
    assistant.content[0].text += chunk;
    await emit({ type: "message_update", message: assistant, assistantMessageEvent: { type: "text_delta", delta: chunk } });
  }
  // 带标记的回合：条目先于同一条 assistant 的 message_end 到达（真实 Pi 里由扩展钩子同步追加）
  if (!parseInterviewTurn && /【/.test(reply)) {
    err("reply has interview markers but interview-turn.mjs was not loaded");
    process.exit(9);
  }
  const turn = parseInterviewTurn ? parseInterviewTurn(reply) : null;
  if (turn) {
    appendEntry({ type: "custom", customType: "bossagent.interview_turn", data: turn });
    await emit({
      type: "entry_appended",
      entry: { type: "custom", customType: "bossagent.interview_turn", data: turn, id: `e${entrySeq}`, parentId: null, timestamp: now() },
    });
  }
  await emit({ type: "message_end", message: assistant });
  appendEntry({ type: "message", message: assistant });
  messages.push(assistant);

  if (/tool/.test(text)) {
    const toolCallId = "call_" + randomUUID().slice(0, 8);
    const toolName = "mcp__bossagent__get_project";
    await emit({ type: "tool_execution_start", toolCallId, toolName, args: {} });
    await sleep(30);
    const envelope = /confirm/.test(text)
      ? { ok: false, requiresConfirmation: true, code: "CONFIRMATION_REQUIRED", confirmationId: "ticket-mock-1", message: "需要用户确认", preview: { action: "create_project", title: "创建方向" } }
      : { ok: true, data: { id: 1, name: "mock 方向", is_current: true } };
    await emit({
      type: "tool_execution_end",
      toolCallId,
      toolName,
      result: { content: [{ type: "text", text: JSON.stringify(envelope) }], details: {} },
      isError: envelope.ok === false,
      durationMs: 3,
    });
  }

  if (/health/.test(text)) {
    const tools = toolsPattern ? ["list_projects", "get_project", "create_project"].map((n) => `mcp__bossagent__${n}`) : [];
    const entry = { type: "custom", customType: "bossagent.health", data: { tools, model: model?.id ?? null, approve }, id: `e${entrySeq + 1}`, parentId: null, timestamp: now() };
    appendEntry({ type: "custom", customType: "bossagent.health", data: entry.data });
    await emit({ type: "entry_appended", entry });
  }

  if (/boom/.test(text)) {
    err("crash on demand");
    process.exit(7);
  }
  if (abortRequested) return finish(true);

  await emit({ type: "turn_end" });
  await emit({ type: "agent_end", messages: [], willRetry: false });
  await finish(false);
}

// ---------- 命令 ----------
const commands = {
  async get_state(id) {
    await respond(id, "get_state", {
      ...(model ? { model } : {}),
      thinkingLevel: "medium",
      isStreaming: streaming,
      isCompacting: false,
      steeringMode: "steer-all",
      followUpMode: "collect",
      ...(currentFile ? { sessionFile: currentFile, sessionId } : {}),
      ...(sessionName ? { sessionName } : {}),
      autoCompactionEnabled: true,
      messageCount: messages.length,
      pendingMessageCount: 0,
      // 测试辅助字段（真实 Pi 没有）
      env_keys: Object.keys(process.env).sort(),
      agent_token: process.env.BOSSAGENT_AGENT_TOKEN ?? null,
      project_id: process.env.BOSSAGENT_PROJECT_ID ?? null,
      runtime_token_present: Boolean(process.env.BOSSAGENT_RUNTIME_TOKEN),
      argv,
      cwd,
      scenario,
    });
  },
  async get_available_models(id) {
    await respond(id, "get_available_models", { models: AVAILABLE });
  },
  async set_model(id, p) {
    const m = AVAILABLE.find((x) => x.provider === p.provider && x.id === p.modelId);
    if (!m) {
      await respondErr(id, "set_model", { message: `Model ${p.provider}/${p.modelId} not found` });
      return;
    }
    model = m;
    await respond(id, "set_model", m);
  },
  async prompt(id, p) {
    if (scenario === "handled") {
      await respond(id, "prompt", { disposition: "handled" });
      return;
    }
    if (streaming) {
      await respondErr(id, "prompt", "Agent is streaming; specify streamingBehavior (steer|followUp)");
      return;
    }
    if (!currentFile) currentFile = createSessionFile();
    streaming = true;
    abortRequested = false;
    await respond(id, "prompt", { disposition: "started" });
    await runTurn(String(p.message ?? ""));
  },
  async abort(id) {
    if (streaming) {
      abortRequested = true;
      const deadline = Date.now() + 5000;
      while (streaming && Date.now() < deadline) await sleep(20);
    }
    await respond(id, "abort", {});
  },
  async new_session(id) {
    if (scenario === "ready-session-change-gate") await waitForGate("session-change");
    sessionId = randomUUID();
    sessionName = null;
    messages = [];
    currentFile = createSessionFile();
    await respond(id, "new_session", { cancelled: false });
  },
  async switch_session(id, p) {
    if (scenario === "ready-session-change-gate") await waitForGate("session-change");
    if (!p.sessionPath || !existsSync(p.sessionPath)) {
      await respondErr(id, "switch_session", "Session file not found");
      return;
    }
    currentFile = p.sessionPath;
    const { id: sid, name } = readSessionName(currentFile);
    if (sid) sessionId = sid;
    sessionName = name;
    messages = [];
    await respond(id, "switch_session", { cancelled: false });
  },
  async set_session_name(id, p) {
    sessionName = String(p.name ?? "");
    if (currentFile) appendEntry({ type: "session_info", name: sessionName });
    await emit({ type: "session_info_changed", name: sessionName });
    await respond(id, "set_session_name", {});
  },
  async get_messages(id) {
    await respond(id, "get_messages", { messages });
  },
  async get_commands(id) {
    await respond(id, "get_commands", {
      commands: [{ name: "bossagent:health", description: "报告 BossAgent 工具声明情况", source: "extension", sourceInfo: basename(extension ?? "bossagent.ts") }],
    });
  },
};

async function handleLine(line) {
  // 顶层 await 不会暂停 stdin 回调；启动门闩必须同时挡住 RPC，才能让 Rust start 保持在途。
  if (scenario === "ready-start-gate") {
    const release = join(agentDir, "mock-start-release");
    while (!existsSync(release)) await sleep(10);
  }
  let msg;
  try {
    msg = JSON.parse(line);
  } catch (e) {
    await emit({ type: "response", command: "parse", success: false, error: `Invalid JSON: ${e.message}` });
    return;
  }
  if (msg.type === "response") return; // Pi 不处理响应记录
  const handler = commands[msg.type];
  if (!handler) {
    if (msg.id !== undefined) await respondErr(msg.id, String(msg.type), `Unknown command: ${msg.type}`);
    return;
  }
  try {
    await handler(msg.id, msg);
  } catch (e) {
    err(`handler ${msg.type} failed: ${e.stack ?? e}`);
    if (msg.id !== undefined) await respondErr(msg.id, String(msg.type), `handler failed: ${e.message}`);
  }
}

// ---------- 分帧 ----------
let buf = Buffer.alloc(0);
// 不调用 setEncoding：chunk 保持 Buffer，按字节切分（与 Pi 的严格 LF 分帧一致）
process.stdin.on("data", (chunk) => {
  buf = Buffer.concat([buf, chunk]);
  let idx;
  while ((idx = buf.indexOf(0x0a)) >= 0) {
    const line = buf.subarray(0, idx);
    buf = buf.subarray(idx + 1);
    let s = line.toString("utf8");
    if (s.endsWith("\r")) s = s.slice(0, -1);
    if (!s.trim()) continue;
    handleLine(s);
  }
});
process.stdin.on("end", async () => {
  err("stdin closed; exiting");
  if (scenario === "ready-stop-gate") await waitForGate("stop");
  process.exit(0);
});

// ---------- 启动 ----------
if (scenario === "exit") {
  err("scenario=exit: exiting with code 3");
  process.exit(3);
}
if (!sessionDir) {
  err("missing --session-dir");
  process.exit(2);
}
if (currentFile) {
  // --session：恢复该文件的 id 与最新名称（与 Pi 一致）
  const { id, name } = readSessionName(currentFile);
  if (id) sessionId = id;
  sessionName = name;
}
err(`ready scenario=${scenario} cwd=${cwd} tools=${toolsPattern} model=${modelArg ?? "-"}`);
if (scenario === "ready-start-gate") await waitForGate("start");
