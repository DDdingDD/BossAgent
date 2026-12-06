// bossagent:detect_greeting_dialog ✱ —— 只读：点「立即沟通」后是否弹出招呼语弹窗，并标记弹窗内精确的「发送」元素。
// 参数：[timeoutMs]。出现可见弹窗且其中有规范化文案恰为「发送」的可见元素 → 给它打
// data-bossagent-greeting-send=1，present=true、selector="[data-bossagent-greeting-send=\"1\"]"；selector 绝不返回
// 弹层 / 按钮的泛化拼接选择器。有弹窗但没找到精确「发送」→ present=true、selector=null；没有弹窗 → present=false。
// 每次查询先清理旧标记，避免点击已被替换的节点。候选选择器未在真实页面验证，candidates 只供只读诊断；返回值不含页面文本。
(function (args, done) {
  const timeoutMs = Number(args[0]) || 3000;
  const DIALOGS = ['.dialog-wrap', '.dialog-container', '.greet-dialog', '[class*="greet-dialog"]', '[class*="greet"]', '[role="dialog"]', '.modal', '[class*="dialog"]'];
  const BUTTONS = ['.btn-sure', '.btn-primary', '.btn-submit', '.btn', 'button', 'a.btn', 'a'];
  const MARK = 'data-bossagent-greeting-send';
  const MARK_SELECTOR = '[data-bossagent-greeting-send="1"]';
  const txt = (el) => (el && el.innerText ? el.innerText : '').replace(/\s+/g, ' ').trim();
  const visible = (el) => {
    if (!el) return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  const query = () => {
    Array.prototype.forEach.call(document.querySelectorAll('[' + MARK + ']'), (el) => { el.removeAttribute(MARK); });
    const candidates = {};
    let dialog = null;
    for (const sel of DIALOGS) {
      const list = document.querySelectorAll(sel);
      candidates[sel] = list.length;
      if (!dialog) {
        for (const el of list) {
          if (visible(el)) {
            dialog = el;
            break;
          }
        }
      }
    }
    if (!dialog) return { present: false, selector: null, candidates: candidates };
    for (const sel of BUTTONS) {
      for (const el of dialog.querySelectorAll(sel)) {
        if (visible(el) && txt(el) === '发送') {
          el.setAttribute(MARK, '1');
          return { present: true, selector: MARK_SELECTOR, candidates: candidates };
        }
      }
    }
    return { present: true, selector: null, candidates: candidates };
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
    if (q.selector) finish(q);
  });
  observer.observe(document.body || document.documentElement, { childList: true, subtree: true });
  timer = setTimeout(() => finish(query()), timeoutMs);
  const immediate = query();
  if (immediate.selector) finish(immediate);
})(Array.prototype.slice.call(arguments, 0, -1), arguments[arguments.length - 1]);
