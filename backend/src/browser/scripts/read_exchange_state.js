// bossagent:read_exchange_state ✱ —— 只读：当前打开的会话里「换微信」按钮与交换微信卡片的数量（只读，不点）。
// cards 取选择器命中与「交换微信」文案消息条目数的较大值；button_* 是换微信按钮（textCandidates 为按文本兜底）。
(function () {
  const txt = (el) => (el && el.innerText ? el.innerText : '').replace(/\s+/g, ' ').trim();
  const visible = (el) => {
    if (!el) return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  const CARD_SELECTORS = ['.exchange-card', '[class*="exchange-card"]', '[class*="exchange-wechat"]', '.exchange-wechat-card', '[class*="card"][class*="wechat"]'];
  const BUTTON_SELECTORS = ['.btn-exchange', "[ka*='exchange']", '.exchange-btn', 'button[class*="exchange"]', 'a[class*="exchange"]', '.chat-op .exchange'];
  const TOOLTIP_SELECTORS = ['.exchange-tooltip', '[class*="exchange-tooltip"]', '[class*="exchange"] [class*="tooltip"]'];
  const ITEM_SELECTORS = ['.message-item', '[class*="message-item"]', '[class*="message-list"] > li'];
  const cardCandidates = {};
  let selectorCards = 0;
  CARD_SELECTORS.forEach((s) => {
    const n = document.querySelectorAll(s).length;
    cardCandidates[s] = n;
    if (n > selectorCards) selectorCards = n;
  });
  const items = document.querySelectorAll(ITEM_SELECTORS.join(','));
  let textCards = 0;
  for (const item of items) {
    const s = txt(item);
    if (s && s.length < 200 && /交换微信|已交换微信|微信互换|交换微信号/.test(s)) textCards += 1;
  }
  const buttonCandidates = {};
  let btn = null;
  let buttonSelector = null;
  for (const sel of BUTTON_SELECTORS) {
    const list = document.querySelectorAll(sel);
    buttonCandidates[sel] = list.length;
    if (!btn) {
      for (const el of list) {
        if (visible(el)) {
          btn = el;
          buttonSelector = sel;
          break;
        }
      }
    }
  }
  let byText = false;
  if (!btn) {
    const nodes = document.querySelectorAll('button, a, span, div');
    for (const node of nodes) {
      if (txt(node) === '换微信' && visible(node)) {
        btn = node;
        buttonSelector = 'text:换微信';
        byText = true;
        break;
      }
    }
  }
  const buttonEnabled = !!btn && btn.getAttribute('aria-disabled') !== 'true' && !/\b(disabled|is-disabled)\b/.test(btn.className || '');
  return {
    cards: Math.max(selectorCards, textCards),
    selectorCards: selectorCards,
    textCards: textCards,
    cardCandidates: cardCandidates,
    button_present: !!btn,
    button_enabled: buttonEnabled,
    button_text: txt(btn).slice(0, 30),
    button_selector: buttonSelector,
    button_by_text: byText,
    buttonCandidates: buttonCandidates,
    tooltip: !!document.querySelector(TOOLTIP_SELECTORS.join(',')),
    messageItems: items.length,
  };
})();
