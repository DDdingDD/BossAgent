// bossagent:type_and_send_chat ✱ —— 页面消息通道的写脚本（只在尝试点 message_send_click 之后执行）：把 text 逐字写入当前会话的
// 输入框，再点击「发送」。参数：[text, sendSelector?, timeoutMs]。sendSelector 是 wait_for_chat_input 找到的发送按钮选择器
// （`text:发送` 表示按文本找），为空或命中不到时按「发送」文本兜底。
// 返回 { sent: true } / { sent: false, reason }；输入框与发送按钮的候选选择器未在真实页面验证（✱），返回值不含正文与页面文本。
(function (args, done) {
  const text = String(args[0] || '');
  const sendSelector = args[1] ? String(args[1]) : '';
  const timeoutMs = Number(args[2]) || 10000;
  const INPUTS = ['.chat-input', '.chat-input[contenteditable]', '[contenteditable="true"]', '.input-wrap [contenteditable]', 'textarea.chat-input', '#chat-input'];
  const txt = (el) => (el && el.innerText ? el.innerText : '').replace(/\s+/g, ' ').trim();
  const visible = (el) => {
    if (!el) return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  let finished = false;
  let deadline = null;
  const finish = (value) => {
    if (finished) return;
    finished = true;
    clearTimeout(deadline);
    done(value);
  };
  const byText = (wanted) => {
    const nodes = document.querySelectorAll('button, a, span, div');
    for (const node of nodes) {
      if (txt(node) === wanted && visible(node)) return node;
    }
    return null;
  };
  const findInput = () => {
    for (const sel of INPUTS) {
      const el = document.querySelector(sel);
      if (el && visible(el)) return el;
    }
    return null;
  };
  const findSend = () => {
    if (sendSelector) {
      if (sendSelector.indexOf('text:') === 0) {
        const el = byText(sendSelector.slice(5));
        if (el) return el;
      } else {
        for (const el of document.querySelectorAll(sendSelector)) {
          if (visible(el)) return el;
        }
      }
    }
    return byText('发送');
  };
  const valueOf = (input) => (input.isContentEditable ? input.innerText : input.value);
  const run = async () => {
    const input = findInput();
    if (!input) return finish({ sent: false, reason: 'input_not_found' });
    // 清掉输入框里可能已有的草稿，光标回到开头
    input.focus();
    if (input.isContentEditable) {
      input.innerText = '';
    } else {
      input.value = '';
    }
    input.focus();
    input.dispatchEvent(new Event('input', { bubbles: true }));
    const chars = Array.from(text);
    // 逐字输入、人类化间隔；总输入时长封顶约 6 s（留出余量给点击与脚本期限）
    const gap = Math.min(80, Math.max(15, Math.floor(6000 / Math.max(chars.length, 1))));
    for (const ch of chars) {
      if (finished) return;
      if (input.isContentEditable) {
        document.execCommand('insertText', false, ch);
      } else {
        input.value += ch;
      }
      await sleep(gap);
    }
    if (finished) return;
    if (valueOf(input).replace(/\s+$/, '') !== text) return finish({ sent: false, reason: 'text_mismatch' });
    input.dispatchEvent(new Event('input', { bubbles: true }));
    const send = findSend();
    if (!send) return finish({ sent: false, reason: 'send_not_found' });
    await sleep(200);
    if (finished) return;
    send.click();
    finish({ sent: true });
  };
  deadline = setTimeout(() => finish({ sent: false, reason: 'timeout' }), timeoutMs);
  run().catch(() => finish({ sent: false, reason: 'error' }));
})(Array.prototype.slice.call(arguments, 0, -1), arguments[arguments.length - 1]);
