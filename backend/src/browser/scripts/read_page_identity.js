// bossagent:read_page_identity —— 只读：在页面上下文里请求 getUserInfo，取当前登录账号 id（与 boss.account_id 比对，ARCH §11.6）。
// 同步 execute 等不到 fetch，故用 execute/async + 回调；3 s 内没有结果按失败返回（不熔断）。不含 Cookie。
(function (done) {
  let finished = false;
  let timer = null;
  const finish = (value) => {
    if (finished) return;
    finished = true;
    clearTimeout(timer);
    done(value);
  };
  timer = setTimeout(() => finish({ ok: false, error: 'timeout' }), 3000);
  fetch('/wapi/zpuser/wap/getUserInfo.json', { credentials: 'include', headers: { accept: 'application/json, text/plain, */*' } })
    .then((r) => r.json())
    .then((body) => {
      const data = (body && body.zpData) || {};
      const raw = data.userId;
      const id = typeof raw === 'number' ? raw : (typeof raw === 'string' && /^\d+$/.test(raw.trim()) ? Number(raw) : null);
      finish({ ok: true, code: body ? body.code : null, accountId: id && id > 0 ? id : null });
    })
    .catch((e) => finish({ ok: false, error: String((e && e.message) || e).slice(0, 200) }));
})(arguments[arguments.length - 1]);
