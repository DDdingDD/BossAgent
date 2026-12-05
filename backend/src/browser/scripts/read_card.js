// bossagent:read_card —— 只读：岗位卡片字段（参数：[encryptJobId]）；薪资里的私有区数字（U+E030–U+E039）解码为 0–9。
(function (args) {
  const id = String(args[0] || '');
  const txt = (el) => (el && el.innerText ? el.innerText : '').replace(/\s+/g, ' ').trim();
  const decodeSalary = (text) => (text || '').replace(/[\uE030-\uE039]/g, (ch) => String(ch.charCodeAt(0) - 0xE030));
  const el = document.querySelector("a[href*='/job_detail/" + id + "']") || (id ? document.querySelector("a[href*='" + id + "']") : null);
  if (!el) return { found: false };
  let card = el.closest('li.job-card-wrapper') || el.parentElement;
  for (let i = 0; i < 6 && card && !card.querySelector('.job-name'); i += 1) card = card.parentElement;
  const field = (sel) => (card ? txt(card.querySelector(sel)) : '');
  return {
    found: true,
    href: el.href || el.getAttribute('href') || null,
    title: field('.job-name') || txt(el).slice(0, 60),
    company: field('.company-name'),
    salary: decodeSalary(field('.salary')),
    area: field('.job-area'),
    tagCount: card ? card.querySelectorAll('.tag-list li, .tag-list span').length : 0,
  };
})(arguments);
