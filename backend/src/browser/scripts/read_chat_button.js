// bossagent:read_chat_button ✱ —— 只读：详情面板里「立即沟通」按钮的文案 / 可用性（只读，不点）。
// alreadyGreeted = 文案是「继续沟通 / 已沟通 / 聊过」之一；candidates 为候选选择器命中数。
(function () {
  const txt = (el) => (el && el.innerText ? el.innerText : '').replace(/\s+/g, ' ').trim();
  const visible = (el) => {
    if (!el) return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  const scope = document.querySelector('.job-detail-container') || document.querySelector('.job-detail') || document;
  const SELECTORS = [
    '.job-detail-container .btn-startchat',
    '.btn-startchat',
    "a[ka*='startchat']",
    "a[ka*='continue']",
    '.btn-continue',
    '.job-detail-container .op-btn',
    '.job-detail-container a.btn',
    '.job-detail-container .btn',
  ];
  const GREETED = /^(继续沟通|已沟通|聊过|继续聊)/;
  const candidates = {};
  let btn = null;
  let selector = null;
  for (const sel of SELECTORS) {
    const list = scope.querySelectorAll(sel);
    candidates[sel] = list.length;
    if (!btn) {
      for (const el of list) {
        if (visible(el)) {
          btn = el;
          selector = sel;
          break;
        }
      }
    }
  }
  if (!btn) {
    const nodes = scope.querySelectorAll('a, button, span, div');
    for (const node of nodes) {
      const s = txt(node);
      if (s && s.length <= 8 && (s === '立即沟通' || GREETED.test(s)) && visible(node)) {
        btn = node;
        selector = 'text:' + s;
        break;
      }
    }
  }
  const text = txt(btn);
  const disabled = !btn || btn.disabled === true || btn.getAttribute('aria-disabled') === 'true' || /\b(disabled|is-disabled)\b/.test(btn.className || '');
  return {
    found: !!btn,
    selector: selector,
    text: text,
    ka: btn ? btn.getAttribute('ka') : null,
    href: btn ? (btn.getAttribute('href') || null) : null,
    disabled: disabled,
    visible: visible(btn),
    alreadyGreeted: GREETED.test(text),
    candidates: candidates,
  };
})();
