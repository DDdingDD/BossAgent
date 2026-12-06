// bossagent:read_chat_button ✱ —— 只读：详情面板里「立即沟通」按钮的文案 / 可用性（只读，不点）。
// alreadyGreeted = 文案是「继续沟通 / 已沟通 / 聊过」之一；candidates 为候选选择器命中数。
// clickSelector = 供 click_center 精确定位同一个按钮的选择器：给命中的元素打 data-bossagent-chat 标记（不改页面可见内容），
// 选择器命中与文本兜底命中的都给；调用方只按这个标记定位，不按文本在整页里模糊找。
(function () {
  const txt = (el) => (el && el.innerText ? el.innerText : '').replace(/\s+/g, ' ').trim();
  const visible = (el) => {
    if (!el) return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  // 上一次（探针 / 之前的尝试）留在旧节点上的标记先清掉，避免点到已被替换的按钮
  Array.prototype.forEach.call(document.querySelectorAll('[data-bossagent-chat]'), (el) => { el.removeAttribute('data-bossagent-chat'); });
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
  if (btn) btn.setAttribute('data-bossagent-chat', '1');
  return {
    found: !!btn,
    selector: selector,
    clickSelector: btn ? '[data-bossagent-chat="1"]' : null,
    text: text,
    ka: btn ? btn.getAttribute('ka') : null,
    href: btn ? (btn.getAttribute('href') || null) : null,
    disabled: disabled,
    visible: visible(btn),
    alreadyGreeted: GREETED.test(text),
    candidates: candidates,
  };
})();
