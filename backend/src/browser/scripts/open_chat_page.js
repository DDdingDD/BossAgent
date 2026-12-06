// bossagent:open_chat_page ✱ —— 只读：聊天页里定位目标岗位的会话列表项（不点击、不切换会话）。
// 参数：[bossJobId, encryptJobId, title, company, timeoutMs, mark?]。aligned = 找到匹配项（按 ka / data 属性、链接或标题 + 公司文本）；
// how = 命中方式（bossJobId / encryptJobId / text）；selectedTitle / selectedJobTitle 是当前打开的会话
// （read_last_outgoing / read_exchange_state 读的是它）。mark = true 时给命中的列表项打 data-bossagent-target 标记并返回
// itemSelector，供发送流程用 Actions 精确点击同一个列表项（标记不是平台写入，不改页面可见内容）。
(function (args, done) {
  const bossJobId = String(args[0] || '');
  const encryptJobId = String(args[1] || '');
  const title = String(args[2] || '');
  const company = String(args[3] || '');
  const timeoutMs = Number(args[4]) || 10000;
  const mark = !!args[5];
  const LISTS = ['#user-list li', '.user-list li', 'li[role="listitem"]', '.chat-user-list li', '.user-item', '[class*="friend-list"] li', '[class*="user-list"] li'];
  const HEADERS = ['.chat-title', '.name-box', '.chat-header .name', '[class*="chat-title"]', '.header .name'];
  const JOB_HEADERS = ['.chat-header .job-name', '.name-box .job-name', '.chat-title .job-name', '[class*="header"] [class*="job"]'];
  const txt = (el) => (el && el.innerText ? el.innerText : '').replace(/\s+/g, ' ').trim();
  const query = () => {
    const candidates = {};
    let items = [];
    let listSelector = null;
    for (const sel of LISTS) {
      const found = document.querySelectorAll(sel);
      candidates[sel] = found.length;
      if (found.length && !items.length) {
        items = Array.prototype.slice.call(found);
        listSelector = sel;
      }
    }
    let hit = null;
    let how = null;
    for (const item of items) {
      const ka = item.getAttribute('ka') || '';
      if (bossJobId && (ka.indexOf(bossJobId) !== -1 || item.querySelector("[ka*='" + bossJobId + "'], [data-id='" + bossJobId + "'], [data-jobid='" + bossJobId + "']"))) {
        hit = item;
        how = 'bossJobId';
        break;
      }
      if (encryptJobId && item.querySelector("a[href*='" + encryptJobId + "']")) {
        hit = item;
        how = 'encryptJobId';
        break;
      }
      const s = txt(item);
      if (title && s.indexOf(title) !== -1 && (!company || s.indexOf(company) !== -1)) {
        hit = item;
        how = 'text';
        break;
      }
    }
    if (mark) {
      // 先清掉上一次留下的标记，再给本次命中的列表项打标记
      Array.prototype.forEach.call(document.querySelectorAll('[data-bossagent-target]'), (el) => { el.removeAttribute('data-bossagent-target'); });
      if (hit) hit.setAttribute('data-bossagent-target', '1');
    }
    const first = (selectors) => {
      for (const sel of selectors) {
        const el = document.querySelector(sel);
        if (el) return el;
      }
      return null;
    };
    const header = first(HEADERS);
    const jobHeader = first(JOB_HEADERS);
    return {
      aligned: !!hit,
      how: how,
      listSelector: listSelector,
      itemCount: items.length,
      itemText: hit ? txt(hit).slice(0, 120) : null,
      itemSelector: mark && hit ? '[data-bossagent-target="1"]' : null,
      selectedTitle: header ? txt(header).slice(0, 80) : null,
      selectedJobTitle: jobHeader ? txt(jobHeader).slice(0, 80) : null,
      inputCandidates: { '.chat-input': document.querySelectorAll('.chat-input').length, '[contenteditable]': document.querySelectorAll('[contenteditable]').length },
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
    if (q.aligned) finish(Object.assign({ timeout: false }, q));
  });
  observer.observe(document.body || document.documentElement, { childList: true, subtree: true });
  timer = setTimeout(() => finish(Object.assign({ timeout: true }, query())), timeoutMs);
  const immediate = query();
  if (immediate.aligned) finish(Object.assign({ timeout: false }, immediate));
})(Array.prototype.slice.call(arguments, 0, -1), arguments[arguments.length - 1]);
