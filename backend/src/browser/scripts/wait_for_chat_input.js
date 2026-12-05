// bossagent:wait_for_chat_input ✱ —— 只读：等待聊天页的输入框与发送按钮出现（参数：[timeoutMs]）。
// inputSelector / sendSelector 是首个可见命中；找不到发送按钮时按「发送」文本兜底。candidates 供探针固化。
(function (args, done) {
  const timeoutMs = Number(args[0]) || 8000;
  const INPUTS = ['.chat-input', '.chat-input[contenteditable]', '[contenteditable="true"]', '.input-wrap [contenteditable]', 'textarea.chat-input', '#chat-input'];
  const SENDS = ['.btn-send', 'button.btn-send', '.send-btn', 'button[class*="send"]', 'a[class*="send"]'];
  const txt = (el) => (el && el.innerText ? el.innerText : '').replace(/\s+/g, ' ').trim();
  const visible = (el) => {
    if (!el) return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  const firstVisible = (selectors) => {
    for (const sel of selectors) {
      const el = document.querySelector(sel);
      if (el && visible(el)) return sel;
    }
    return null;
  };
  const query = () => {
    const candidates = {};
    INPUTS.forEach((s) => { candidates[s] = document.querySelectorAll(s).length; });
    SENDS.forEach((s) => { candidates[s] = document.querySelectorAll(s).length; });
    const inputSelector = firstVisible(INPUTS);
    let sendSelector = firstVisible(SENDS);
    if (!sendSelector) {
      const nodes = document.querySelectorAll('button, a, span, div');
      for (const node of nodes) {
        if (txt(node) === '发送' && visible(node)) {
          sendSelector = 'text:发送';
          break;
        }
      }
    }
    return {
      inputFound: !!inputSelector,
      sendFound: !!sendSelector,
      inputSelector: inputSelector,
      sendSelector: sendSelector,
      candidates: candidates,
    };
  };
  let finished = false;
  let timer = null;
  const finish = (value) => {
    if (finished) return;
    finished = true;
    observer.disconnect();
    clearTimeout(timer);
    done(value);
  };
  const observer = new MutationObserver(() => {
    const q = query();
    if (q.inputFound && q.sendFound) finish(Object.assign({ timeout: false }, q));
  });
  observer.observe(document.body || document.documentElement, { childList: true, subtree: true });
  timer = setTimeout(() => finish(Object.assign({ timeout: true }, query())), timeoutMs);
  const immediate = query();
  if (immediate.inputFound && immediate.sendFound) finish(Object.assign({ timeout: false }, immediate));
})(Array.prototype.slice.call(arguments, 0, -1), arguments[arguments.length - 1]);
