// bossagent:dom_click —— W3C Actions 点击失败时的回退：对同一目标直接调 DOM click()（审计记 fallback_click=true）。
// 参数：[target]，形状同 click_center。
(function (args) {
  const t = args[0] || {};
  const byJobId = (id) => document.querySelector("a[href*='/job_detail/" + id + "']") || document.querySelector("a[href*='" + id + "']");
  const bySelector = (list) => {
    const sels = Array.isArray(list) ? list : [list];
    for (const sel of sels) {
      const el = document.querySelector(sel);
      if (el) return el;
    }
    return null;
  };
  const byText = (text) => {
    if (!text) return null;
    const nodes = document.querySelectorAll('a, button, [role="button"], span, div, li');
    for (const node of nodes) {
      const s = (node.innerText || '').replace(/\s+/g, ' ').trim();
      if (s === text) return node;
    }
    return null;
  };
  let el = null;
  if (t.encryptJobId) el = byJobId(String(t.encryptJobId));
  if (!el && t.selector) el = bySelector(t.selector);
  if (!el && t.text) el = byText(String(t.text));
  if (!el) return { clicked: false };
  el.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' });
  el.click();
  return { clicked: true };
})(arguments);
