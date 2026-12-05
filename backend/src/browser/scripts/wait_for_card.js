// bossagent:wait_for_card —— 只读：等待岗位卡片出现（MutationObserver + 超时后兜底查询一次，ARCH §9.7）。
// 参数：[encryptJobId, title, company, timeoutMs]。优先按 a[href*='/job_detail/<encryptJobId>'] 定位，
// 退回标题 + 公司文本匹配；candidates 为各候选选择器的命中数（供探针固化选择器）。
(function (args, done) {
  const encryptJobId = String(args[0] || '');
  const title = String(args[1] || '');
  const company = String(args[2] || '');
  const timeoutMs = Number(args[3]) || 10000;
  const anchorSel = encryptJobId ? "a[href*='/job_detail/" + encryptJobId + "']" : '';
  const looserSel = encryptJobId ? "a[href*='" + encryptJobId + "']" : '';
  const CARD_SELECTORS = ['li.job-card-wrapper', '.job-card-body', '.job-card-box', '.job-card-left', '.job-list-box li'];
  const FIELD_SELECTORS = ['.job-name', '.company-name', '.salary', '.job-area', '.tag-list'];
  const txt = (el) => (el && el.innerText ? el.innerText : '').replace(/\s+/g, ' ').trim();
  const counts = () => {
    const c = {};
    if (anchorSel) c[anchorSel] = document.querySelectorAll(anchorSel).length;
    if (looserSel) c[looserSel] = document.querySelectorAll(looserSel).length;
    c["a[href*='/job_detail/']"] = document.querySelectorAll("a[href*='/job_detail/']").length;
    CARD_SELECTORS.forEach((s) => { c[s] = document.querySelectorAll(s).length; });
    FIELD_SELECTORS.forEach((s) => { c[s] = document.querySelectorAll(s).length; });
    return c;
  };
  const cardOf = (el) => el.closest('li.job-card-wrapper, .job-card-body, .job-card-box') || el;
  const byText = () => {
    const cards = document.querySelectorAll(CARD_SELECTORS.join(','));
    for (const card of cards) {
      const name = card.querySelector('.job-name');
      const comp = card.querySelector('.company-name');
      if (name && comp && txt(name) === title && txt(comp) === company) return card.querySelector("a[href*='/job_detail/']") || card;
    }
    return null;
  };
  const query = () => {
    let el = anchorSel ? document.querySelector(anchorSel) : null;
    let byTextHit = false;
    if (!el && looserSel) el = document.querySelector(looserSel);
    if (!el && title && company) {
      el = byText();
      byTextHit = !!el;
    }
    return { el: el, byText: byTextHit };
  };
  const result = (found, r, timeout) => {
    const c = counts();
    const card = r.el ? cardOf(r.el) : null;
    return {
      found: found,
      byText: r.byText,
      timeout: !!timeout,
      href: r.el ? (r.el.href || r.el.getAttribute('href') || null) : null,
      count: anchorSel ? (c[anchorSel] || 0) : 0,
      cardCount: c['li.job-card-wrapper'] || 0,
      cardText: card ? txt(card).slice(0, 200) : null,
      candidates: c,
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
    const r = query();
    if (r.el) finish(result(true, r, false));
  });
  observer.observe(document.body || document.documentElement, { childList: true, subtree: true });
  timer = setTimeout(() => finish(result(!!query().el, query(), true)), timeoutMs);
  const immediate = query();
  if (immediate.el) finish(result(true, immediate, false));
})(Array.prototype.slice.call(arguments, 0, -1), arguments[arguments.length - 1]);
