/**
 * BossAgent 随包 Pi 扩展（ARCH §5.5、§6.3、ADR-021）。
 *
 * 由 Rust 以 `-e <资源目录>/pi-extensions/bossagent.ts` 显式加载：命令行扩展，不依赖项目信任。
 * 做三件事：
 *   1. `resources_discover`：把 `<资源目录>/skills` 贡献给 Pi（`/skill:<name>` 命令与诊断可见；目录缺失则不贡献）。
 *   2. `before_agent_start`：Pi 只在启用 `read` / `bash` 时才把技能放进系统提示（让模型自己去读文件），
 *      而本应用只给 Pi `mcp__bossagent__*` 工具——所以这里把随包技能正文内联进系统提示的
 *      `bossagent_skills` 段。只内联 `<资源目录>/skills`，不含用户全局 `~/.agents/skills`。
 *   3. `/bossagent:health`：把 Pi 实际声明的工具清单追加为 `bossagent.health` 自定义条目，Rust 侧据此
 *      核对"只声明 `mcp__bossagent__*`、无内置工具与 `tool_search`"（§14.1 验证项 #4）。
 *   4. `message_end`：面试官（助手）消息带 mock-interview 技能的标记时，用 `interview-turn.mjs` 拆成段落，
 *      追加为 `bossagent.interview_turn` 自定义条目（不进模型上下文）；Rust 侧据此把问答落库（§6.6、ADR-030）。
 *
 * 不处理 `project_trust`（信任由 `--approve` 一次性决定，不写 trust.json）、不注册工具、不调用 `pi.exec`。
 * 本扩展运行在 Pi 进程内，只能看到方向作用域的 `BOSSAGENT_AGENT_TOKEN`，绝无运行时令牌（§8.6）。
 */
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { getAgentDir, VERSION, type ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { INTERVIEW_TURN_ENTRY, parseInterviewTurn } from "./interview-turn.mjs";

/** 自定义条目类型；与 Rust `agent::events::HEALTH_ENTRY` 一致。 */
export const HEALTH_ENTRY = "bossagent.health";

/** 系统提示自定义段名；Pi 包装为 `<bossagent_skills>…</bossagent_skills>`，段内容变化时才会重发。 */
export const SKILLS_SECTION = "bossagent_skills";

/** `<资源目录>/skills`（本文件位于 `<资源目录>/pi-extensions/`）。 */
const skillsDir = join(dirname(fileURLToPath(import.meta.url)), "..", "skills");

/** 能读文件的内置工具；启用任一即由 Pi 原生展示技能，不再内联。 */
const SKILL_READERS = ["read", "bash"];

/** 去掉 YAML front-matter，只留正文（CRLF 先规范化）。 */
function stripFrontmatter(raw: string): string {
	const text = raw.replace(/\r\n/g, "\n");
	if (!text.startsWith("---\n")) return text.trim();
	const end = text.indexOf("\n---", 4);
	if (end === -1) return text.trim();
	const bodyStart = text.indexOf("\n", end + 1);
	return bodyStart === -1 ? "" : text.slice(bodyStart + 1).trim();
}

/** 全部随包技能正文，每项包成 `<skill name="目录名">`；目录名即 Pi 认定的技能名。 */
function bundledSkillBodies(): string {
	if (!existsSync(skillsDir)) return "";
	const parts: string[] = [];
	for (const entry of readdirSync(skillsDir, { withFileTypes: true })) {
		if (!entry.isDirectory()) continue;
		const file = join(skillsDir, entry.name, "SKILL.md");
		if (!existsSync(file)) continue;
		parts.push(`<skill name="${entry.name}">\n${stripFrontmatter(readFileSync(file, "utf8"))}\n</skill>`);
	}
	return parts.join("\n\n");
}

/** 助手消息里的纯文本（各文本块按顺序以换行连接）；没有文本块 → 空串。 */
function textOf(content: readonly { type: string; text?: string }[]): string {
	const parts: string[] = [];
	for (const block of content) {
		if (block.type === "text" && typeof block.text === "string") parts.push(block.text);
	}
	return parts.join("\n");
}

export default function (pi: ExtensionAPI) {
	pi.on("resources_discover", () => {
		// 目录不存在时不贡献路径，避免 Pi 产生 "skill path does not exist" 诊断
		return existsSync(skillsDir) ? { skillPaths: [skillsDir] } : {};
	});

	pi.on("before_agent_start", (event) => {
		const options = event.systemPromptOptions;
		if (!options) return;
		const piSurfacesSkills = SKILL_READERS.some((tool) => options.selectedTools?.includes(tool));
		const body = piSurfacesSkills ? "" : bundledSkillBodies();
		if (body) {
			options.sections[SKILLS_SECTION] =
				"The following BossAgent skills are bundled workflows; their full text is inlined below. " +
				`Follow a skill when the task matches its description.\n\n${body}`;
		} else {
			delete options.sections[SKILLS_SECTION];
		}
	});

	pi.on("message_end", (event) => {
		const message = event.message;
		// 只拆完整的面试官消息：被中止 / 出错的半截回合不算题目（Pi 会丢弃它并重新生成）
		if (message.role !== "assistant" || message.stopReason === "aborted" || message.stopReason === "error") return;
		const turn = parseInterviewTurn(textOf(message.content));
		if (turn) pi.appendEntry(INTERVIEW_TURN_ENTRY, turn);
	});

	pi.registerCommand("bossagent:health", {
		description: "记录 BossAgent 当前声明的工具清单（不调用模型）",
		handler: async (_args, ctx) => {
			pi.appendEntry(HEALTH_ENTRY, {
				tools: pi.getActiveTools(),
				model: ctx.model?.id,
				piVersion: VERSION,
				// 自管 agent 目录（PI_CODING_AGENT_DIR）生效的证据；不应是 ~/.pi/agent
				agentDir: getAgentDir(),
			});
		},
	});
}
