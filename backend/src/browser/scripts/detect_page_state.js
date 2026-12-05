// bossagent:detect_page_state —— 只读：当前 URL、是否落在登录页 / 安全验证页、正文长度（ARCH §9.7）。
// 由 Rust scripts.rs 嵌入并加 /*bossagent:detect_page_state*/ 标记；同步执行（execute/sync）。
(function () {
  const url = location.href;
  const body = document.body ? document.body.innerText : '';
  return {
    url: url,
    loggedIn: !/\/web\/user/.test(url),
    verifyPage: /\/passport\/zp\/verify/.test(url) || body.indexOf('安全验证') !== -1,
    loginForm: !!document.querySelector('input[type="password"]'),
    bodyLength: body.length,
    title: document.title,
  };
})();
