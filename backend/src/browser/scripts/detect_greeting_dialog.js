// bossagent:detect_greeting_dialog ✱ —— 只读：点「立即沟通」后是否弹出招呼语弹窗，并给出弹窗内「发送」按钮的定位选择器。
// 参数：[timeoutMs]。出现可见弹窗且其中有文案恰为「发送」的按钮 → present=true、selector=该按钮的选择器（限定在弹窗容器内，
// 调用方据此用 Actions 点击，按平台默认招呼语发送）；有弹窗但没找到按钮 → present=true、selector=null；没有弹窗 → present=false。
// 候选选择器未在真实页面验证，candidates 供只读探针结论固化；返回值不含任何页面文本。
(function (args, done) {
  const timeoutMs = Number(args[0]) || 3000;
  const DIALOGS = ['.dialog-wrap', '.dialog-container', '.greet-dialog', '[class*="greet-dialog"]', '[class*="greet"]', '[role="dialog"]', '.modal', '[class*="dialog"]'];
  const BUTTONS = ['.btn-sure', '.btn-primary', '.btn-submit', '.btn', 'button', 'a.btn', 'a'];
  const txt = (el) => (el && el.innerText ? el.innerText : '').replace(/\s+/g, ' ').trim();
  const visible = (el) => {
    if (!el) return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  const query = () => {
    const candidates = {};
    let dialog = null;
    let dialogSelector = null;
    for (const sel of DIALOGS) {
      const list = document.querySelectorAll(sel);
      candidates[sel] = list.length;
      if (!dialog) {
        for (const el of list) {
          if (visible(el)) {
            dialog = el;
            dialogSelector = sel;
            break;
          }
        }
      }
    }
    if (!dialog) return { present: false, selector: null, candidates: candidates };
    let buttonSelector = null;
    for (const sel of BUTTONS) {
      if (buttonSelector) break;
      for (const el of dialog.querySelectorAll(sel)) {
        if (visible(el) && txt(el) === '发送') {
          buttonSelector = dialogSelector + ' ' + sel;
          break;
        }
      }
    }
    return { present: true, selector: buttonSelector, candidates: candidates };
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
