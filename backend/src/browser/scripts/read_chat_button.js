// bossagent:read_chat_button ✱ —— 只读：详情面板里「立即沟通」按钮的文案 / 可用性（只读，不点）。
// 泛化选择器只贡献 candidates 诊断，不能凭结构命中就认定按钮。只有可见元素的规范化文案精确等于「立即沟通」或明确的
// 已沟通文案（继续沟通 / 已沟通 / 聊过 / 继续聊）才可标记；其它文案保持 found=false、clickSelector=null。
// clickSelector 只指向 data-bossagent-chat 标记，供 click_center 定位同一个元素（标记不改页面可见内容）；
// alreadyGreeted 仅是诊断，Rust 调用方会独立按 text 分类，不信任此布尔值。选择器均未在真实页面验证。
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
  const PRECISE_SELECTORS = [
    '.job-detail-container .btn-startchat',
    '.btn-startchat',
    "a[ka*='startchat']",
    "a[ka*='continue']",
    '.btn-continue',
  ];
  const DIAGNOSTIC_SELECTORS = [
    '.job-detail-container .op-btn',
    '.job-detail-container a.btn',
    '.job-detail-container .btn',
  ];
  const SELECTORS = PRECISE_SELECTORS.concat(DIAGNOSTIC_SELECTORS);
  const GREETED = ['继续沟通', '已沟通', '聊过', '继续聊'];
  const ACTIONABLE = ['立即沟通'].concat(GREETED);
  const candidates = {};
  let btn = null;
  let selector = null;
  for (const sel of SELECTORS) {
    const list = scope.querySelectorAll(sel);
    candidates[sel] = list.length;
    // 泛化选择器只诊断；精确结构命中也必须有精确动作文案才可标记。
    if (!btn && PRECISE_SELECTORS.indexOf(sel) !== -1) {
      for (const el of list) {
        if (visible(el) && ACTIONABLE.indexOf(txt(el)) !== -1) {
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
      if (ACTIONABLE.indexOf(s) !== -1 && visible(node)) {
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
    alreadyGreeted: GREETED.indexOf(text) !== -1,
    candidates: candidates,
  };
})();
