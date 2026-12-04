// 档案项引用 `[P-n]`（get_profile 返回的 ref，resume-match 技能约定的唯一写法）在对话里的可点击定位：
// 渲染前把 Markdown 正文中的 `[P-n]` 改写成应用内链接 `bossagent:profile/<id>`，由消息列表委托点击 → 切到档案页定位。
// 代码块 / 行内代码 / 已是链接的引用不改写（纯函数，Vitest 在 node 环境直接测试）。

/** 应用内链接前缀（自定义 scheme，MarkdownView 的 urlTransform 只放行它）。 */
export const PROFILE_REF_SCHEME = 'bossagent:profile/';

const REF_TEXT = /^\[P-(\d+)\]$/;
const REF_HREF = /^bossagent:profile\/(\d+)(?:[?#].*)?$/;
/** 待改写的引用：后面不是 `(`（已是链接）或 `[`（引用式链接）。 */
const REF_CANDIDATE = /\[P-(\d+)\](?![([])/g;
const FENCE = /^\s{0,3}(```|~~~)/;
const INLINE_CODE = /(`[^`]*`)/;

/** `[P-12]` → 12；不是该写法 → null。 */
export function parseProfileRef(text: string): number | null {
  const match = REF_TEXT.exec(text.trim());
  return match ? Number(match[1]) : null;
}

/** 应用内链接 `bossagent:profile/12` → 12；不是该链接 → null。 */
export function profileRefFromHref(href: string): number | null {
  const match = REF_HREF.exec(href);
  return match ? Number(match[1]) : null;
}

export function isProfileRefHref(href: string | undefined): boolean {
  return href !== undefined && profileRefFromHref(href) !== null;
}

function linkLine(line: string): string {
  // 奇数下标是行内代码片段，原样保留
  return line
    .split(INLINE_CODE)
    .map((part, index) => (index % 2 === 1 ? part : part.replace(REF_CANDIDATE, (_, id: string) => `[P-${id}](${PROFILE_REF_SCHEME}${id})`)))
    .join('');
}

/** 把正文里的 `[P-n]` 改写成 `[P-n](bossagent:profile/n)`；围栏代码块整段跳过。 */
export function linkProfileRefs(markdown: string): string {
  let fenced = false;
  return markdown
    .split('\n')
    .map((line) => {
      if (FENCE.test(line)) {
        fenced = !fenced;
        return line;
      }
      return fenced ? line : linkLine(line);
    })
    .join('\n');
}
