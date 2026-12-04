"""BOSS 直聘浏览器后端（DrissionPage；ARCH §5.6、§7.5、§9.6、ADR-012）。

本模块由工作线程懒导入；DrissionPage 由 worker 主线程在真实模式进入 stdin 循环前预导入，
避免 Windows 原生依赖在工作线程首次导入时卡死。``ping`` 与 ``--self-test`` 都不依赖它。``login`` 为长轮询；``collect`` 移植 BossFlow 的 ``BossCrawler``
（API 拦截 + 无限滚动 + 详情补全），只做字段抽取与私有字体解码，岗位数据经 stdout 回传，由 Rust 做最终校验与入库。

不变量：
- 无 UA / 窗口随机化（ADR-012）：固定 1440×900、``--lang=zh-CN``，保留 ``--disable-blink-features=AutomationControlled``
  与 ``excludeSwitches=["enable-automation"]``；
- 不绕过安全验证：命中验证页 → ``VERIFY_PAGE`` 终止任务，浏览器保持打开，由用户手动完成验证；
- sidecar 不关闭 Chrome：实例留给后续任务，由 Rust 在退出 / 删方向 / 他方向预检时关闭（§7.1、§4.4）；
- Cookie 值只经 stdout 协议交给 Rust，绝不写 stderr / 文件 / 日志（日志只记 cookie 名）。

采集口径（PRD F-02-02 / F-02-06 / F-02-07、AC-02-2；ARCH §9.6）：
- ``limits.new_job_target``：单个「关键词 × 城市」组合期望的新岗位数，达到即结束该组合的滚动；
- ``limits.max_jobs``：**整次任务**的新岗位上限（不含 ``existing_job_ids`` 里已入库的），达到后不再浏览，
  补完已发现岗位的详情即结束；
- ``limits.max_scrolls``：单个组合最多滚动屏数；连续 5 屏无新卡片也结束该组合；
- 已入库岗位不取详情，只回传列表字段（``desc`` 为空），由 Rust 刷新 ``last_seen`` 等可变字段；
- 详情补全后 JD 不足 100 字的新岗位不发出，其 ``encrypt_job_id`` 记入断点快照的 ``pending_details``。

断点续采 ``process_partial``（PRD F-02-05 / AC-02-7）：读取 Rust 指定的快照（``crawl_partial.json``），
先回传其中详情完整的岗位，再复用 / 附着 Chrome 逐条打开详情页补全 ``pending_details``；全部处理完则 ``done``
不带 ``partial_file``（由 Rust 删除快照），被停止或仍有待补则重写快照并带上 ``partial_file``（Rust 保留）。
sidecar 从不删除快照文件。``stats``：``collected`` = 详情完整的岗位数（快照里回传的 + 本次补全的），``added`` /
``detail_fetched`` = 本次补全的条数。快照里的 ``cards``（待补岗位的列表卡片，旧快照可没有）让补详情不必再开搜索页；
没有卡片的岗位用 ``job/detail.json`` 响应里的 ``jobInfo`` 兜底，两者都没有的仍留在待补里。
"""

from __future__ import annotations

import html
import json
import os
import random
import re
import socket
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Callable
from urllib.parse import urlencode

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

# ---- 采集常量（BossFlow boss.py；PRD §2 节奏：请求间 0.8–1.8 s、关键词 / 城市随机顺序、详情批次间停顿） ----
SEARCH_URL = "https://www.zhipin.com/web/geek/job"
JOBLIST_API = "wapi/zpgeek/search/joblist.json"
DETAIL_API = "wapi/zpgeek/job/detail.json"
DETAIL_URL = "https://www.zhipin.com/job_detail/{}.html"
SEARCH_FILTER_PARAM_KEYS = ("position", "jobType", "salary", "experience", "degree", "industry", "scale", "stage")
FILTER_LABELS = {
    "position": "职位",
    "jobType": "职位类型",
    "salary": "薪资",
    "experience": "经验",
    "degree": "学历",
    "industry": "行业",
    "scale": "规模",
    "stage": "融资阶段",
}
MIN_DELAY, MAX_DELAY = 0.8, 1.8  # 滚动间隔
PAGE_LOAD_DELAY = (1.5, 3.0)  # 搜索页打开后
KEYWORD_REST = (1.0, 3.0)
CITY_REST = (2.0, 6.0)
DETAIL_NAV_DELAY = (1.0, 2.0)  # 详情页打开后、读取拦截响应前
DETAIL_DELAY = (0.8, 1.5)  # 两条详情之间
DETAIL_BATCH_PAUSE = (1.0, 5.0)  # 详情批次之间
DETAIL_BATCH_SIZE = 25
DETAIL_FAIL_STREAK_LIMIT = 5
DETAIL_FAIL_REST = (8.0, 12.0)
JOBS_BATCH_SIZE = 20  # 单个 jobs_batch 事件最多条数（ARCH §9.6）
ZERO_SCREENS_LIMIT = 5
# 监听等待：首包最多等 timeout，之后安静 LISTEN_QUIET_SECS 即认为本屏响应已到齐
INITIAL_LISTEN_TIMEOUT = 8.0
SCROLL_LISTEN_TIMEOUT = 3.0
DETAIL_LISTEN_TIMEOUT = 4.0
LISTEN_QUIET_SECS = 1.0
DEFAULT_LIMITS = {"new_job_target": 40, "max_jobs": 100, "max_scrolls": 30}
LIMIT_BOUNDS = {"new_job_target": (1, 200), "max_jobs": (1, 500), "max_scrolls": (1, 100)}
# Rust `jobs::normalize::MIN_DESCRIPTION_CHARS` 同源；噪音片段与 Rust `NOISE` 同源
MIN_DESCRIPTION_CHARS = 100
NOISE = ("来自BOSS直聘", "微信扫码分享举报", "微信扫码分享", "BOSS直聘", "职位描述", "kanzhun")
PARTIAL_FILE_NAME = "crawl_partial.json"
RAW_MAX_BYTES = 60 * 1024  # 附录 B 上限 64 KB，留余量
RAW_DROP_KEYS = ("bossAvatar", "brandLogo")
DETAIL_DOM_JS = (
    'return document.querySelector(".job-sec-text")?.innerText || '
    'document.querySelector(".job-detail-section .text")?.innerText || ""'
)


# ---------------------------------------------------------------------------
# 纯函数（--self-test 直接覆盖）
# ---------------------------------------------------------------------------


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


def valid_cookie_domain(domain: Any) -> bool:
    """只允许 BOSS 裸域或其合法 DNS 子域；欺骗后缀、端口、路径与空标签均不匹配。"""
    if not isinstance(domain, str):
        return False
    normalized = domain.lower().removeprefix(".")
    if normalized != COOKIE_DOMAIN_SUFFIX and not normalized.endswith("." + COOKIE_DOMAIN_SUFFIX):
        return False
    return all(re.fullmatch(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?", label) is not None for label in normalized.split("."))


def epoch_expiry(expires_at: Any, index: int) -> float | None:
    """Rust 的 ISO ``expires_at`` → CDP epoch 秒；错误消息不带原始值，避免泄漏敏感输入。"""
    if expires_at is None:
        return None
    if not isinstance(expires_at, str):
        raise WorkerError("PARSE_ERROR", f"cookies[{index}].expires_at 必须是 ISO 8601 字符串或 null")
    try:
        parsed = datetime.fromisoformat(expires_at.replace("Z", "+00:00"))
        if parsed.tzinfo is None:
            raise ValueError("missing timezone")
        expires = parsed.timestamp()
    except (TypeError, ValueError, OverflowError) as exc:
        raise WorkerError("PARSE_ERROR", f"cookies[{index}].expires_at 不是带时区的合法 ISO 8601 时间") from exc
    if expires <= 0:
        raise WorkerError("PARSE_ERROR", f"cookies[{index}].expires_at 必须晚于 Unix epoch")
    return expires


def prepare_login_cookies(raw: Any) -> list[dict[str, Any]]:
    """校验 Rust 注入的登录 Cookie，并映射为 DrissionPage ``page.set.cookies`` 字段。

    只接受登录态三项、非空字符串值和 BOSS 域；``http_only`` / ``expires_at`` 分别转成 CDP 的
    ``httpOnly`` / ``expires``。任何错误消息只含数组下标或字段名，绝不包含 Cookie 值。
    """
    if not isinstance(raw, list):
        raise WorkerError("PARSE_ERROR", "login.cookies 必须是数组")
    items: list[dict[str, Any]] = []
    for index, cookie in enumerate(raw):
        if not isinstance(cookie, dict):
            raise WorkerError("PARSE_ERROR", f"cookies[{index}] 必须是对象")
        name, value, domain = cookie.get("name"), cookie.get("value"), cookie.get("domain")
        if name not in COOKIE_NAMES:
            raise WorkerError("PARSE_ERROR", f"cookies[{index}].name 只允许 wt2 / __zp_stoken__ / bst")
        if not isinstance(value, str) or not value:
            raise WorkerError("PARSE_ERROR", f"cookies[{index}] 的 Cookie 值不得为空")
        if not valid_cookie_domain(domain):
            raise WorkerError("PARSE_ERROR", f"cookies[{index}].domain 必须是 zhipin.com 或其子域")
        item: dict[str, Any] = {"name": name, "value": value, "domain": domain.strip()}
        if cookie.get("path") is not None:
            if not isinstance(cookie["path"], str) or not cookie["path"].startswith("/"):
                raise WorkerError("PARSE_ERROR", f"cookies[{index}].path 必须是以 / 开头的字符串")
            item["path"] = cookie["path"]
        for source, target in (("secure", "secure"), ("http_only", "httpOnly")):
            if cookie.get(source) is not None:
                if not isinstance(cookie[source], bool):
                    raise WorkerError("PARSE_ERROR", f"cookies[{index}].{source} 必须是 bool")
                item[target] = cookie[source]
        expires = epoch_expiry(cookie.get("expires_at"), index)
        if expires is not None:
            item["expires"] = expires
        items.append(item)
    if not any(item["name"] == "wt2" for item in items):
        raise WorkerError("COOKIE_EXPIRED", "注入 Cookie 缺少登录态 wt2，请重新登录")
    return items


def export_cookies(raw: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """从 CDP cookie 列表挑出登录态三项；值为空或域不匹配的丢弃，保留可用的 Cookie 元数据。"""
    items: list[dict[str, Any]] = []
    for cookie in raw:
        name = cookie.get("name")
        domain = cookie.get("domain") or ""
        value = cookie.get("value") or ""
        if name not in COOKIE_NAMES or not valid_cookie_domain(domain) or not value:
            continue
        item = {"name": name, "value": value, "domain": domain, "expires_at": iso_expiry(cookie.get("expires"))}
        if isinstance(cookie.get("path"), str) and cookie["path"]:
            item["path"] = cookie["path"]
        if isinstance(cookie.get("secure"), bool):
            item["secure"] = cookie["secure"]
        if isinstance(cookie.get("httpOnly"), bool):
            item["http_only"] = cookie["httpOnly"]
        items.append(item)
    return items


def cookie_expires_at(items: list[dict[str, Any]]) -> str | None:
    """登录态到期 = 三项里最晚的到期时间（Rust 以同一口径持久化）。"""
    values = [i["expires_at"] for i in items if i.get("expires_at")]
    return max(values) if values else None


def decode_private_digits(text: str) -> str:
    """BOSS 混淆字体：私有区码位 U+E030–U+E039 还原为数字 0–9（PRD F-02-07；Rust 侧再做一次保证幂等）。"""
    return "".join(chr(ord("0") + ord(c) - 0xE030) if 0xE030 <= ord(c) <= 0xE039 else c for c in text)


def description_length(desc: str) -> int:
    """按 Rust ``clean_description`` 的口径估算 JD 字数（解码、去噪音、不计空白），用于判定详情是否完整。"""
    text = decode_private_digits(desc or "")
    for noise in NOISE:
        text = text.replace(noise, "")
    return len(re.sub(r"\s+", "", text))


def draw_delay(lo: float, hi: float, rng: random.Random = random) -> float:
    """BossFlow ``random_delay`` 的抽样部分：高斯分布 + 偶发较长停顿。实际等待由调用方执行（可被 stop 打断）。"""
    mean, std = (lo + hi) / 2, (hi - lo) / 4
    delay = max(lo * 0.8, rng.gauss(mean, std))
    if rng.random() < 0.03:
        delay += rng.uniform(1, 3)
    return delay


def _is_code(value: str) -> bool:
    return bool(value) and value.isascii() and value.isdigit() and value != "0"


def build_search_url(keyword: str, city_code: Any, filters: dict[str, Any] | None = None) -> str:
    """搜索页 URL：关键词 + 城市码 + 纯数字筛选参数（空串、"0"、非 ASCII 数字一律不带）。"""
    params = {"query": keyword, "city": str(city_code)}
    for key in SEARCH_FILTER_PARAM_KEYS:
        value = str((filters or {}).get(key) or "").strip()
        if _is_code(value):
            params[key] = value
    return f"{SEARCH_URL}?{urlencode(params)}"


def describe_filters(filters: dict[str, Any] | None) -> str:
    """日志用：生效的筛选项，如「薪资 405、经验 104」。"""
    parts = []
    for key in SEARCH_FILTER_PARAM_KEYS:
        value = str((filters or {}).get(key) or "").strip()
        if _is_code(value):
            parts.append(f"{FILTER_LABELS[key]} {value}")
    return "、".join(parts)


def parse_limits(raw: Any) -> dict[str, int]:
    """``limits{new_job_target,max_jobs,max_scrolls}``：Rust 已校验范围；sidecar 不信任输入，非法值回默认并夹到范围内。"""
    out = dict(DEFAULT_LIMITS)
    source = raw if isinstance(raw, dict) else {}
    for key, (lo, hi) in LIMIT_BOUNDS.items():
        try:
            value = int(source.get(key, out[key]))
        except (TypeError, ValueError):
            continue
        out[key] = min(hi, max(lo, value))
    return out


def clean_keywords(raw: Any) -> list[str]:
    """去空白、去重、保序。"""
    out: list[str] = []
    for item in raw if isinstance(raw, list) else []:
        text = str(item or "").replace("　", " ").strip()
        if text and text not in out:
            out.append(text)
    return out


def clean_cities(raw: Any) -> list[tuple[str, str]]:
    """``cities{name→code}`` → ``[(名称, 城市码字符串)]``；城市码非 ASCII 数字的丢弃，同名只保留首个。"""
    out: list[tuple[str, str]] = []
    if isinstance(raw, dict):
        for name, code in raw.items():
            key = str(name or "").strip()
            value = str(code or "").strip()
            if key and _is_code(value) and key not in (k for k, _ in out):
                out.append((key, value))
    return out


def extract_jobs_from_api(body: Any) -> list[dict[str, Any]]:
    """从 ``joblist.json`` 响应体取出岗位卡片（原始 dict）；缺 ``encryptJobId``、标题或公司的卡片丢弃（Rust 必拒）。"""
    if not isinstance(body, dict):
        return []
    items = (body.get("zpData") or {}).get("jobList") or []
    cards: list[dict[str, Any]] = []
    for item in items:
        if not isinstance(item, dict):
            continue
        if not str(item.get("encryptJobId") or "").strip() or not str(item.get("jobName") or "").strip():
            continue
        if not str(item.get("brandName") or "").strip():
            continue
        cards.append(item)
    return cards


def _decode_body(body: Any) -> dict[str, Any] | None:
    """响应体（可能是 str / bytes）→ JSON 对象；非 JSON 或不是对象 → None。"""
    if isinstance(body, (str, bytes)):
        try:
            body = json.loads(body)
        except ValueError:
            return None
    return body if isinstance(body, dict) else None


def post_job_info(body: Any) -> dict[str, Any] | None:
    """``job/detail.json`` 响应体 → ``zpData.jobInfo``（岗位卡片同名字段 + ``postDescription``）；形状不符 → None。"""
    payload = _decode_body(body)
    data = payload.get("zpData") if payload else None
    info = data.get("jobInfo") if isinstance(data, dict) else None
    return info if isinstance(info, dict) else None


def post_description(body: Any) -> str:
    """``job/detail.json`` 响应体 → ``zpData.jobInfo.postDescription``（非 JSON 或形状不符 → 空串）。"""
    desc = (post_job_info(body) or {}).get("postDescription")
    return decode_private_digits(desc) if isinstance(desc, str) else ""


def _json_bytes(value: Any) -> int:
    return len(json.dumps(value, ensure_ascii=False).encode("utf-8"))


def bounded_raw(item: dict[str, Any]) -> dict[str, Any]:
    """原始接口数据（附录 B：≤ 64 KB，可裁剪）：先去头像 / Logo，仍超长再去长文本，最后退成空对象。"""
    raw = {k: v for k, v in item.items() if k not in RAW_DROP_KEYS}
    if _json_bytes(raw) > RAW_MAX_BYTES:
        raw = {k: v for k, v in raw.items() if not (isinstance(v, str) and len(v) > 256)}
    return raw if _json_bytes(raw) <= RAW_MAX_BYTES else {}


def job_item(item: dict[str, Any], desc: str = "") -> dict[str, Any]:
    """列表卡片 → ``jobs_batch.items[]``（附录 B 字段约束；Rust ``JobItem`` 逐项校验）。

    ``boss_job_id`` 与 ``encrypt_job_id`` 在 M1 都取列表 API 的 ``encryptJobId``（ARCH §9.6），但仍是两个独立字段，
    日后换成别的稳定 ID 不改协议。列表里的岗位都在招聘中，``live_status`` 固定 ``open``（巡检是 P2）。
    """
    eid = str(item.get("encryptJobId") or "").strip()
    return {
        "boss_job_id": eid,
        "encrypt_job_id": eid,
        "title": str(item.get("jobName") or "").strip(),
        "company": str(item.get("brandName") or "").strip(),
        "city": str(item.get("cityName") or "").strip(),
        "district": str(item.get("areaDistrict") or "").strip(),
        "salary": str(item.get("salaryDesc") or ""),
        "exp": str(item.get("jobExperience") or ""),
        "edu": str(item.get("jobDegree") or ""),
        "desc": desc,
        "url": DETAIL_URL.format(eid),
        "security_id": str(item.get("securityId") or ""),
        "skills": [str(s) for s in (item.get("skills") or [])],
        "welfare": [str(w) for w in (item.get("welfareList") or [])],
        "brand": {
            "industry": str(item.get("brandIndustry") or ""),
            "scale": str(item.get("brandScaleName") or ""),
            "stage": str(item.get("brandStageName") or ""),
        },
        "hr": {"name": str(item.get("bossName") or ""), "title": str(item.get("bossTitle") or "")},
        "live_status": "open",
        "raw": bounded_raw(item),
    }


def partial_path_for(profile: Path) -> Path:
    """``<workspace>/crawl_partial.json``（profile 为 ``<workspace>/.chrome_profile``）。"""
    return profile.parent / PARTIAL_FILE_NAME


def parse_partial(raw: Any) -> dict[str, Any]:
    """断点快照正文 → ``{"jobs": [JobItem…], "pending_details": [encrypt_job_id…], "cards": {encrypt_job_id: 列表卡片}}``。

    结构不对抛 ``ValueError``（消息进 ``PARSE_ERROR``）。``cards`` 是 S7 新增的键，旧快照没有 → 空字典；
    非对象条目 / 空白 id 一律丢弃，不让一条脏数据拖垮整次续采。
    """
    try:
        payload = json.loads(raw) if isinstance(raw, (str, bytes)) else raw
    except ValueError as exc:
        raise ValueError(f"不是合法 JSON：{exc}") from exc
    if not isinstance(payload, dict):
        raise ValueError("顶层必须是 JSON 对象")
    jobs = payload.get("jobs")
    pending = payload.get("pending_details")
    if not isinstance(jobs, list) or not isinstance(pending, list):
        raise ValueError("jobs / pending_details 必须是数组")
    cards = payload.get("cards")
    return {
        "jobs": [job for job in jobs if isinstance(job, dict)],
        "pending_details": [str(x).strip() for x in pending if str(x or "").strip()],
        "cards": {str(k): v for k, v in cards.items() if isinstance(v, dict)} if isinstance(cards, dict) else {},
    }


def write_partial(
    path: Path,
    jobs: list[dict[str, Any]],
    pending_details: list[str],
    *,
    stopped: bool,
    cards: dict[str, dict[str, Any]] | None = None,
) -> bool:
    """写断点快照：``{count, saved_at, stopped, jobs:[未发出的 JobItem], pending_details:[encrypt_job_id…], cards:{…}}``。

    ``cards`` 为待补岗位的列表卡片（去头像 / Logo），下次 ``process_partial`` 据此拼出完整条目而不必再开搜索页。
    先写临时文件再替换，Rust 读到的永远是完整 JSON；失败只返回 False，不让已采集的数据因快照失败而丢失。
    """
    payload: dict[str, Any] = {
        "count": len(jobs),
        "saved_at": datetime.now().astimezone().isoformat(timespec="seconds"),
        "stopped": stopped,
        "jobs": jobs,
        "pending_details": pending_details,
        "cards": {eid: bounded_raw(card) for eid, card in (cards or {}).items() if isinstance(card, dict)},
    }
    tmp = path.with_name(path.name + ".tmp")
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        tmp.write_text(json.dumps(payload, ensure_ascii=False, indent=2), encoding="utf-8")
        os.replace(tmp, path)
    except OSError:
        return False
    return True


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


def simulate_human(page: Any, sleep: Callable[[float], Any]) -> None:
    """模拟真人浏览（BossFlow）：滚动、停顿、鼠标移动；``sleep`` 由调用方提供，以便被 stop 打断。"""
    for _ in range(random.randint(2, 4)):
        act = random.choices(["down", "up", "pause", "mouse", "read"], weights=[30, 15, 20, 20, 15], k=1)[0]
        if act == "down":
            total = random.randint(200, 600)
            for _ in range(random.randint(2, 4)):
                chunk = int(total * random.uniform(0.15, 0.45))
                try:
                    page.scroll.down(chunk)
                except Exception:
                    pass
                sleep(random.uniform(0.05, 0.2))
            sleep(random.uniform(0.3, 0.8))
        elif act == "up":
            try:
                page.scroll.up(random.randint(80, 250))
            except Exception:
                pass
            sleep(random.uniform(0.3, 0.7))
        elif act == "mouse":
            try:
                page.run_js(f"document.elementFromPoint({random.randint(100, 900)},{random.randint(200, 600)})")
            except Exception:
                pass
            sleep(random.uniform(0.2, 0.5))
        elif act == "read":
            sleep(random.uniform(1.0, 3.0))
        else:
            sleep(random.uniform(0.4, 1.2))


class _RunState:
    """一次 ``collect`` 的累计状态（纯数据）。"""

    def __init__(self, keywords: list[str], cities: list[tuple[str, str]], limits: dict[str, int], existing: set[str]) -> None:
        self.keywords = keywords
        self.cities = cities
        self.limits = limits
        self.existing = existing
        self.cards: dict[str, dict[str, Any]] = {}  # encrypt_job_id → 列表卡片（本次发现去重）
        self.order: list[str] = []  # 发现顺序
        self.added = 0  # 不在 existing 中的唯一岗位数
        self.detail_fetched = 0
        self.pending: list[str] = []  # 详情不完整的新岗位
        self.unsent: list[dict[str, Any]] = []  # 详情完整但尚未发出的条目（停止时进断点快照）
        self.cap_reached = False


class DrissionBackend(Backend):
    """DrissionPage 实现；实例在首个浏览器任务里由分发器创建，整个 sidecar 生命周期复用。

    ``delay_scale`` 只供 ``--self-test`` 驱动真实采集循环时置 0（不等待）；生产恒为 1。
    """

    def __init__(self, *, delay_scale: float = 1.0) -> None:
        self._page: Any = None
        self._pid: int | None = None
        self._port: int | None = None
        self._stop_requested = False
        self.delay_scale = delay_scale

    def request_stop(self) -> None:
        """请求优雅停止：置标志并停掉监听，让阻塞在 ``listen.wait`` 的工作线程立即返回；任务在自己的下一个可中断点收尾。"""
        self._stop_requested = True
        self._safe_listen_stop()

    def login(self, cmd: dict[str, Any], stop: StopToken, emit: Any) -> JobResult:
        profile = Path(str(cmd["chrome_profile"]))
        port = int(cmd["port"])
        try:
            profile.mkdir(parents=True, exist_ok=True)
        except OSError as exc:
            raise WorkerError("CHROME_LAUNCH_FAILED", f"无法创建 Chrome profile 目录：{exc}", {"path": str(profile)}) from exc

        self._stop_requested = False
        if cmd.get("cookies") is not None:
            return self._login_with_cookies(cmd, profile, port, stop, emit)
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

        expires = self._emit_login_cookies(page, emit)
        return JobResult(data={"cookie_expires_at": expires})

    def _login_with_cookies(self, cmd: dict[str, Any], profile: Path, port: int, stop: StopToken, emit: Any) -> JobResult:
        """应用内登录：注入已有 Cookie 后只探测一次，不打开登录页、不进入扫码轮询。"""
        headless = cmd.get("headless", False)
        if not isinstance(headless, bool):
            raise WorkerError("PARSE_ERROR", "login.headless 必须是 bool")
        cookies = prepare_login_cookies(cmd.get("cookies"))
        page = self._attach(profile, port, emit, headless=headless)
        try:
            page.set.cookies(cookies)
        except Exception as exc:
            # DrissionPage 异常可能回显整个 cookie dict；只透传异常类型，不记录值。
            raise WorkerError("NETWORK", f"注入 BOSS 登录 Cookie 失败（{type(exc).__name__}）") from exc
        emit.log("info", f"已注入 {len(cookies)} 项 BOSS 登录 Cookie（{'、'.join(i['name'] for i in cookies)}）")
        if stop.stopped or self._stop_requested:
            emit.log("info", "登录任务已停止")
            return JobResult(data={"stopped": True})
        if not verify_logged_in(page):
            self._check_page(page)
            raise WorkerError("COOKIE_EXPIRED", "注入的 BOSS 登录 Cookie 已失效，请重新登录")
        expires = self._emit_login_cookies(page, emit)
        return JobResult(data={"cookie_expires_at": expires})

    def collect(self, cmd: dict[str, Any], stop: StopToken, emit: Any) -> JobResult:
        profile = Path(str(cmd["chrome_profile"]))
        port = int(cmd["port"])
        keywords = clean_keywords(cmd.get("keywords"))
        cities = clean_cities(cmd.get("cities"))
        filters = cmd.get("filters") if isinstance(cmd.get("filters"), dict) else {}
        limits = parse_limits(cmd.get("limits"))
        existing = {str(x).strip() for x in (cmd.get("existing_job_ids") or []) if str(x).strip()}
        if not keywords or not cities:
            raise WorkerError("PARSE_ERROR", "collect 缺少可用的 keywords 或 cities", {"keywords": len(keywords), "cities": len(cities)})
        # 上一任务的停止标志不带入本任务；本任务只看自己的 stop 令牌
        self._stop_requested = False
        if stop.stopped:
            return JobResult(stats={"collected": 0, "added": 0, "detail_fetched": 0, "stopped": True})

        run = _RunState(keywords, cities, limits, existing)
        page = self._page_for(profile, port, emit)
        if not verify_logged_in(page):
            # 探针失败：若是验证页则按 VERIFY_PAGE 终止（不绕过），否则视为登录态失效
            self._check_page(page)
            raise WorkerError("COOKIE_EXPIRED", "BOSS 登录状态已失效，请重新登录后再采集")
        self._emit_login_cookies(page, emit)
        active_filters = describe_filters(filters)
        emit.log("info", f"开始采集：{len(keywords)} 个关键词 × {len(cities)} 个城市" + (f"（筛选：{active_filters}）" if active_filters else ""))

        try:
            self._crawl(page, stop, emit, run, filters)
        except WorkerError as exc:
            # 与正常 / 停止共用收尾：已补全的先发出；待补详情写入快照，并把绝对路径附到错误 detail。
            result = self._finish_collect(profile, stop, emit, run)
            if result.partial_file is not None:
                detail = dict(exc.detail) if isinstance(exc.detail, dict) else {}
                detail["partial_file"] = result.partial_file
                exc.detail = detail
            raise
        return self._finish_collect(profile, stop, emit, run)

    def _finish_collect(self, profile: Path, stop: StopToken, emit: Any, run: _RunState) -> JobResult:
        """采集统一收尾：正常 / 失败时 flush；停止时保留未发出项；有未发出或待补项就写快照。"""
        stopped = stop.stopped or self._stop_requested
        if not stopped:
            self._flush(emit, run)
        partial_file = None
        if run.unsent or run.pending:
            partial = partial_path_for(profile).resolve()
            cards = {k: run.cards[k] for k in run.pending if k in run.cards}
            if write_partial(partial, run.unsent, run.pending, stopped=stopped, cards=cards):
                partial_file = str(partial)
                emit.log("info", f"已保存断点快照 {partial.name}：未发出 {len(run.unsent)} 条，待补详情 {len(run.pending)} 条")
            else:
                emit.log("error", f"断点快照写入失败：{partial}")
        stats = {"collected": len(run.cards), "added": run.added, "detail_fetched": run.detail_fetched, "stopped": stopped}
        summary = f"发现 {stats['collected']} 条，其中新岗位 {stats['added']} 条，详情完整 {stats['detail_fetched']} 条"
        if run.pending:
            summary += f"，待补详情 {len(run.pending)} 条"
        emit.log("info", ("采集已停止：" if stopped else "采集完成：") + summary)
        return JobResult(stats=stats, partial_file=partial_file)

    def process_partial(self, cmd: dict[str, Any], stop: StopToken, emit: Any) -> JobResult:
        """断点续采（PRD F-02-05）：回传快照里详情完整的岗位，再补全待补详情；详见模块文档。

        快照路径由 Rust 校验过（方向工作区内、≤ 64 MB），sidecar 仍不信任内容：读不出 / 结构不对 → ``PARSE_ERROR``，
        任务开始即已被停止则原样返回（不改文件，由 Rust 把快照里未发出的岗位入库）。
        """
        path = Path(str(cmd["file"]))
        profile = Path(str(cmd["chrome_profile"])) if cmd.get("chrome_profile") else None
        port = int(cmd["port"]) if cmd.get("port") is not None else None
        try:
            snapshot = parse_partial(path.read_text(encoding="utf-8"))
        except (OSError, ValueError) as exc:
            raise WorkerError("PARSE_ERROR", f"读取断点快照失败：{path.name}：{exc}", {"path": str(path)}) from exc
        self._stop_requested = False
        stats = {"collected": 0, "added": 0, "detail_fetched": 0, "stopped": stop.stopped or self._stop_requested}
        if stats["stopped"]:
            return JobResult(stats=stats, partial_file=str(path))

        # 快照里的 jobs 理应都是详情完整者；JD 不足的是坏条目，只记 warn 丢弃（不发、也不留待补）
        ready: list[dict[str, Any]] = []
        for job in snapshot["jobs"]:
            if description_length(str(job.get("desc") or "")) >= MIN_DESCRIPTION_CHARS and str(job.get("encrypt_job_id") or "").strip():
                ready.append(job)
            else:
                emit.log("warn", f"快照条目 {job.get('encrypt_job_id') or '?'} 详情不完整，已丢弃")
        pending = snapshot["pending_details"]
        known_cards = dict(snapshot["cards"])
        emit.log("info", f"读取断点快照 {path.name}：详情完整 {len(ready)} 条，待补详情 {len(pending)} 条")
        # 详情完整者先回传，Rust 即时入库：后面的登录态检查失败也不影响它们
        run = _RunState([], [], parse_limits(None), set())
        run.unsent = ready
        self._flush(emit, run)
        stats["collected"] = len(ready)
        if not pending:
            emit.log("info", f"断点续采完成：回传 {stats['collected']} 条，没有待补详情")
            return JobResult(stats=stats)

        if profile is None or port is None:
            raise WorkerError("PARSE_ERROR", "process_partial 有待补详情但未提供 chrome_profile / port", {"pending_details": len(pending)})
        page = self._page_for(profile, port, emit)
        if not verify_logged_in(page):
            # 探针失败：若是验证页则按 VERIFY_PAGE 终止（不绕过），否则视为登录态失效
            self._check_page(page)
            raise WorkerError("COOKIE_EXPIRED", "BOSS 登录状态已失效，请重新登录后再继续处理未入库岗位")
        self._emit_login_cookies(page, emit)

        # 逐条补详情：完整的拼成条目发出，仍不完整的与尚未处理的一起留在待补里
        remaining: list[str] = []
        try:
            for index, eid in enumerate(pending):
                if stop.stopped or self._stop_requested:
                    remaining.extend(pending[index:])
                    break
                self._require_alive(page)
                result = self._fetch_detail(page, stop, eid)
                if result is None:  # 被 stop 打断：这条不算处理过
                    remaining.extend(pending[index:])
                    break
                desc, info = result
                card = known_cards.get(eid)
                if card is None and isinstance(info, dict) and str(info.get("encryptJobId") or "").strip():
                    card = known_cards[eid] = info  # 详情接口带回的 jobInfo 兜底（列表卡片同名字段）
                if card is None:
                    emit.log("warn", f"岗位 {eid} 没有列表卡片，详情接口也未返回岗位信息，留待下次")
                    remaining.append(eid)
                elif description_length(desc) >= MIN_DESCRIPTION_CHARS:
                    run.detail_fetched += 1
                    run.unsent.append(job_item(card, desc))
                else:
                    emit.log("warn", f"岗位 {eid} 的详情仍不足 {MIN_DESCRIPTION_CHARS} 字，留待下次")
                    remaining.append(eid)
                done = index + 1
                if done % DETAIL_BATCH_SIZE == 0 or done == len(pending):
                    self._flush(emit, run)
                    stats.update(collected=len(ready) + run.detail_fetched, added=run.detail_fetched, detail_fetched=run.detail_fetched)
                    emit.progress(keyword="", keyword_index=0, keyword_total=0, city="", city_index=0, city_total=0, collected=stats["collected"], added=stats["added"])
                    emit.log("info", f"详情 {done}/{len(pending)}：已取 {run.detail_fetched}，仍待补 {len(remaining) + len(pending) - done}")
                    if done < len(pending):
                        self._sleep(stop, *DETAIL_BATCH_PAUSE)
        except WorkerError:
            # 失败前把已补全的岗位发出，Rust 仍可入库；快照保持原样，下次再续（已回传的按更新入库）
            self._flush(emit, run)
            raise
        stopped = stop.stopped or self._stop_requested
        if not stopped:
            self._flush(emit, run)
        stats.update(collected=len(ready) + run.detail_fetched, added=run.detail_fetched, detail_fetched=run.detail_fetched, stopped=stopped)
        partial_file = None
        if run.unsent or remaining:
            # 被停止：已补全但未发出的进 jobs；仍有待补：留在 pending_details。重写同一份快照，Rust 保留文件
            if write_partial(path, run.unsent, remaining, stopped=stopped, cards={eid: known_cards[eid] for eid in remaining if eid in known_cards}):
                partial_file = str(path)
                emit.log("info", f"已重写断点快照 {path.name}：未发出 {len(run.unsent)} 条，待补详情 {len(remaining)} 条")
            else:
                emit.log("error", f"断点快照写入失败：{path}")
        emit.log("info", ("断点续采已停止：" if stopped else "断点续采完成：") + f"回传 {stats['collected']} 条，本次补全 {stats['detail_fetched']} 条" + (f"，仍待补 {len(remaining)} 条" if remaining else ""))
        return JobResult(stats=stats, partial_file=partial_file)

    # ---- 采集主循环 ----------------------------------------------------------

    def _crawl(self, page: Any, stop: StopToken, emit: Any, run: _RunState, filters: dict[str, Any]) -> None:
        """关键词随机顺序 → 每个关键词内城市随机顺序 → 滚动 → 关键词结束时补全详情（BossFlow ``run`` / ``run_keyword``）。"""
        keywords = list(run.keywords)
        random.shuffle(keywords)
        for kw_index, keyword in enumerate(keywords, 1):
            if self._halted(stop, run):
                break
            self._require_alive(page)
            emit.log("info", f"[{kw_index}/{len(keywords)}] 关键词：{keyword}", keyword=keyword)
            cities = list(run.cities)
            random.shuffle(cities)
            first_new = len(run.order)
            last_city = ("", 0, 0)
            for city_index, (city, code) in enumerate(cities, 1):
                if self._halted(stop, run):
                    break
                last_city = (city, city_index, len(cities))
                self._scroll_combo(page, stop, emit, run, keyword, kw_index, len(keywords), city, city_index, len(cities), code, filters)
                if not self._halted(stop, run) and city_index < len(cities):
                    self._sleep(stop, *CITY_REST)
            if stop.stopped or self._stop_requested:
                break
            self._finish_keyword(page, stop, emit, run, keyword, kw_index, len(keywords), run.order[first_new:], last_city)
            if stop.stopped or self._stop_requested:
                break
            if run.cap_reached:
                emit.log("info", f"已达到本次新增上限 {run.limits['max_jobs']} 条，结束采集")
                break
            if kw_index < len(keywords):
                self._sleep(stop, *KEYWORD_REST)

    def _scroll_combo(
        self,
        page: Any,
        stop: StopToken,
        emit: Any,
        run: _RunState,
        keyword: str,
        kw_index: int,
        kw_total: int,
        city: str,
        city_index: int,
        city_total: int,
        city_code: str,
        filters: dict[str, Any],
    ) -> None:
        """单个「关键词 × 城市」：打开搜索页并滚动，直到新岗位达标 / 滚动上限 / 连续零屏 / 停止 / 全局上限。"""
        url = build_search_url(keyword, city_code, filters)
        target = run.limits["new_job_target"]
        emit.log("info", f"开始采集：{keyword} × {city}", keyword=keyword, city=city)
        self._progress(emit, run, keyword, kw_index, kw_total, city, city_index, city_total, scrolls=0)
        try:
            page.listen.start(JOBLIST_API)
            page.get(url)
        except Exception as exc:
            self._safe_listen_stop(page)
            self._check_page(page)
            emit.log("warn", f"打开搜索页失败，跳过 {keyword} × {city}：{exc}", keyword=keyword, city=city)
            return
        combo_seen: set[str] = set()
        scrolls = 0
        combo_new = 0
        zero = 0
        try:
            if stop.stopped or self._stop_requested:
                return
            self._check_page(page)
            self._sleep(stop, *PAGE_LOAD_DELAY)
            combo_new, _ = self._absorb(run, self._drain(page, INITIAL_LISTEN_TIMEOUT), combo_seen)
            while not self._halted(stop, run) and combo_new < target and scrolls < run.limits["max_scrolls"]:
                scrolls += 1
                self._scroll_page(page, stop)
                if stop.stopped or self._stop_requested:
                    break
                got_new, observed = self._absorb(run, self._drain(page, SCROLL_LISTEN_TIMEOUT), combo_seen)
                combo_new += got_new
                zero = 0 if observed else zero + 1
                self._progress(emit, run, keyword, kw_index, kw_total, city, city_index, city_total, scrolls=scrolls)
                emit.log(
                    "info",
                    f"滚动 #{scrolls}：本组合新岗位 {combo_new}/{target}，本次累计 {run.added}/{run.limits['max_jobs']}"
                    + ("（无新卡片）" if not observed else ""),
                    keyword=keyword,
                    city=city,
                )
                if zero >= ZERO_SCREENS_LIMIT:
                    emit.log("info", f"连续 {zero} 屏没有新岗位，{keyword} × {city} 结束", keyword=keyword, city=city)
            if not (stop.stopped or self._stop_requested):
                reason = (
                    "达到新增上限" if run.cap_reached
                    else "新岗位达标" if combo_new >= target
                    else "连续无新岗位" if zero >= ZERO_SCREENS_LIMIT
                    else "达到滚动上限"
                )
                emit.log(
                    "info",
                    f"{keyword} × {city} 结束（{reason}）：新岗位 {combo_new}，本次累计 {run.added}/{run.limits['max_jobs']}",
                    keyword=keyword,
                    city=city,
                )
        finally:
            self._safe_listen_stop(page)

    def _finish_keyword(
        self,
        page: Any,
        stop: StopToken,
        emit: Any,
        run: _RunState,
        keyword: str,
        kw_index: int,
        kw_total: int,
        discovered: list[str],
        last_city: tuple[str, int, int],
    ) -> None:
        """关键词结束：已入库岗位只回传列表字段（FAST），新岗位按批次补全详情，每批结束发出 ``jobs_batch``。"""
        city, city_index, city_total = last_city
        known = [k for k in discovered if k in run.existing]
        fresh = [k for k in discovered if k not in run.existing]
        if known:
            run.unsent.extend(job_item(run.cards[k], "") for k in known)
            emit.log("info", f"已入库 {len(known)} 条只刷新列表字段，跳过详情（FAST）", keyword=keyword)
        if not fresh:
            self._flush(emit, run)
            return
        emit.log("info", f"{keyword}：{len(fresh)} 条新岗位开始补全详情", keyword=keyword)
        streak = 0
        for done, key in enumerate(fresh, 1):
            if stop.stopped or self._stop_requested:
                break
            self._require_alive(page)
            result = self._fetch_detail(page, stop, key)
            if result is None:  # 被 stop 打断
                break
            desc, _ = result
            if description_length(desc) >= MIN_DESCRIPTION_CHARS:
                run.detail_fetched += 1
                run.unsent.append(job_item(run.cards[key], desc))
                streak = 0
            else:
                run.pending.append(key)
                streak += 1
            if done % DETAIL_BATCH_SIZE == 0 or done == len(fresh):
                self._flush(emit, run)
                self._progress(emit, run, keyword, kw_index, kw_total, city, city_index, city_total)
                emit.log("info", f"详情 {done}/{len(fresh)}：已取 {run.detail_fetched}，待补 {len(run.pending)}", keyword=keyword, city=city)
                if done < len(fresh):
                    self._sleep(stop, *DETAIL_BATCH_PAUSE)
            elif streak >= DETAIL_FAIL_STREAK_LIMIT:
                emit.log("warn", f"连续 {streak} 条详情失败，休息片刻", keyword=keyword)
                self._sleep(stop, *DETAIL_FAIL_REST)
                streak = 0

    def _fetch_detail(self, page: Any, stop: StopToken, eid: str) -> tuple[str, dict[str, Any] | None] | None:
        """打开详情页并读取拦截到的 ``job/detail.json``；拿不到就读 DOM（BossFlow）。

        返回 ``(JD 文本, 响应里的 jobInfo 或 None)``（失败为空串）；被 stop 打断返回 None，调用方不得把它记成「待补详情」。
        """
        desc = ""
        info: dict[str, Any] | None = None
        try:
            page.listen.start(DETAIL_API)
            page.get(DETAIL_URL.format(eid))
            if stop.stopped or self._stop_requested:
                return None
            self._check_page(page)
            if self._sleep(stop, *DETAIL_NAV_DELAY):
                return None
            try:
                packet = page.listen.wait(timeout=DETAIL_LISTEN_TIMEOUT)
                if packet and packet.response:
                    desc = post_description(packet.response.body)
                    info = post_job_info(packet.response.body)
            except Exception:
                desc = ""
            if stop.stopped or self._stop_requested:
                return None
            if not desc:
                desc = self._dom_description(page)
        except WorkerError:
            raise
        except Exception:
            desc = ""
        finally:
            self._safe_listen_stop(page)
        if random.random() < 0.1:
            simulate_human(page, lambda secs: stop.wait(secs * self.delay_scale))
        self._sleep(stop, *DETAIL_DELAY)
        return desc, info

    def _scroll_page(self, page: Any, stop: StopToken) -> None:
        """向下滚动一屏并等待（BossFlow：25% 直接到底，其余分 1–2 段滚 800–1600 px）。"""
        if random.random() < 0.25:
            try:
                page.scroll.to_bottom()
            except Exception:
                pass
        else:
            total = random.randint(800, 1600)
            steps = random.randint(1, 2)
            for _ in range(steps):
                try:
                    page.scroll.down(max(200, total // steps + random.randint(-30, 50)))
                except Exception:
                    pass
                self._sleep(stop, 0.05, 0.15)
        self._sleep(stop, MIN_DELAY, MAX_DELAY)
        if random.random() < 0.15:
            simulate_human(page, lambda secs: stop.wait(secs * self.delay_scale))

    @staticmethod
    def _drain(page: Any, timeout: float) -> list[dict[str, Any]]:
        """读取本屏监听到的 ``joblist.json``（BossFlow ``collect_api_responses``）：首包最多等 timeout，之后安静 1 s 即结束；监听异常 → 返回已读到的。"""
        cards: list[dict[str, Any]] = []
        wait = timeout
        try:
            while True:
                packet = page.listen.wait(timeout=wait)
                wait = LISTEN_QUIET_SECS
                if not packet or not packet.response:
                    break
                cards.extend(extract_jobs_from_api(packet.response.body))
        except Exception:
            pass
        return cards

    @staticmethod
    def _absorb(run: _RunState, cards: list[dict[str, Any]], combo_seen: set[str]) -> tuple[int, int]:
        """把一屏卡片并入本次采集（BossFlow ``_add_jobs``）：返回 ``(本组合内新出现的库外岗位数, 本组合内首次出现的卡片数)``。"""
        combo_new = 0
        observed = 0
        for item in cards:
            eid = str(item.get("encryptJobId") or "").strip()
            if eid in combo_seen:
                continue
            fresh = eid not in run.existing
            if fresh and eid not in run.cards and run.added >= run.limits["max_jobs"]:
                run.cap_reached = True
                break
            combo_seen.add(eid)
            observed += 1
            if fresh and eid not in run.cards:
                combo_new += 1
            if eid not in run.cards:
                run.cards[eid] = item
                run.order.append(eid)
                run.added += 1 if fresh else 0
        run.cap_reached = run.added >= run.limits["max_jobs"]
        return combo_new, observed

    # ---- 页面 / 登录态辅助 ------------------------------------------------------

    def _page_for(self, profile: Path, port: int, emit: Any) -> Any:
        """复用仍连接且端口一致的 Chrome；否则重新附着（Rust 预检已保证端口可用）。"""
        page = self._page
        if page is not None and self._port == port and self._alive(page):
            emit.log("info", f"复用已连接的 Chrome（CDP 端口 {port}）")
            emit.login_state("pending", pid=self._pid)
            return page
        return self._attach(profile, port, emit)

    def _attach(self, profile: Path, port: int, emit: Any, headless: bool = False) -> Any:
        """启动或接管 Chrome（端口已在监听且 DevTools 可达 → 直接接管，不再写 prefs）。

        ``headless`` 仅作为新实例的启动参数；接管既有 Chrome 时 DrissionPage 不会重启或修改其实例。
        """
        from DrissionPage import ChromiumOptions, ChromiumPage
        from DrissionPage.common import Settings

        Settings.set_singleton_tab_obj(False)
        opts = ChromiumOptions(read_file=False)
        opts.set_argument("--disable-blink-features=AutomationControlled")
        opts.set_pref("excludeSwitches", ["enable-automation"])
        opts.set_pref("useAutomationExtension", False)
        opts.set_argument(f"--window-size={WINDOW_SIZE}")
        opts.set_argument("--lang=zh-CN")
        if headless:
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                    existing = True
            except OSError:
                existing = False
            if not existing:
                opts.headless()
        opts.set_user_data_path(str(profile))
        opts.set_local_port(port)
        try:
            page = ChromiumPage(addr_or_opts=opts)
        except Exception as exc:
            raise WorkerError("CHROME_LAUNCH_FAILED", f"Chrome 启动或接管失败（CDP 端口 {port}）：{exc}", {"port": port}) from exc
        self._page = page
        self._port = port
        try:
            page.set.timeouts(base=30, page_load=30, script=20)
        except Exception:
            pass
        pid = None
        try:
            pid = page.browser.process_id
        except Exception:
            pass
        self._pid = pid
        emit.log("info", f"Chrome 已就绪（CDP 端口 {port}" + (f"，pid {pid}" if pid else "") + "）")
        emit.login_state("pending", pid=pid)
        return page

    def _emit_login_cookies(self, page: Any, emit: Any) -> str | None:
        """探针通过后导出登录态三项：``login_state{ok}`` → ``cookies``（ARCH §9.6）；没有 wt2 视为失效。"""
        items = export_cookies(page.cookies(all_domains=True, all_info=True))
        if not any(i["name"] == "wt2" for i in items):
            raise WorkerError("COOKIE_EXPIRED", "探针已通过但未读到登录 Cookie（wt2），请重新登录")
        expires = cookie_expires_at(items)
        emit.login_state("ok", cookie_expires_at=expires)
        emit.cookies(items)
        emit.log("info", f"BOSS 登录态有效，已导出 {len(items)} 项 Cookie（{'、'.join(i['name'] for i in items)}）")
        return expires

    @staticmethod
    def _dom_description(page: Any) -> str:
        try:
            text = page.run_js(DETAIL_DOM_JS)
        except Exception:
            return ""
        text = decode_private_digits(str(text or ""))
        return text if len(text.strip()) > 20 else ""

    def _sleep(self, stop: StopToken, lo: float, hi: float) -> bool:
        """随机延迟（可被 stop 打断）；返回是否已被要求停止。``delay_scale`` 为 0 时不等待（测试）。"""
        return bool(stop.wait(draw_delay(lo, hi) * self.delay_scale))

    def _halted(self, stop: StopToken, run: _RunState) -> bool:
        return bool(stop.stopped or self._stop_requested or run.cap_reached)

    @staticmethod
    def _progress(
        emit: Any,
        run: _RunState,
        keyword: str,
        kw_index: int,
        kw_total: int,
        city: str,
        city_index: int,
        city_total: int,
        scrolls: int | None = None,
    ) -> None:
        fields = {
            "keyword": keyword,
            "keyword_index": kw_index,
            "keyword_total": kw_total,
            "city": city,
            "city_index": city_index,
            "city_total": city_total,
            "collected": len(run.cards),
            "added": run.added,
        }
        if scrolls is not None:
            fields["scrolls"] = scrolls
        emit.progress(**fields)

    @staticmethod
    def _flush(emit: Any, run: _RunState) -> None:
        """把已补全的岗位按 ≤ JOBS_BATCH_SIZE 条发出（ARCH §9.6）。"""
        for start in range(0, len(run.unsent), JOBS_BATCH_SIZE):
            emit.jobs_batch(run.unsent[start : start + JOBS_BATCH_SIZE])
        run.unsent = []

    def _safe_listen_stop(self, page: Any | None = None) -> None:
        """停掉页面监听；可能由主线程在 ``request_stop`` 里跨线程调用，任何异常都吞掉。"""
        target = page if page is not None else self._page
        try:
            target.listen.stop()
        except Exception:
            pass

    @staticmethod
    def _alive(page: Any) -> bool:
        try:
            page.title
            return True
        except Exception:
            return False

    def _require_alive(self, page: Any) -> None:
        if not self._alive(page):
            raise WorkerError("INTERNAL", "Chrome 在任务完成前已断开，请重新发起任务")

    @staticmethod
    def _check_page(page: Any) -> None:
        """Chrome 被关闭 / 命中安全验证页 → 终止（不绕过，浏览器保持打开）。"""
        try:
            url, title = page.url, page.title
        except Exception as exc:
            raise WorkerError("INTERNAL", f"Chrome 在任务完成前已不可用：{exc}") from exc
        if is_verify_page(url, title):
            raise WorkerError(
                "VERIFY_PAGE",
                "BOSS 要求安全验证：请在 Chrome 中手动完成验证后重新发起任务（本应用不会绕过验证）",
                {"url": url},
            )
