// bossagent:scroll_into_view —— 只读：把岗位卡片滚到视口中间（参数：[encryptJobId]）。
(function (args) {
  const id = String(args[0] || '');
  const sel = "a[href*='/job_detail/" + id + "']";
  const el = document.querySelector(sel) || (id ? document.querySelector("a[href*='" + id + "']") : null);
  if (!el) return { ok: false, found: 0 };
  const target = el.closest('li.job-card-wrapper') || el;
  target.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' });
  return { ok: true, found: document.querySelectorAll(sel).length };
})(arguments);
