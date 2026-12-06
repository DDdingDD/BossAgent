// 面试回合标记解析（PRD §3.8；ARCH §5.5、§6.6；ADR-030）。
//
// Agent 扮演面试官时按 mock-interview 技能在消息里打标记。bossagent.ts 的 message_end 钩子用 parseInterviewTurn
// 把一条助手消息拆成带类型的段落，再 pi.appendEntry("bossagent.interview_turn", …) 交给 Rust 落库（条目不进模型上下文）。
// 纯 ESM、零依赖：随包扩展与测试里的 mock Pi 导入的是同一个文件；用例见 interview-turn.test.mjs。

/** 回合条目的自定义类型；与 Rust `agent::events::INTERVIEW_TURN_ENTRY` 一致。 */
export const INTERVIEW_TURN_ENTRY = "bossagent.interview_turn";

/** 消息里可能出现的标记：`【第N题】`（N 为 1–3 位数字）开启一道题，其余开启同题的一段话。 */
const MARKER = /【第(\d{1,3})题】|【追问】|【提示】|【点评】/g;

/** 固定文字标记 → 段落类型。 */
const KINDS = new Map([
  ['【追问】', 'followup'],
  ['【提示】', 'hint'],
  ['【点评】', 'summary'],
]);

/**
 * 把一条面试官消息拆成回合条目；没有任何标记（或不是字符串、只有空白）→ null，调用方把它当普通助手文本。
 * 返回 `{ version: 1, text, segments }`：`text` 是规范化（换行统一为 \n、去首尾空白）后的全文；
 * 每个标记开启一段、到下一个标记为止，首个标记之前的非空文本是 `summary`，正文为空的段丢弃。
 * `segments[i] = { kind, text, question_no? }`，只有 `question` 段带标记里的题号。
 */
export function parseInterviewTurn(raw) {
  if (typeof raw !== 'string') return null;
  const text = raw.replace(/\r\n?/g, '\n').trim();
  const markers = [...text.matchAll(MARKER)];
  if (markers.length === 0) return null;

  const segments = [];
  const push = (kind, body, question_no) => {
    const trimmed = body.trim();
    if (trimmed === '') return;
    segments.push(question_no === undefined ? { kind, text: trimmed } : { kind, text: trimmed, question_no });
  };

  let kind = 'summary';
  let question_no;
  let cursor = 0;
  for (const marker of markers) {
    push(kind, text.slice(cursor, marker.index), question_no);
    const numbered = marker[1] !== undefined;
    kind = numbered ? 'question' : KINDS.get(marker[0]);
    question_no = numbered ? Number(marker[1]) : undefined;
    cursor = marker.index + marker[0].length;
  }
  push(kind, text.slice(cursor), question_no);
  return segments.length > 0 ? { version: 1, text, segments } : null;
}
