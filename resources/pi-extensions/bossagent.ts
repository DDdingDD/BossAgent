/**
 * BossAgent 随包 Pi 扩展（ARCH §5.5、§6.3、ADR-021）。
 *
 * 由 Rust 以 `-e <资源目录>/pi-extensions/bossagent.ts` 显式加载：命令行扩展，不依赖项目信任。
 * 只做两件事：
 *   1. `resources_discover`：把 `<资源目录>/skills` 贡献给 Pi（M1 起放入技能；目录缺失则不贡献）。
 *   2. `/bossagent:health`：把 Pi 实际声明的工具清单追加为 `bossagent.health` 自定义条目，Rust 侧据此
 *      核对"只声明 `mcp__bossagent__*`、无内置工具与 `tool_search`"（§14.1 验证项 #4）。
 *
 * 不处理 `project_trust`（信任由 `--approve` 一次性决定，不写 trust.json）、不注册工具、不调用 `pi.exec`。
 * 本扩展运行在 Pi 进程内，只能看到方向作用域的 `BOSSAGENT_AGENT_TOKEN`，绝无运行时令牌（§8.6）。
 */
import { existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { getAgentDir, VERSION, type ExtensionAPI } from "@earendil-works/pi-coding-agent";

/** 自定义条目类型；与 Rust `agent::events::HEALTH_ENTRY` 一致。 */
export const HEALTH_ENTRY = "bossagent.health";

/** `<资源目录>/skills`（本文件位于 `<资源目录>/pi-extensions/`）。 */
const skillsDir = join(dirname(fileURLToPath(import.meta.url)), "..", "skills");

export default function (pi: ExtensionAPI) {
	pi.on("resources_discover", () => {
		// 目录不存在时不贡献路径，避免 Pi 产生 "skill path does not exist" 诊断
		return existsSync(skillsDir) ? { skillPaths: [skillsDir] } : {};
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
