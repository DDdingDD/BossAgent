// bossagent:read_last_outgoing ✱ —— 只读：当前打开会话里最后一条本人发出的消息（按「本人」标记类名识别）。
// 返回 text（调用方只上报长度，不入日志 / 报告）与 marker（命中的本人标记选择器）。
(function () {
  const txt = (el) => (el && el.innerText ? el.innerText : '').replace(/\s+/g, ' ').trim();
  const ITEM_SELECTORS = ['.message-item', '[class*="message-item"]', '[class*="message-list"] > li', '.chat-message-item', '.message-content'];
  const OWN_MARKERS = ['.item-myself', '.myself', '[class*="myself"]', '[class*="self"]', '[class*="right"]', '.is-me', '[data-self="true"]'];
  const TEXT_SELECTORS = ['.message-text', '.text', '.content', '[class*="text"]'];
  const candidates = {};
  let items = [];
  for (const sel of ITEM_SELECTORS) {
    const found = document.querySelectorAll(sel);
    candidates[sel] = found.length;
    if (found.length && !items.length) items = Array.prototype.slice.call(found);
  }
  let last = null;
  let marker = null;
  for (let i = items.length - 1; i >= 0; i -= 1) {
    const item = items[i];
    for (const m of OWN_MARKERS) {
      if (item.matches(m) || item.querySelector(m)) {
        last = item;
        marker = m;
        break;
      }
    }
    if (last) break;
  }
  const textEl = last ? (last.querySelector(TEXT_SELECTORS.join(',')) || last) : null;
  return {
    found: !!last,
    text: textEl ? txt(textEl) : null,
    marker: marker,
    count: items.length,
    candidates: candidates,
  };
})();
