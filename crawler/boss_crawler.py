"""BOSS 直聘浏览器后端（DrissionPage；ARCH §5.6、§7.5、§9.6、ADR-012）。

只在工作线程内被导入：DrissionPage 在 :meth:`DrissionBackend._attach` 内懒导入，
``ping`` 与 ``--self-test`` 都不依赖它。M1 本文件实现 ``login`` 长轮询；``collect`` 在 S6.1 移植 BossFlow 的 ``BossCrawler``。

不变量：
- 无 UA / 窗口随机化（ADR-012）：固定 1440×900、``--lang=zh-CN``，保留 ``--disable-blink-features=AutomationControlled``
  与 ``excludeSwitches=["enable-automation"]``；
- 不绕过安全验证：命中验证页 → ``VERIFY_PAGE`` 终止任务，浏览器保持打开，由用户手动完成验证；
- sidecar 不关闭 Chrome：实例留给后续任务，由 Rust 在退出 / 删方向 / 他方向预检时关闭（§7.1、§4.4）；
- Cookie 值只经 stdout 协议交给 Rust，绝不写 stderr / 文件 / 日志（日志只记 cookie 名）。
"""

from __future__ import annotations

import html
import json
import re
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

from protocol import Backend, JobResult, StopToken, WorkerError

LOGIN_URL = "https://www.zhipin.com/web/user/?ka=header-login"
# 登录态探针（BossFlow BOSS_AUTH_ENDPOINT）：需登录的 wapi，未登录时返回非 0 code 或非 JSON
AUTH_PROBE_URL = "https://www.zhipin.com/wapi/zprelation/interaction/geekGetJob?page=1&tag=5&isActive=true"
LOGIN_POLL_SECS = 3.0
LOGIN_TIMEOUT_SECS = 600.0
WINDOW_SIZE = "1440,900"
COOKIE_DOMAIN_SUFFIX = "zhipin.com"
# 登录态三项（Rust `zhipin::cookies::COOKIE_NAMES` 同源）
COOKIE_NAMES = ("wt2", "__zp_stoken__", "bst")


def parse_boss_auth_response(markup: str | None) -> dict[str, Any] | None:
    """解析探针页（Chrome 把 JSON 响应包在 ``<pre>`` 里）；`code==0` 且带 `zpData` 才视为已登录。"""
    match = re.search(r"<pre[^>]*>(.*?)</pre>", markup or "", flags=re.IGNORECASE | re.DOTALL)
    raw = html.unescape(match.group(1) if match else markup or "").strip()
    try:
        payload = json.loads(raw)
    except (TypeError, ValueError):
        return None
    if not isinstance(payload, dict) or payload.get("code") not in (0, "0") or not isinstance(payload.get("zpData"), dict):
        return None
    return payload


def is_verify_page(url: str | None, title: str | None) -> bool:
    return "security-check" in (url or "") or "安全验证" in (title or "")


def iso_expiry(expires: Any) -> str | None:
    """CDP cookie ``expires``（epoch 秒；会话 cookie 为 -1）→ 本地时区 ISO 8601。"""
    try:
        ts = float(expires)
    except (TypeError, ValueError):
        return None
    if ts <= 0:
        return None
    return datetime.fromtimestamp(ts, tz=timezone.utc).astimezone().isoformat(timespec="seconds")


def export_cookies(raw: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """从 CDP cookie 列表挑出登录态三项；值为空或域不匹配的丢弃。"""
    items: list[dict[str, Any]] = []
    for cookie in raw:
        name = cookie.get("name")
        domain = cookie.get("domain") or ""
        value = cookie.get("value") or ""
        if name not in COOKIE_NAMES or not domain.endswith(COOKIE_DOMAIN_SUFFIX) or not value:
            continue
        items.append({"name": name, "value": value, "domain": domain, "expires_at": iso_expiry(cookie.get("expires"))})
    return items


def cookie_expires_at(items: list[dict[str, Any]]) -> str | None:
    """登录态到期 = 三项里最晚的到期时间（Rust 以同一口径持久化）。"""
    values = [i["expires_at"] for i in items if i.get("expires_at")]
    return max(values) if values else None


def verify_logged_in(page: Any) -> bool:
    """新标签页打开探针 URL 判定登录态（BossFlow ``verify_boss_authenticated_session``）；任何异常都视为未登录。"""
    tab = None
    try:
        tab = page.new_tab(AUTH_PROBE_URL)
        time.sleep(0.3)
        return parse_boss_auth_response(tab.html) is not None
    except Exception:
        return False
    finally:
        if tab is not None:
            try:
                tab.close()
            except Exception:
                pass


class DrissionBackend(Backend):
    """DrissionPage 实现；实例在首个浏览器任务里由分发器创建，整个 sidecar 生命周期复用。"""

    def __init__(self) -> None:
        self._page: Any = None
        self._stop_requested = False

    def request_stop(self) -> None:
        self._stop_requested = True

    def login(self, cmd: dict[str, Any], stop: StopToken, emit: Any) -> JobResult:
        profile = Path(str(cmd["chrome_profile"]))
        port = int(cmd["port"])
        try:
            profile.mkdir(parents=True, exist_ok=True)
        except OSError as exc:
            raise WorkerError("CHROME_LAUNCH_FAILED", f"无法创建 Chrome profile 目录：{exc}", {"path": str(profile)}) from exc

        self._stop_requested = False
        page = self._attach(profile, port, emit)
        emit.log("info", "已打开 BOSS 登录页，请在 Chrome 中完成登录（扫码或手机号验证码）；10 分钟内未完成将超时")
        try:
            page.get(LOGIN_URL)
        except Exception as exc:
            raise WorkerError("NETWORK", f"打开登录页失败：{exc}") from exc

        deadline = time.monotonic() + LOGIN_TIMEOUT_SECS
        while True:
            if stop.stopped or self._stop_requested:
                emit.log("info", "登录任务已停止")
                return JobResult(data={"stopped": True})
            self._check_page(page)
            if verify_logged_in(page):
                break
            if time.monotonic() >= deadline:
                raise WorkerError("LOGIN_TIMEOUT", "BOSS 登录超时：10 分钟内未完成登录，请重新发起")
            if stop.wait(LOGIN_POLL_SECS):
                emit.log("info", "登录任务已停止")
                return JobResult(data={"stopped": True})

        items = export_cookies(page.cookies(all_domains=True, all_info=True))
        if not any(i["name"] == "wt2" for i in items):
            raise WorkerError("COOKIE_EXPIRED", "探针已通过但未读到登录 Cookie（wt2），请重新登录")
        expires = cookie_expires_at(items)
        emit.login_state("ok", cookie_expires_at=expires)
        emit.cookies(items)
        emit.log("info", f"BOSS 登录态已确认，已导出 {len(items)} 项 Cookie（{'、'.join(i['name'] for i in items)}）")
        return JobResult(data={"cookie_expires_at": expires})

    def collect(self, cmd: dict[str, Any], stop: StopToken, emit: Any) -> JobResult:
        raise WorkerError("INTERNAL", "collect 尚未接入（M1 S6.1）")

    def _attach(self, profile: Path, port: int, emit: Any) -> Any:
        """启动或接管 Chrome（端口已在监听且 DevTools 可达 → 直接接管，不再写 prefs）。"""
        from DrissionPage import ChromiumOptions, ChromiumPage
        from DrissionPage.common import Settings

        Settings.set_singleton_tab_obj(False)
        opts = ChromiumOptions(read_file=False)
        opts.set_argument("--disable-blink-features=AutomationControlled")
        opts.set_pref("excludeSwitches", ["enable-automation"])
        opts.set_pref("useAutomationExtension", False)
        opts.set_argument(f"--window-size={WINDOW_SIZE}")
        opts.set_argument("--lang=zh-CN")
        opts.set_user_data_path(str(profile))
        opts.set_local_port(port)
        try:
            page = ChromiumPage(addr_or_opts=opts)
        except Exception as exc:
            raise WorkerError("CHROME_LAUNCH_FAILED", f"Chrome 启动或接管失败（CDP 端口 {port}）：{exc}", {"port": port}) from exc
        self._page = page
        try:
            page.set.timeouts(base=30, page_load=30, script=20)
        except Exception:
            pass
        pid = None
        try:
            pid = page.browser.process_id
        except Exception:
            pass
        emit.log("info", f"Chrome 已就绪（CDP 端口 {port}" + (f"，pid {pid}" if pid else "") + "）")
        emit.login_state("pending", pid=pid)
        return page

    @staticmethod
    def _check_page(page: Any) -> None:
        """Chrome 被关闭 / 命中安全验证页 → 终止（不绕过）。"""
        try:
            url, title = page.url, page.title
        except Exception as exc:
            raise WorkerError("INTERNAL", f"Chrome 在登录完成前已不可用：{exc}") from exc
        if is_verify_page(url, title):
            raise WorkerError(
                "VERIFY_PAGE",
                "BOSS 要求安全验证：请在 Chrome 中手动完成验证后重新发起登录（本应用不会绕过验证）",
                {"url": url},
            )
