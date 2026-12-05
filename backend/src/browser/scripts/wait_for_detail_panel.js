// bossagent:wait_for_detail_panel ✱ —— 只读：点卡片后等待右侧详情面板出现，并核对它是不是目标岗位（ARCH §9.7）。
// 参数：[encryptJobId, bossJobId, title, company, timeoutMs]。aligned = 面板内有同一 encrypt_job_id 的链接或 ka / data 属性命中
// boss_job_id；titleMatch / companyMatch 是文本级旁证。候选选择器全部未在真实页面验证，candidates 供探针固化。
(function (args, done) {
  const encryptJobId = String(args[0] || '');
  const bossJobId = String(args[1] || '');
  const title = String(args[2] || '');
  const company = String(args[3] || '');
  const timeoutMs = Number(args[4]) || 10000;
  const CONTAINERS = ['.job-detail-container', '.job-detail', '.job-primary', '.detail-container', '[class*="job-detail"]'];
  const JD_SELECTORS = ['.job-sec-text', '.job-detail-section', '.job-desc', '.job-sec .text'];
  const CHAT_SELECTORS = ['.btn-startchat', "a[ka*='startchat']", "a[ka*='continue']", '.btn-continue'];
  const txt = (el) => (el && el.innerText ? el.innerText : '').replace(/\s+/g, ' ').trim();
  const container = () => {
    for (const sel of CONTAINERS) {
      const el = document.querySelector(sel);
      if (el) return el;
    }
    return null;
  };
  const query = () => {
    const c = container();
    const candidates = {};
    CONTAINERS.forEach((s) => { candidates[s] = document.querySelectorAll(s).length; });
    JD_SELECTORS.forEach((s) => { candidates[s] = document.querySelectorAll(s).length; });
    CHAT_SELECTORS.forEach((s) => { candidates[s] = document.querySelectorAll(s).length; });
    if (!c) return { present: false, candidates: candidates };
    const link = encryptJobId ? c.querySelector("a[href*='/job_detail/" + encryptJobId + "']") : c.querySelector("a[href*='/job_detail/']");
    const ka = bossJobId ? c.querySelector("[ka*='" + bossJobId + "'], [data-jobid='" + bossJobId + "'], [data-job-id='" + bossJobId + "']") : null;
    const name = c.querySelector('.job-name, .name, h2, .job-primary .info h3');
    const comp = c.querySelector('.company-name, .company, .company-info a, .sider-company');
    const jd = c.querySelector(JD_SELECTORS.join(','));
    const chat = c.querySelector(CHAT_SELECTORS.join(','));
    return {
      present: true,
      hrefMatch: !!link,
      idMatch: !!ka,
      titleMatch: !!name && txt(name) === title,
      companyMatch: !!comp && txt(comp) === company,
      title: name ? txt(name).slice(0, 80) : null,
      company: comp ? txt(comp).slice(0, 80) : null,
      jdLength: jd ? txt(jd).length : 0,
      href: link ? link.href : null,
      chatButton: chat ? txt(chat).slice(0, 30) : null,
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
    if (q.present && (q.hrefMatch || q.idMatch || (q.titleMatch && q.jdLength > 0))) finish(Object.assign({ ready: true, timeout: false, aligned: q.hrefMatch || q.idMatch }, q));
  });
  observer.observe(document.body || document.documentElement, { childList: true, subtree: true });
  timer = setTimeout(() => {
    const q = query();
    finish(Object.assign({ ready: false, timeout: true, aligned: q.present && (q.hrefMatch || q.idMatch) }, q));
  }, timeoutMs);
  const immediate = query();
  if (immediate.present && (immediate.hrefMatch || immediate.idMatch || (immediate.titleMatch && immediate.jdLength > 0))) {
    finish(Object.assign({ ready: true, timeout: false, aligned: immediate.hrefMatch || immediate.idMatch }, immediate));
  }
})(Array.prototype.slice.call(arguments, 0, -1), arguments[arguments.length - 1]);
