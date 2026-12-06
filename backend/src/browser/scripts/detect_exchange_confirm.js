// bossagent:detect_exchange_confirm ✱ —— 只读：点「换微信」后是否出现确认弹层，并给出弹层内确认按钮的定位选择器。
// 参数：[timeoutMs]（0 = 只看当前有没有弹层）。出现可见弹层且其中有文案恰为「确定 / 确认 / 同意…」的按钮 → present=true、
// selector=该按钮的选择器（给命中的元素打 data-bossagent-exchange-confirm 标记，调用方据此用 Actions 点击；标记不改页面可见内容）；
// 有弹层但没找到确认按钮 → present=true、selector=null；没有弹层 → present=false。
// 候选选择器未在真实页面验证，candidates 供只读探针结论固化；返回值不含任何页面文本。
(function (args, done) {
  const timeoutMs = Number(args[0]) || 0;
  const LAYERS = ['.exchange-tooltip', '[class*="exchange-tooltip"]', '[class*="exchange"] [class*="tooltip"]', '.dialog-wrap', '.dialog-container', '[role="dialog"]', '.modal', '[class*="dialog"]'];
  const BUTTONS = ['button', 'a.btn', '.btn', 'a'];
  const CONFIRM = ['确定', '确认', '同意', '同意交换', '继续'];
  const txt = (el) => (el && el.innerText ? el.innerText : '').replace(/\s+/g, ' ').trim();
  const visible = (el) => {
    if (!el) return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  const query = () => {
    const candidates = {};
    let layer = null;
    let layerSelector = null;
    for (const sel of LAYERS) {
      const list = document.querySelectorAll(sel);
      candidates[sel] = list.length;
      if (!layer) {
        for (const el of list) {
          if (visible(el)) {
            layer = el;
            layerSelector = sel;
            break;
          }
        }
      }
    }
    if (!layer) return { present: false, selector: null, candidates: candidates };
    // 只认弹层里文案完全等于确认词的按钮：文案相近的（例如「取消」「去 APP」）一律不点
    for (const el of layer.querySelectorAll(BUTTONS.join(','))) {
      if (visible(el) && CONFIRM.indexOf(txt(el)) !== -1) {
        Array.prototype.forEach.call(document.querySelectorAll('[data-bossagent-exchange-confirm]'), (old) => { old.removeAttribute('data-bossagent-exchange-confirm'); });
        el.setAttribute('data-bossagent-exchange-confirm', '1');
        return { present: true, selector: '[data-bossagent-exchange-confirm="1"]', candidates: candidates, layer: layerSelector };
      }
    }
    return { present: true, selector: null, candidates: candidates, layer: layerSelector };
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
  if (immediate.selector || timeoutMs === 0) finish(immediate);
})(Array.prototype.slice.call(arguments, 0, -1), arguments[arguments.length - 1]);
