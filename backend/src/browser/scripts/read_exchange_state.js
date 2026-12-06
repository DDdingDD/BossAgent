// bossagent:read_exchange_state ✱ —— 只读：当前打开的会话里「换微信」按钮与交换微信卡片的数量（只读，不点）。
// cards 是权威卡片数，只取结构选择器命中的最大值；普通消息文本仅留在 textCards 诊断，绝不计入 cards。
// button_* 是换微信按钮（button_by_text 为按文本兜底）。clickSelector 只指向 data-bossagent-exchange 标记，
// 供 click_center 精确定位同一个按钮（标记不改页面可见内容）；调用方不按文本在整页里模糊找。
// 按钮与卡片只在可靠聊天区域内找（CHAT_SCOPES 的首个命中）。没有聊天区域时显式返回 cards=null、
// cardsReadable=false、scopeSelector=null，绝不退回 document 把零命中伪装成权威 0。选择器均未在真实页面验证。
(function () {
  const txt = (el) => (el && el.innerText ? el.innerText : '').replace(/\s+/g, ' ').trim();
  const visible = (el) => {
    if (!el) return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  // 上一次（探针 / 之前的尝试）留在旧节点上的标记先清掉，避免点到已被替换的按钮
  Array.prototype.forEach.call(document.querySelectorAll('[data-bossagent-exchange]'), (el) => { el.removeAttribute('data-bossagent-exchange'); });
  const CHAT_SCOPES = ['.chat-conversation', '.chat-content', '.chat-main', '.chat-box', '.geek-chat', '#chat', '[class*="chat-container"]', '[class*="chat-wrap"]'];
  let scope = null;
  let scopeSelector = null;
  for (const sel of CHAT_SCOPES) {
    const el = document.querySelector(sel);
    if (el) {
      scope = el;
      scopeSelector = sel;
      break;
    }
  }
  if (!scope) {
    return {
      cards: null,
      cardsReadable: false,
      selectorCards: null,
      textCards: 0,
      cardCandidates: {},
      button_present: false,
      button_enabled: false,
      button_text: '',
      button_selector: null,
      button_by_text: false,
      buttonCandidates: {},
      clickSelector: null,
      tooltip: false,
      messageItems: 0,
      scopeSelector: null,
      reason: 'chat_scope_not_found',
    };
  }
  const CARD_SELECTORS = ['.exchange-card', '[class*="exchange-card"]', '[class*="exchange-wechat"]', '.exchange-wechat-card', '[class*="card"][class*="wechat"]'];
  const BUTTON_SELECTORS = ['.btn-exchange', "[ka*='exchange']", '.exchange-btn', 'button[class*="exchange"]', 'a[class*="exchange"]', '.chat-op .exchange'];
  const TOOLTIP_SELECTORS = ['.exchange-tooltip', '[class*="exchange-tooltip"]', '[class*="exchange"] [class*="tooltip"]'];
  const ITEM_SELECTORS = ['.message-item', '[class*="message-item"]', '[class*="message-list"] > li'];
  const cardCandidates = {};
  let selectorCards = 0;
  CARD_SELECTORS.forEach((s) => {
    const n = scope.querySelectorAll(s).length;
    cardCandidates[s] = n;
    if (n > selectorCards) selectorCards = n;
  });
  const items = scope.querySelectorAll(ITEM_SELECTORS.join(','));
  let textCards = 0;
  for (const item of items) {
    const s = txt(item);
    if (s && s.length < 200 && /交换微信|已交换微信|微信互换|交换微信号/.test(s)) textCards += 1;
  }
  const buttonCandidates = {};
  let btn = null;
  let buttonSelector = null;
  for (const sel of BUTTON_SELECTORS) {
    const list = scope.querySelectorAll(sel);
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
    // 文本兜底只在聊天区域内按整段文案精确匹配，不在整页里找
    const nodes = scope.querySelectorAll('button, a, span, div');
    for (const node of nodes) {
      if (txt(node) === '换微信' && visible(node)) {
        btn = node;
        buttonSelector = 'text:换微信';
        byText = true;
        break;
      }
    }
  }
  const buttonEnabled =
    !!btn && btn.disabled !== true && btn.getAttribute('aria-disabled') !== 'true' && !/\b(disabled|is-disabled)\b/.test(btn.className || '');
  if (btn) btn.setAttribute('data-bossagent-exchange', '1');
  return {
    cards: selectorCards,
    cardsReadable: true,
    selectorCards: selectorCards,
    textCards: textCards,
    cardCandidates: cardCandidates,
    button_present: !!btn,
    button_enabled: buttonEnabled,
    button_text: txt(btn).slice(0, 30),
    button_selector: buttonSelector,
    button_by_text: byText,
    buttonCandidates: buttonCandidates,
    clickSelector: btn ? '[data-bossagent-exchange="1"]' : null,
    tooltip: !!scope.querySelector(TOOLTIP_SELECTORS.join(',')),
    messageItems: items.length,
    scopeSelector: scopeSelector,
  };
})();
