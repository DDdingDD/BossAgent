// bossagent:click_center —— 只读：定位目标元素并算出视口中心坐标（参数：[target]），供 W3C Actions 点击。
// target = { encryptJobId?, selector?: string | string[], text? }，按 encryptJobId → selector → text 顺序定位；
// found / visible / inViewport / occluded / x / y 都是 Rust 共用安全分类的必需字段：缺字段、不可见、出视口、
// 被遮挡或坐标无效时不发 Actions，也绝不用 DOM click() 绕过；只有安全目标的 Actions 明确失败才由 Rust 回退 DOM。
// elementFromPoint 返回 null 也无法证明中心可点，按 occluded=true 失败关闭。
(function (args) {
  const t = args[0] || {};
  const txt = (el) => (el && el.innerText ? el.innerText : '').replace(/\s+/g, ' ').trim();
  const visible = (el) => {
    if (!el) return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  const byJobId = (id) => document.querySelector("a[href*='/job_detail/" + id + "']") || document.querySelector("a[href*='" + id + "']");
  // 同一选择器的多个命中里优先取可见的（隐藏的旧节点可能是上一次渲染留下的）；都不可见才取第一个
  const bySelector = (list) => {
    const sels = Array.isArray(list) ? list : [list];
    for (const sel of sels) {
      let first = null;
      for (const el of document.querySelectorAll(sel)) {
        if (!first) first = el;
        if (visible(el)) return el;
      }
      if (first) return first;
    }
    return null;
  };
  const byText = (text) => {
    if (!text) return null;
    const nodes = document.querySelectorAll('a, button, [role="button"], span, div, li');
    let contains = null;
    for (const node of nodes) {
      const s = txt(node);
      if (s === text) {
        if (/^(A|BUTTON)$/.test(node.tagName) || !contains) return node;
      } else if (!contains && s.indexOf(text) !== -1 && s.length <= text.length + 12) {
        contains = node;
      }
    }
    return contains;
  };
  let el = null;
  let how = null;
  if (t.encryptJobId) {
    el = byJobId(String(t.encryptJobId));
    how = 'encryptJobId';
  }
  if (!el && t.selector) {
    el = bySelector(t.selector);
    how = 'selector';
  }
  if (!el && t.text) {
    el = byText(String(t.text));
    how = 'text';
  }
  if (!el) return { found: false, how: how };
  el.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' });
  const r = el.getBoundingClientRect();
  const x = Math.round(r.left + r.width / 2);
  const y = Math.round(r.top + r.height / 2);
  const top = document.elementFromPoint(x, y);
  const occluded = !top || (top !== el && !el.contains(top) && !top.contains(el));
  return {
    found: true,
    how: how,
    x: x,
    y: y,
    w: Math.round(r.width),
    h: Math.round(r.height),
    visible: visible(el),
    occluded: occluded,
    inViewport: r.top >= 0 && r.bottom <= window.innerHeight && r.left >= 0 && r.right <= window.innerWidth,
    text: txt(el).slice(0, 60),
  };
})(arguments);
