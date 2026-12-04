// 助手消息的 Markdown 渲染：GFM 表格 / 任务列表；链接经 target=_blank 交给 Electron openExternal。
// 档案项引用 `[P-n]` 先改写成应用内链接 `bossagent:profile/<id>`（agent/profileRefs.ts）：点击由消息列表委托处理，
// 切到档案页定位；react-markdown 默认会剥掉未知 scheme，这里只对它放行。

import { useTranslation } from 'react-i18next';
import ReactMarkdown, { defaultUrlTransform } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { PROFILE_REF_SCHEME, isProfileRefHref, linkProfileRefs } from '../agent/profileRefs';

interface MarkdownViewProps {
  text: string;
  className?: string;
}

/** 只放行应用内档案链接，其余（含 `javascript:`）仍由 react-markdown 默认规则过滤。 */
function urlTransform(url: string): string {
  return url.startsWith(PROFILE_REF_SCHEME) ? url : defaultUrlTransform(url);
}

export function MarkdownView({ text, className }: MarkdownViewProps) {
  const { t } = useTranslation();
  return (
    <div className={`markdown-body ${className ?? ''}`}>
      <ReactMarkdown
        remarkPlugins={[remarkGfm]}
        urlTransform={urlTransform}
        components={{
          a: ({ href, children }) =>
            isProfileRefHref(href) ? (
              <a
                href={href}
                onClick={(event) => event.preventDefault()}
                className="font-mono text-accent underline decoration-accent/40 underline-offset-2 hover:text-accent-hover"
                title={t('resume.focus.locate')}
              >
                {children}
              </a>
            ) : (
              <a href={href} target="_blank" rel="noreferrer">
                {children}
              </a>
            ),
        }}
      >
        {linkProfileRefs(text)}
      </ReactMarkdown>
    </div>
  );
}
