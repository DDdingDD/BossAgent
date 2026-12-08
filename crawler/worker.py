#!/usr/bin/env python
"""BossAgent Python sidecar（ARCH §5.6、§9.6、附录 B）。

协议：stdin 每行一个 JSON 命令；stdout 每行一个 JSON 事件；自身诊断只走 stderr。
`id` 由 Rust 生成并原样回显在 `done` / `error` 中，`seq` 由本进程递增——递增与写入在同一把锁内，跨线程严格单调。

线程模型：主线程只读 stdin 并分发。`ping` / `stop` / `ocr` 内联应答（`stop` 永不等工作线程）；
`login` / `collect` / `process_partial` 在**单个** daemon 工作线程执行，同时只允许一个（重复下发 → ``error(INTERNAL, busy)``）。
浏览器后端 :class:`boss_crawler.DrissionBackend` 在工作线程内懒创建。真实模式由主线程在进入 stdin 循环前
预导入 DrissionPage，避免 Windows 原生依赖在工作线程首次导入、主线程阻塞读 stdin 时卡死；
``--self-test`` 注入 :class:`FakeBackend` 回放协议剧本，并用 :class:`FakePage` 驱动真实的 ``collect`` / ``process_partial`` 循环（不等待、不碰浏览器、不导入 DrissionPage）；
``--import-check`` 只真实导入 DrissionPage 并打印版本（PyInstaller 打包后验收用，ADR-023）。
Chrome 由 sidecar 启动但**不关闭**：实例留给后续任务，由 Rust 在退出 / 删方向 /
他方向预检时关闭（§7.1、§4.4）。stdin EOF = Rust 要求退出。

`stop` 语义：省略 `id` 或 `id` 等于活动任务 → 置停止标志（任务在自己的下一个可中断点以 ``done{id, data:{stopped:true}}``
收尾，等于活动 id 时不另行回包）；其他 `id` → 立即回 ``done{id, data:{stopped:true}}``。
"""

from __future__ import annotations

import argparse
import io
import json
import os
import platform
import random
import re
import shutil
import sys
import tempfile
import threading
import time
from datetime import datetime
from pathlib import Path
from types import SimpleNamespace
from typing import Any, Callable
from urllib.parse import parse_qs, urlparse

from protocol import ERROR_CODES, WORKER_VERSION, Backend, JobResult, StopToken, WorkerError

# 每种命令的必填字段（附录 B）；缺失 → error(PARSE_ERROR)
REQUIRED_FIELDS: dict[str, tuple[str, ...]] = {
    "ping": ("id",),
    "login": ("id", "chrome_profile", "port"),
    "collect": ("id", "chrome_profile", "port", "keywords", "cities", "filters", "limits"),
    "stop": (),
    "process_partial": ("id", "file"),
    "ocr": ("id", "file"),
}
# 在工作线程执行、同一时间只允许一个的命令（process_partial 补详情要开详情页，PRD F-02-05）
JOB_KINDS = ("login", "collect", "process_partial")
# 每种事件的必填字段，供 --self-test 校验 golden 文件
EVENT_FIELDS: dict[str, tuple[str, ...]] = {
    "log": ("seq", "level", "message"),
    "progress": ("seq", "keyword", "keyword_index", "keyword_total", "city", "city_index", "city_total", "collected", "added"),
    "jobs_batch": ("seq", "items"),
    "login_state": ("seq", "state"),  # pid / cookie_expires_at 可选
    "cookies": ("seq", "items"),
    "done": ("seq", "id"),
    "error": ("seq", "code", "message"),
    "ocr_result": ("seq", "id", "text"),
}


class ActiveJob:
    """一个在途浏览器任务：停止标志 + 工作线程。"""

    __slots__ = ("id", "kind", "stop", "thread")

    def __init__(self, cmd_id: Any, kind: str) -> None:
        self.id = cmd_id
        self.kind = kind
        self.stop = threading.Event()
        self.thread: threading.Thread | None = None


class Emitter:
    """工作线程用的事件发射器：经 :meth:`Worker.emit` 加锁写 stdout，不带任务 id。"""

    def __init__(self, worker: Worker) -> None:
        self._worker = worker

    def log(self, level: str, message: str, **extra: Any) -> None:
        self._worker.emit({"type": "log", "level": level, "message": message, **extra})

    def progress(self, **fields: Any) -> None:
        self._worker.emit({"type": "progress", **fields})

    def login_state(self, state: str, pid: int | None = None, cookie_expires_at: str | None = None) -> None:
        self._worker.emit({"type": "login_state", "state": state, "pid": pid, "cookie_expires_at": cookie_expires_at})

    def cookies(self, items: list[dict[str, Any]]) -> None:
        self._worker.emit({"type": "cookies", "items": list(items)})

    def jobs_batch(self, items: list[dict[str, Any]]) -> None:
        self._worker.emit({"type": "jobs_batch", "items": list(items)})


class Worker:
    """按 `type` 分发命令；所有输出经 :meth:`emit` 单行写到 ``out``。

    ``backend=None`` 时在首个浏览器任务的工作线程内懒导入 :class:`boss_crawler.DrissionBackend`；
    ``--self-test`` 注入 :class:`FakeBackend`。
    """

    def __init__(self, out: io.TextIOBase, backend: Backend | None = None) -> None:
        self.out = out
        self.seq = 0
        self.backend = backend
        self._emit_lock = threading.Lock()
        self._active_lock = threading.Lock()
        self._backend_lock = threading.Lock()
        self._active: ActiveJob | None = None

    @property
    def active(self) -> ActiveJob | None:
        with self._active_lock:
            return self._active

    def emit(self, event: dict[str, Any]) -> None:
        # seq 递增与写入必须在同一把锁内：工作线程与主线程并发写时不得乱序或交错
        with self._emit_lock:
            self.seq += 1
            line = {"seq": self.seq, **event}
            self.out.write(json.dumps(line, ensure_ascii=False, separators=(",", ":")) + "\n")
            self.out.flush()

    def done(self, cmd_id: Any, *, stats: dict[str, Any] | None = None, data: Any = None, partial_file: str | None = None) -> None:
        event: dict[str, Any] = {"type": "done", "id": cmd_id}
        if stats is not None:
            event["stats"] = stats
        if data is not None:
            event["data"] = data
        if partial_file is not None:
            event["partial_file"] = partial_file
        self.emit(event)

    def error(self, cmd_id: Any, code: str, message: str, detail: Any = None) -> None:
        assert code in ERROR_CODES, code
        event: dict[str, Any] = {"type": "error", "id": cmd_id, "code": code, "message": message}
        if detail is not None:
            event["detail"] = detail
        self.emit(event)

    # ---- 命令入口 ------------------------------------------------------------

    def handle_line(self, line: str) -> None:
        line = line.strip()
        if not line:
            return
        try:
            cmd = json.loads(line)
        except json.JSONDecodeError as exc:
            self.error(None, "PARSE_ERROR", f"命令行不是合法 JSON：{exc}")
            return
        self.handle(cmd)

    def handle(self, cmd: Any) -> None:
        if not isinstance(cmd, dict) or not isinstance(cmd.get("type"), str):
            self.error(None, "PARSE_ERROR", "命令必须是含字符串 type 的 JSON 对象")
            return
        kind = cmd["type"]
        handler = getattr(self, f"handle_{kind}", None)
        if kind not in REQUIRED_FIELDS or handler is None:
            self.error(cmd.get("id"), "INTERNAL", f"未知命令类型：{kind}")
            return
        missing = [k for k in REQUIRED_FIELDS[kind] if k not in cmd]
        if missing:
            self.error(cmd.get("id"), "PARSE_ERROR", f"{kind} 缺少字段：{', '.join(missing)}")
            return
        handler(cmd)

    def handle_ping(self, cmd: dict[str, Any]) -> None:
        data: dict[str, Any] = {
            "pong": True,
            "python": platform.python_version(),
            "worker_version": WORKER_VERSION,
        }
        if cmd.get("env_keys"):
            # ARCH §14.1 子进程 env 验证：只回显键名，不回显值
            data["env_keys"] = sorted(os.environ)
        self.done(cmd["id"], data=data)

    def handle_stop(self, cmd: dict[str, Any]) -> None:
        cmd_id = cmd.get("id")
        job = self.active
        if job is not None and (cmd_id is None or cmd_id == job.id):
            job.stop.set()
            backend = self.backend
            if backend is not None:
                backend.request_stop()
            if cmd_id is not None:
                return  # 等于活动 id：由任务自己的 done{id, data:{stopped:true}} 应答，不重复回包
        if cmd_id is not None:
            self.done(cmd_id, data={"stopped": True})

    def handle_login(self, cmd: dict[str, Any]) -> None:
        self._start_job("login", cmd)

    def handle_collect(self, cmd: dict[str, Any]) -> None:
        self._start_job("collect", cmd)

    def handle_process_partial(self, cmd: dict[str, Any]) -> None:
        self._start_job("process_partial", cmd)

    def handle_ocr(self, cmd: dict[str, Any]) -> None:
        self.error(cmd["id"], "INTERNAL", "ocr 尚未实现（M3+）")

    # ---- 工作线程 ------------------------------------------------------------

    def _start_job(self, kind: str, cmd: dict[str, Any]) -> None:
        job = ActiveJob(cmd["id"], kind)
        job.thread = threading.Thread(target=self._run_job, args=(job, cmd), name=f"bossagent-{kind}", daemon=True)
        with self._active_lock:
            busy = self._active
            if busy is None:
                self._active = job
        if busy is not None:
            self.error(cmd["id"], "INTERNAL", f"busy：{busy.kind} 任务 {busy.id} 仍在执行，同一时间只允许一个浏览器任务")
            return
        job.thread.start()

    def _run_job(self, job: ActiveJob, cmd: dict[str, Any]) -> None:
        emit = Emitter(self)
        try:
            backend = self._backend()
            result = getattr(backend, job.kind)(cmd, StopToken(job.stop), emit)
        except WorkerError as exc:
            outcome = ("error", exc)
        except Exception as exc:  # 未预期异常：不让线程静默死亡；消息只含异常类型与文本，不含 Cookie
            outcome = ("error", WorkerError("INTERNAL", f"{type(exc).__name__}: {exc}"))
        else:
            outcome = ("done", result)
        # 先释放名额再发终态：Rust 收到 done / error 后可立即下发下一任务
        with self._active_lock:
            if self._active is job:
                self._active = None
        try:
            if outcome[0] == "done":
                result = outcome[1]
                self.done(cmd["id"], stats=result.stats, data=result.data, partial_file=result.partial_file)
            else:
                exc = outcome[1]
                self.error(cmd["id"], exc.code, exc.message, exc.detail)
        except OSError:
            print("worker stdout closed; dropping terminal event", file=sys.stderr, flush=True)

    def _backend(self) -> Backend:
        with self._backend_lock:
            if self.backend is None:
                from boss_crawler import DrissionBackend

                self.backend = DrissionBackend()
            return self.backend

    def wait(self, timeout: float | None = None) -> bool:
        """等待活动任务的线程结束（--self-test 用）；返回是否在期限内结束。"""
        job = self.active
        if job is None or job.thread is None:
            return True
        job.thread.join(timeout)
        return not job.thread.is_alive()


def run(worker: Worker, stdin: io.TextIOBase) -> None:
    for line in stdin:
        worker.handle_line(line)
    # stdin 关闭 = Rust 要求退出：通知在途任务收尾，并打断后端可能阻塞的浏览器等待
    job = worker.active
    if job is not None:
        job.stop.set()
        backend = worker.backend
        if backend is not None:
            backend.request_stop()


# ---- --self-test ----------------------------------------------------------------

FAKE_PID = 4242
FAKE_EXPIRES = "2026-12-09T00:00:00+08:00"

Step = Callable[["Emitter", StopToken], None]


def _data_dir() -> Path:
    """数据文件所在目录：源码运行时是本文件所在目录，PyInstaller one-dir 打包后是 ``sys._MEIPASS``（``_internal/``）。"""
    return Path(getattr(sys, "_MEIPASS", Path(__file__).resolve().parent))


def _golden(name: str) -> list[dict[str, Any]]:
    path = _data_dir() / "golden" / name
    rows = [json.loads(l) for l in path.read_text(encoding="utf-8").splitlines() if l.strip()]
    return rows


def _fake_job() -> dict[str, Any]:
    return {"boss_job_id": "w123456789", "encrypt_job_id": "abcXYZ", "title": "Rust 后端工程师", "company": "示例科技", "city": "上海", "salary_desc": "20-35K·14薪"}


def _login_ok_steps() -> list[Step]:
    def ready(emit: Emitter, stop: StopToken) -> None:
        emit.log("info", f"Chrome 已就绪（CDP 端口 9333，pid {FAKE_PID}）")
        emit.login_state("pending", pid=FAKE_PID)

    def opened(emit: Emitter, stop: StopToken) -> None:
        emit.log("info", "已打开 BOSS 登录页，请在 Chrome 中完成登录")

    def confirmed(emit: Emitter, stop: StopToken) -> None:
        emit.login_state("ok", cookie_expires_at=FAKE_EXPIRES)

    def cookies(emit: Emitter, stop: StopToken) -> None:
        emit.cookies(
            [
                {"name": "wt2", "value": "fake-wt2", "domain": ".zhipin.com", "expires_at": FAKE_EXPIRES},
                {"name": "__zp_stoken__", "value": "fake-stoken", "domain": ".zhipin.com", "expires_at": None},
            ]
        )

    return [ready, opened, confirmed, cookies]


def _collect_steps() -> list[Step]:
    def start(emit: Emitter, stop: StopToken) -> None:
        emit.log("info", "开始采集：Rust × 上海", keyword="Rust", city="上海")

    def progress(emit: Emitter, stop: StopToken) -> None:
        emit.progress(keyword="Rust", keyword_index=0, keyword_total=1, city="上海", city_index=0, city_total=1, collected=1, added=1)

    def batch(emit: Emitter, stop: StopToken) -> None:
        emit.jobs_batch([_fake_job()])

    return [start, progress, batch]


def _process_partial_steps() -> list[Step]:
    def batch(emit: Emitter, stop: StopToken) -> None:
        emit.jobs_batch([_fake_job()])

    return [batch]


class FakeBackend(Backend):
    """脚本化后端（--self-test）：按剧本回放事件，不碰浏览器；``request_stop`` 只计数。

    ``login_steps`` / ``collect_steps`` / ``process_partial_steps`` 是步骤列表，或每次任务调用时返回列表的函数
    （用于「第一次慢、之后快」之类剧本）。剧本执行中若停止已置位，任务以 ``stopped`` 收尾。
    """

    def __init__(self, login_steps: Any = None, collect_steps: Any = None, process_partial_steps: Any = None) -> None:
        self.login_steps = login_steps if login_steps is not None else _login_ok_steps()
        self.collect_steps = collect_steps if collect_steps is not None else _collect_steps()
        self.process_partial_steps = process_partial_steps if process_partial_steps is not None else _process_partial_steps()
        self.stop_requests = 0

    def login(self, cmd: dict[str, Any], stop: StopToken, emit: Emitter) -> JobResult:
        return self._play(self.login_steps, stop, emit, "data")

    def collect(self, cmd: dict[str, Any], stop: StopToken, emit: Emitter) -> JobResult:
        return self._play(self.collect_steps, stop, emit, "stats")

    def process_partial(self, cmd: dict[str, Any], stop: StopToken, emit: Emitter) -> JobResult:
        return self._play(self.process_partial_steps, stop, emit, "stats")

    def request_stop(self) -> None:
        self.stop_requests += 1

    @staticmethod
    def _play(steps: Any, stop: StopToken, emit: Emitter, field: str) -> JobResult:
        steps = steps() if callable(steps) else steps
        for step in steps:
            if stop.stopped:
                break
            step(emit, stop)
        if stop.stopped:
            if field == "data":
                return JobResult(data={"stopped": True})
            return JobResult(stats={"collected": 0, "added": 0, "detail_fetched": 0, "stopped": True})
        if field == "data":
            return JobResult(data={"cookie_expires_at": FAKE_EXPIRES})
        return JobResult(stats={"collected": 1, "added": 1, "detail_fetched": 1, "stopped": False})


def _blocking_backend(*, raise_after_start: Exception | None = None) -> tuple[FakeBackend, threading.Event]:
    """登录剧本永远阻塞（直到 stop）的后端；返回它和「剧本已开始」事件。"""
    started = threading.Event()

    def block(emit: Emitter, stop: StopToken) -> None:
        emit.log("info", "慢速登录开始")
        started.set()
        if raise_after_start is not None:
            raise raise_after_start
        stop.wait(30)

    return FakeBackend(login_steps=[block]), started


def _events(buf: io.StringIO) -> list[dict[str, Any]]:
    return [json.loads(l) for l in buf.getvalue().split("\n") if l]


def _login_cmd(cmd_id: str) -> dict[str, Any]:
    return {"type": "login", "id": cmd_id, "chrome_profile": "<HOME>/projects/p_1/.chrome_profile", "port": 9333}


def _collect_cmd(profile: str, **overrides: Any) -> dict[str, Any]:
    cmd: dict[str, Any] = {
        "type": "collect",
        "id": "c9",
        "chrome_profile": f"{profile}/.chrome_profile",
        "port": 9333,
        "keywords": ["Rust"],
        "cities": {"上海": 101020100},
        "filters": {"salary": "405", "experience": "", "position": "0"},
        "limits": {"new_job_target": 40, "max_jobs": 100, "max_scrolls": 3},
        "existing_job_ids": ["eid1"],
    }
    cmd.update(overrides)
    return cmd


def _card(n: int) -> dict[str, Any]:
    """列表 API 的岗位卡片（字段名同 ``joblist.json``）。"""
    return {
        "encryptJobId": f"eid{n}",
        "jobName": f"Rust 工程师 {n}",
        "brandName": f"示例科技 {n}",
        "cityName": "上海",
        "areaDistrict": "杨浦区",
        "salaryDesc": "20-35K·14薪",
        "jobExperience": "3-5年",
        "jobDegree": "本科",
        "skills": ["Rust", "Tokio"],
        "welfareList": ["五险一金"],
        "securityId": f"sec-{n}",
        "brandIndustry": "互联网",
        "brandScaleName": "10000人以上",
        "brandStageName": "已上市",
        "bossName": "张女士",
        "bossTitle": "HR",
        "bossAvatar": "https://example.com/avatar.png",
    }


def _jd(n: int = 150) -> str:
    return ("负责后端服务的开发与维护，参与需求评审与技术方案设计，完成模块编码与单元测试。" * 10)[:n]


def _detail_body(desc: str) -> dict[str, Any]:
    return {"code": 0, "zpData": {"jobInfo": {"postDescription": desc}}}


class _FakeTab:
    """探针标签页：只提供 ``html`` 与 ``close``。"""

    def __init__(self, html: str) -> None:
        self.html = html
        self.closed = False

    def close(self) -> None:
        self.closed = True


class _FakePacket:
    """DrissionPage ``DataPacket`` 的最小替身：``response.body``。"""

    def __init__(self, body: Any) -> None:
        self.response = SimpleNamespace(body=body)


class _FakeListener:
    """DrissionPage ``page.listen`` 的最小替身：``start`` 清空队列；``push`` 只在监听中且 URL 命中目标时入队；``wait`` 立即返回队首或 False。"""

    def __init__(self) -> None:
        self.listening = False
        self.targets: list[str] = []
        self.starts = 0
        self.stops = 0
        self._queue: list[_FakePacket] = []

    def start(self, targets: Any) -> None:
        self.targets = [targets] if isinstance(targets, str) else list(targets or [])
        self._queue = []
        self.listening = True
        self.starts += 1

    def stop(self) -> None:
        self.listening = False
        self._queue = []
        self.stops += 1

    def push(self, url: str, body: Any) -> None:
        if self.listening and any(t in url for t in self.targets):
            self._queue.append(_FakePacket(body))

    def wait(self, count: int = 1, timeout: float | None = None) -> Any:
        if not self.listening:
            raise RuntimeError("not listening")
        return self._queue.pop(0) if self._queue else False


class FakePage:
    """浏览器页面替身（``get`` / ``set.cookies`` / ``listen`` / ``scroll`` / ``run_js`` / ``cookies`` / ``new_tab``）。

    ``pages``：``{(关键词, 城市码): [首屏卡片, 滚动 1 屏后的响应, …]}``，用尽的屏不再产生响应；
    ``details``：``{encrypt_job_id: detail.json 响应体 | None}``，None 表示没有响应（走 DOM 兜底），缺省给完整 JD；
    ``dom``：``{encrypt_job_id: DOM 文本}``；``on_get`` 钩子用于在打开某页时制造并发（如下发 stop）。
    """

    def __init__(
        self,
        pages: dict[tuple[str, str], list[list[dict[str, Any]]]] | None = None,
        *,
        logged_in: bool = True,
        verify: bool = False,
        on_get: Callable[[str], None] | None = None,
    ) -> None:
        self.pages = pages or {}
        self.details: dict[str, Any] = {}
        self.dom: dict[str, str] = {}
        self.listen = _FakeListener()
        self.scroll = SimpleNamespace(down=self._scroll, up=lambda px: None, to_bottom=self._scroll)
        self.logged_in = logged_in
        self.verify = verify
        self.on_get = on_get
        self.gets: list[str] = []
        self.cookie_sets: list[list[dict[str, Any]]] = []
        self.set = SimpleNamespace(cookies=self._set_cookies)
        self.scrolls = 0
        self.title = "about:blank"
        self._url = "about:blank"
        self._screens: list[list[dict[str, Any]]] = []

    @property
    def url(self) -> str:
        return self._url

    @staticmethod
    def _current_eid(url: str) -> str:
        return url.rsplit("/", 1)[-1].removesuffix(".html")

    def _fire(self, url: str, body: Any) -> None:
        self.listen.push(url, body)

    def _next_screen(self) -> None:
        if self._screens:
            self._fire("https://www.zhipin.com/wapi/zpgeek/search/joblist.json", {"code": 0, "zpData": {"jobList": self._screens.pop(0)}})

    def get(self, url: str) -> None:
        self.gets.append(url)
        self._url = url
        if self.on_get is not None:
            self.on_get(url)
        if "/web/geek/job" in url:
            self.title = "安全验证" if self.verify else "职位列表"
            query = parse_qs(urlparse(url).query)
            self._screens = list(self.pages.get((query["query"][0], query["city"][0]), []))
            self._next_screen()
        elif "/job_detail/" in url:
            self.title = "安全验证" if self.verify else "职位详情"
            eid = self._current_eid(url)
            if eid in self.details and self.details[eid] is None:
                return  # 没有响应
            self._fire("https://www.zhipin.com/wapi/zpgeek/job/detail.json", self.details.get(eid, _detail_body(_jd())))

    def _scroll(self, px: int | None = None) -> None:
        self.scrolls += 1
        self._next_screen()

    def run_js(self, script: str) -> Any:
        if "job-sec-text" in script and "/job_detail/" in self._url:
            return self.dom.get(self._current_eid(self._url), "")
        return ""

    def new_tab(self, url: str) -> _FakeTab:
        return _FakeTab('<pre>{"code":0,"zpData":{}}</pre>' if self.logged_in else "<html>请登录</html>")

    def _set_cookies(self, cookies: list[dict[str, Any]]) -> None:
        self.cookie_sets.append([dict(cookie) for cookie in cookies])

    def cookies(self, **kwargs: Any) -> list[dict[str, Any]]:
        return [{"name": "wt2", "value": "fake-wt2", "domain": ".zhipin.com", "expires": 1800000000}]


def _real_backend(page: FakePage) -> Any:
    """真实的 ``DrissionBackend``（随机延迟缩放为 0），页面换成 :class:`FakePage`——跳过会导入 DrissionPage 的 ``_attach``。"""
    from boss_crawler import DrissionBackend

    backend = DrissionBackend(delay_scale=0)
    backend._page, backend._pid, backend._port = page, FAKE_PID, 9333
    return backend


def self_test() -> int:
    failures: list[str] = []

    def check(cond: bool, message: str) -> None:
        if not cond:
            failures.append(message)

    # 1. 分发器回放 golden 命令：合法 / 非法命令都得到单行 JSON，seq 递增；login / collect 在工作线程完成
    buf = io.StringIO()
    w = Worker(buf, backend=FakeBackend())
    commands = _golden("sidecar_commands.jsonl")
    for cmd in commands:
        w.handle(cmd)
        if cmd["type"] in JOB_KINDS:
            check(w.wait(5), f"{cmd['type']} 任务应在 5 s 内结束")
    w.handle_line("   ")  # 空行忽略
    w.handle_line("not json")
    w.handle_line('{"type":"nope","id":"x9"}')
    w.handle_line('{"type":"ping"}')  # 缺 id
    w.handle_line('{"type":"collect","id":"c3"}')  # 缺多数字段
    w.handle_line('{"type":"process_partial","id":"pp0"}')  # 缺 file
    lines = buf.getvalue().split("\n")
    check(lines[-1] == "", "输出应以换行结束")
    events = [json.loads(l) for l in lines if l]
    check([e["seq"] for e in events] == list(range(1, len(events) + 1)), "seq 必须从 1 连续递增")
    check(all("\n" not in l for l in lines), "每个事件只占一行")
    # done(c1) · login(c2)：log/pending/log/ok/cookies/done · collect(c3)：log/progress/jobs_batch/done · done(c4) · process_partial(c5)：jobs_batch/done · error(c6) · login(c7)：同上 · 5 个 error
    expected_types = ["done", "log", "login_state", "log", "login_state", "cookies", "done", "log", "progress", "jobs_batch", "done", "done", "jobs_batch", "done", "error", "log", "login_state", "log", "login_state", "cookies", "done"] + ["error"] * 5
    check([e["type"] for e in events] == expected_types, f"回放类型不符：{[e['type'] for e in events]}")
    check(events[0]["data"]["pong"] is True and events[0]["data"]["worker_version"] == WORKER_VERSION, "ping 回包")
    check(events[2]["state"] == "pending" and events[2]["pid"] == FAKE_PID, "login 先报 login_state pending + pid")
    check(events[4]["state"] == "ok" and events[4]["cookie_expires_at"] == FAKE_EXPIRES and events[4]["pid"] is None, "login_state ok 带到期时间")
    check([i["name"] for i in events[5]["items"]] == ["wt2", "__zp_stoken__"], "cookies 事件")
    check(events[6]["id"] == "c2" and events[6]["data"] == {"cookie_expires_at": FAKE_EXPIRES}, "login 以 done 收尾")
    check(events[7]["keyword"] == "Rust" and events[7]["city"] == "上海", "collect 日志带 keyword / city")
    check(events[8]["collected"] == 1 and events[8]["keyword_total"] == 1, "progress 字段")
    check(events[9]["items"][0]["boss_job_id"] == "w123456789", "jobs_batch 字段")
    check(events[10]["id"] == "c3" and events[10]["stats"]["collected"] == 1 and events[10]["stats"]["stopped"] is False, "collect 以 done{stats} 收尾")
    check(events[11]["data"] == {"stopped": True} and events[11]["id"] == "c4", "无活动任务时 stop{id} 立即回包")
    check(events[13]["id"] == "c5" and events[13]["stats"]["stopped"] is False and "partial_file" not in events[13], "process_partial 在工作线程以 done{stats} 收尾")
    check(events[14]["code"] == "INTERNAL" and events[14]["id"] == "c6", "ocr 尚未实现")
    check(events[16]["state"] == "pending" and events[18]["state"] == "ok" and events[20]["id"] == "c7", "带 Cookie / headless 的 golden login 回放")
    check(events[21]["code"] == "PARSE_ERROR" and events[21]["id"] is None, "非 JSON 行 → PARSE_ERROR 无 id")
    check(events[22]["code"] == "INTERNAL" and events[22]["id"] == "x9", "未知命令 → INTERNAL")
    check(events[23]["code"] == "PARSE_ERROR" and events[23]["id"] is None, "缺 id 的 ping → PARSE_ERROR")
    check(events[24]["code"] == "PARSE_ERROR" and "keywords" in events[24]["message"], "collect 缺字段逐项列出")
    check(events[25]["code"] == "PARSE_ERROR" and events[25]["id"] == "pp0" and "file" in events[25]["message"], "process_partial 缺 file → PARSE_ERROR")
    check(w.active is None, "回放结束后没有在途任务")

    # 2. env 回显：只含键名
    buf2 = io.StringIO()
    Worker(buf2).handle({"type": "ping", "id": "e1", "env_keys": True})
    keys = json.loads(buf2.getvalue())["data"]["env_keys"]
    check(keys == sorted(set(keys)), "env_keys 为排序后的键名")
    check("PATH" in keys or "Path" in keys, "继承 PATH")

    # 3. stop 打断慢速登录：1 s 内 done{stopped}，stop 不等工作线程，之后的命令照常受理
    buf3 = io.StringIO()
    started3 = threading.Event()
    calls: list[int] = []

    def block3(emit: Emitter, stop: StopToken) -> None:
        emit.log("info", "慢速登录开始")
        started3.set()
        calls.append(1)
        stop.wait(30)

    # 第一次登录阻塞直到 stop，之后的登录走成功剧本
    backend3 = FakeBackend(login_steps=lambda: [block3] if not calls else _login_ok_steps())
    w3 = Worker(buf3, backend=backend3)
    w3.handle(_login_cmd("l1"))
    check(started3.wait(2), "慢速登录应已开始")
    t0 = time.monotonic()
    w3.handle({"type": "stop"})
    check(w3.wait(2), "stop 后任务应尽快结束")
    check(time.monotonic() - t0 < 1.0, "stop 必须在 1 s 内让任务收尾")
    ev3 = _events(buf3)
    check(ev3[-1]["type"] == "done" and ev3[-1]["id"] == "l1" and ev3[-1]["data"] == {"stopped": True}, f"停止后应 done{{stopped:true}}：{ev3[-1]}")
    check(backend3.stop_requests == 1, "stop 应调用 backend.request_stop 一次")
    check(w3.active is None, "停止后没有在途任务")
    w3.handle({"type": "ping", "id": "p2"})
    check(_events(buf3)[-1]["id"] == "p2", "stop 之后 ping 立即应答")
    w3.handle(_login_cmd("l2"))
    check(w3.wait(5), "停止后的新登录任务应正常完成")
    ev3 = _events(buf3)
    check(ev3[-1]["type"] == "done" and ev3[-1]["id"] == "l2" and ev3[-1]["data"] == {"cookie_expires_at": FAKE_EXPIRES}, "新登录任务成功")

    # 4. busy 拒绝；其他 id 的 stop 不影响在途任务；等于活动 id 的 stop 由任务自己的 done 应答且只回一次
    buf4 = io.StringIO()
    backend4, started4 = _blocking_backend()
    w4 = Worker(buf4, backend=backend4)
    w4.handle(_login_cmd("l1"))
    check(started4.wait(2), "慢速登录应已开始")
    w4.handle(_login_cmd("l2"))
    ev4 = _events(buf4)
    check(ev4[-1]["type"] == "error" and ev4[-1]["id"] == "l2" and ev4[-1]["code"] == "INTERNAL" and "busy" in ev4[-1]["message"], "重复下发应 busy 拒绝")
    w4.handle({"type": "stop", "id": "l9"})
    ev4 = _events(buf4)
    check(ev4[-1]["type"] == "done" and ev4[-1]["id"] == "l9" and ev4[-1]["data"] == {"stopped": True}, "其他 id 的 stop 立即回包")
    check(w4.active is not None and w4.active.id == "l1" and not w4.active.stop.is_set(), "其他 id 的 stop 不得停止在途任务")
    check(backend4.stop_requests == 0, "其他 id 的 stop 不得调用 request_stop")
    w4.handle({"type": "stop", "id": "l1"})
    check(w4.wait(2), "等于活动 id 的 stop 应停止任务")
    ev4 = _events(buf4)
    dones = [e for e in ev4 if e["type"] == "done" and e["id"] == "l1"]
    check(len(dones) == 1 and dones[0]["data"] == {"stopped": True}, "等于活动 id 的 stop 只回一次 done{stopped}")
    check(backend4.stop_requests == 1, "等于活动 id 的 stop 调用 request_stop")

    # 4b. stdin EOF 与 stop 一样：置停止标志并调用 backend.request_stop，打断在途浏览器等待
    buf_eof = io.StringIO()
    backend_eof, _ = _blocking_backend()
    w_eof = Worker(buf_eof, backend=backend_eof)
    run(w_eof, io.StringIO(json.dumps(_login_cmd("eof1"), ensure_ascii=False) + "\n"))
    check(w_eof.wait(2), "stdin EOF 后在途任务应收尾")
    ev_eof = _events(buf_eof)
    check(backend_eof.stop_requests == 1, "stdin EOF 应调用 backend.request_stop 一次")
    check(ev_eof[-1]["type"] == "done" and ev_eof[-1]["id"] == "eof1" and ev_eof[-1]["data"] == {"stopped": True}, f"stdin EOF → done{{stopped:true}}：{ev_eof[-1]}")

    # 5. 跨线程 seq：工作线程持续发日志时主线程并发应答 ping，seq 仍连续
    buf5 = io.StringIO()

    def ticker(emit: Emitter, stop: StopToken) -> None:
        for i in range(25):
            emit.log("info", f"tick {i}")
            if stop.wait(0.01):
                break

    w5 = Worker(buf5, backend=FakeBackend(login_steps=[ticker]))
    w5.handle(_login_cmd("l1"))
    for i in range(20):
        w5.handle({"type": "ping", "id": f"p{i}"})
    w5.handle({"type": "stop"})
    check(w5.wait(2), "tick 任务应被 stop 结束")
    ev5 = _events(buf5)
    check([e["seq"] for e in ev5] == list(range(1, len(ev5) + 1)), "跨线程 seq 必须严格连续")
    check(len([e for e in ev5 if e["type"] == "done" and str(e["id"]).startswith("p")]) == 20, "20 个 ping 都得到应答")

    # 6. 后端异常 → error{INTERNAL, 类型: 文本}，worker 继续可用；WorkerError 原样映射
    buf6 = io.StringIO()
    backend6, started6 = _blocking_backend(raise_after_start=RuntimeError("boom"))
    w6 = Worker(buf6, backend=backend6)
    w6.handle(_login_cmd("l1"))
    check(w6.wait(2), "异常任务应结束")
    ev6 = _events(buf6)
    check(ev6[-1]["type"] == "error" and ev6[-1]["id"] == "l1" and ev6[-1]["code"] == "INTERNAL" and ev6[-1]["message"] == "RuntimeError: boom", f"未预期异常映射：{ev6[-1]}")
    check(w6.active is None, "异常后没有在途任务")
    w6.handle({"type": "ping", "id": "p1"})
    check(_events(buf6)[-1]["id"] == "p1", "异常后 ping 仍应答")

    def verify(emit: Emitter, stop: StopToken) -> None:
        raise WorkerError("VERIFY_PAGE", "BOSS 要求安全验证", {"url": "https://www.zhipin.com/security/security-check.html"})

    buf7 = io.StringIO()
    w7 = Worker(buf7, backend=FakeBackend(login_steps=[verify]))
    w7.handle(_login_cmd("l2"))
    check(w7.wait(2), "VERIFY_PAGE 任务应结束")
    ev7 = _events(buf7)
    check(ev7[-1]["code"] == "VERIFY_PAGE" and ev7[-1]["detail"]["url"].endswith("security-check.html"), "WorkerError 的 code / detail 原样映射")

    # 7. golden 事件：附录 B 必填字段齐全、错误码在枚举内
    kinds = set()
    for ev in _golden("sidecar_events.jsonl"):
        kind = ev["type"]
        kinds.add(kind)
        missing = [k for k in EVENT_FIELDS[kind] if k not in ev]
        check(not missing, f"{kind} 缺字段 {missing}")
        if kind == "error":
            check(ev["code"] in ERROR_CODES, f"错误码不在枚举内：{ev['code']}")
    check(kinds == set(EVENT_FIELDS), f"golden 事件类型不全：{sorted(set(EVENT_FIELDS) - kinds)}")
    pending = [e for e in _golden("sidecar_events.jsonl") if e["type"] == "login_state" and e["state"] == "pending"]
    check(len(pending) == 1 and isinstance(pending[0].get("pid"), int), "golden 的 login_state pending 行带 pid")

    # 8. boss_crawler 纯函数（模块级不触碰 DrissionPage）：探针解析、cookie 导出形状与 Rust `ExportedCookie` 一致
    from boss_crawler import cookie_expires_at, export_cookies, is_verify_page, parse_boss_auth_response

    check(parse_boss_auth_response('<pre>{"code":0,"zpData":{"a":1}}</pre>') == {"code": 0, "zpData": {"a": 1}}, "探针 <pre> JSON code 0 → 已登录")
    check(parse_boss_auth_response('<pre>{&quot;code&quot;:&quot;0&quot;,&quot;zpData&quot;:{}}</pre>') is not None, "HTML 实体转义 + 字符串 code 也算已登录")
    check(parse_boss_auth_response('<pre>{"code":37,"zpData":null}</pre>') is None, "风控码 37 → 未登录")
    check(parse_boss_auth_response('{"code":0,"message":"success"}') is None, "无 zpData → 未登录")
    check(parse_boss_auth_response("<html><body>登录</body></html>") is None, "非 JSON → 未登录")
    check(parse_boss_auth_response(None) is None, "空页面 → 未登录")
    exported = export_cookies(
        [
            {"name": "wt2", "value": "v", "domain": ".zhipin.com", "expires": 1800000000.5},
            {"name": "__zp_stoken__", "value": "s", "domain": "www.zhipin.com", "expires": -1},
            {"name": "bst", "value": "", "domain": ".zhipin.com", "expires": 1},
            {"name": "__guid", "value": "g", "domain": ".zhipin.com", "expires": 1},
            {"name": "wt2", "value": "x", "domain": "example.com", "expires": 1},
            {"name": "wt2", "value": "evil", "domain": "evilzhipin.com", "expires": 1},
            {"name": "wt2", "value": "evil", "domain": "zhipin.com.evil.com", "expires": 1},
        ]
    )
    check([i["name"] for i in exported] == ["wt2", "__zp_stoken__"], f"只导出登录态三项且值非空，evilzhipin.com / zhipin.com.evil.com 不得混入：{[i['name'] for i in exported]}")
    root_cookie = export_cookies([{"name": "bst", "value": "b", "domain": "zhipin.com", "expires": -1}])
    check([i["domain"] for i in root_cookie] == ["zhipin.com"], "裸域 zhipin.com 是合法 Cookie 域")
    check(all(set(i) == {"name", "value", "domain", "expires_at"} for i in exported), "导出字段固定为 name / value / domain / expires_at")
    exported_meta = export_cookies([{"name": "wt2", "value": "v", "domain": ".zhipin.com", "expires": -1, "path": "/", "secure": False, "httpOnly": True}])
    check(exported_meta[0]["path"] == "/" and exported_meta[0]["secure"] is False and exported_meta[0]["http_only"] is True, "导出保留 path / secure，并把 CDP httpOnly 映射为 http_only")
    check(re.fullmatch(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}[+-]\d{2}:\d{2}", exported[0]["expires_at"]) and "2027-01-1" in exported[0]["expires_at"], f"到期时间为本地时区 ISO：{exported[0]['expires_at']}")
    check(exported[1]["expires_at"] is None, "会话 cookie（expires -1）→ expires_at null")
    check(cookie_expires_at(exported) == exported[0]["expires_at"] and cookie_expires_at([exported[1]]) is None, "到期取三项最晚者")
    check(is_verify_page("https://www.zhipin.com/security/security-check.html", ""), "security-check URL → 验证页")
    check(is_verify_page("", "安全验证"), "标题含「安全验证」→ 验证页")
    check(not is_verify_page("https://www.zhipin.com/web/user/?ka=header-login", "BOSS直聘 - 登录"), "登录页不是验证页")

    # 9. collect 纯函数：搜索 URL / 筛选、limits 防御、字体解码、卡片抽取、JobItem 形状、断点快照（不碰浏览器）
    tmp = tempfile.mkdtemp(prefix="bossagent-selftest-")
    from boss_crawler import (
        DEFAULT_LIMITS,
        PARTIAL_FILE_NAME,
        RAW_MAX_BYTES,
        _RunState,
        build_search_url,
        bounded_raw,
        clean_cities,
        clean_keywords,
        decode_private_digits,
        describe_filters,
        description_length,
        draw_delay,
        extract_jobs_from_api,
        job_item,
        parse_limits,
        parse_partial,
        partial_path_for,
        post_description,
        post_job_info,
        write_partial,
    )

    url = build_search_url("Rust 后端", 101020100, {"salary": "405", "experience": "104", "position": "", "jobType": "0", "degree": "２０２", "scale": None})
    check(url == "https://www.zhipin.com/web/geek/job?query=Rust+%E5%90%8E%E7%AB%AF&city=101020100&salary=405&experience=104", f"搜索 URL 只带纯 ASCII 数字筛选：{url}")
    check(build_search_url("Rust", 101020100) == "https://www.zhipin.com/web/geek/job?query=Rust&city=101020100", "无筛选参数")
    check(describe_filters({"salary": "405", "experience": "104", "degree": "", "stage": "0"}) == "薪资 405、经验 104", "筛选摘要只列生效项")
    check(parse_limits(None) == DEFAULT_LIMITS, "limits 缺失 → 默认")
    check(parse_limits({"new_job_target": "7", "max_jobs": 0, "max_scrolls": 10_000}) == {"new_job_target": 7, "max_jobs": 1, "max_scrolls": 100}, "limits 夹到范围")
    check(parse_limits({"max_jobs": "abc"})["max_jobs"] == DEFAULT_LIMITS["max_jobs"], "非数字回默认")
    check(decode_private_digits("K") == "50K" and decode_private_digits("20-35K") == "20-35K", "私有区数字解码且幂等")
    check(description_length(_jd(150)) == 150 and description_length("职位描述 " * 30) == 0 and description_length("来自BOSS直聘\n\n微信扫码分享") == 0, "字数口径：去噪音、不计空白")
    delays = [draw_delay(0.8, 1.8, random.Random(7)) for _ in range(2000)]
    check(min(delays) >= 0.64 and max(delays) < 6 and 1.2 < sum(delays) / len(delays) < 1.5, "随机延迟：下限 0.8×0.8，均值约 1.3 s，偶发 +1–3 s")
    cards = extract_jobs_from_api(
        {
            "zpData": {
                "jobList": [
                    _card(1),
                    {"encryptJobId": "", "jobName": "x", "brandName": "y"},
                    {"encryptJobId": "e2", "jobName": "", "brandName": "y"},
                    {"encryptJobId": "e3", "jobName": "x", "brandName": ""},
                    "junk",
                ]
            }
        }
    )
    check([c["encryptJobId"] for c in cards] == ["eid1"], "缺 id / 标题 / 公司的卡片丢弃（Rust 必拒）")
    check(extract_jobs_from_api("not json") == [] and extract_jobs_from_api({"zpData": None}) == [], "非 JSON / 无 zpData → 空")
    check(post_description(_detail_body(_jd(120))) == _jd(120), "详情 API 正文")
    check(post_description('{"code":0,"zpData":{"jobInfo":{"postDescription":"年"}}}') == "5年", "字符串响应体也解析并解码")
    check(post_description({"zpData": {"jobInfo": {}}}) == "" and post_description(None) == "" and post_description("") == "", "缺 postDescription → 空串")
    check(post_job_info(_detail_body(_jd(120))) == {"postDescription": _jd(120)} and post_job_info("x") is None and post_job_info({"zpData": {"jobInfo": []}}) is None, "jobInfo 提取：对象 / 非 JSON / 形状不符")
    item = job_item(_card(3), _jd(120))
    check(
        set(item) == {"boss_job_id", "encrypt_job_id", "title", "company", "city", "district", "salary", "exp", "edu", "desc", "url", "security_id", "skills", "welfare", "brand", "hr", "live_status", "raw"},
        f"JobItem 键齐全：{sorted(item)}",
    )
    check(item["boss_job_id"] == item["encrypt_job_id"] == "eid3" and item["url"] == "https://www.zhipin.com/job_detail/eid3.html", "ID 取 encryptJobId，url 由其拼出")
    check(item["brand"] == {"industry": "互联网", "scale": "10000人以上", "stage": "已上市"} and item["hr"] == {"name": "张女士", "title": "HR"}, "brand / hr 形状")
    check(item["live_status"] == "open" and item["desc"] == _jd(120) and item["district"] == "杨浦区" and item["skills"] == ["Rust", "Tokio"], "列表字段")
    check("bossAvatar" not in item["raw"] and item["raw"]["encryptJobId"] == "eid3", "raw 去头像 / Logo，其余保留")
    dense = _card(5)
    dense["blob"] = "漢" * 60_000
    check(bounded_raw(dense) == {k: v for k, v in _card(5).items() if k != "bossAvatar"}, "raw 超限：先去头像 / Logo，再去长文本")
    check(len(json.dumps(bounded_raw(dense), ensure_ascii=False).encode("utf-8")) <= RAW_MAX_BYTES, "raw 按 UTF-8 字节计 ≤ 上限")
    check(bounded_raw({"a": ["x" * 100] * 3000}) == {}, "raw 实在裁不下来 → 空对象")
    check(clean_keywords([" Rust ", "Rust", "", None, "后端　开发"]) == ["Rust", "后端 开发"], "关键词清洗：去空白、去重")
    check(clean_cities({"上海": 101020100, "杭州": "101210100", " ": 1, "bad": "x"}) == [("上海", "101020100"), ("杭州", "101210100")], "城市清洗")
    check(clean_keywords("Rust") == [] and clean_cities([("上海", 1)]) == [], "keywords / cities 类型不符 → 空")
    # 同一岗位跨组合再次出现时仍属于本组合 observed，但不得重复抬高 combo_new / run.added
    absorb_backend = _real_backend(FakePage({}))
    absorb_run = _RunState([], [], parse_limits({"max_jobs": 100}), {"eid1"})
    first_combo = absorb_backend._absorb(absorb_run, [_card(1), _card(2)], set())
    second_combo = absorb_backend._absorb(absorb_run, [_card(1), _card(2), _card(3)], set())
    check(first_combo == (1, 2), f"首个组合只计库外新岗位：{first_combo}")
    check(second_combo == (1, 3), f"跨组合已见 eid2 不得重复计入 combo_new，只有 eid3 是本次新岗位：{second_combo}")
    check(absorb_run.added == 2 and absorb_run.order == ["eid1", "eid2", "eid3"], "跨组合重复卡片不重复累计 added / order")
    profile = Path(tmp) / "w1" / ".chrome_profile"
    partial = partial_path_for(profile)
    check(partial == Path(tmp) / "w1" / PARTIAL_FILE_NAME, "快照路径 = <workspace>/crawl_partial.json")
    partial.parent.mkdir()
    card9 = {k: v for k, v in _card(9).items() if k != "bossAvatar"}
    check(write_partial(partial, [item], ["eid9"], stopped=True, cards={"eid9": _card(9), "junk": "x"}), "快照写入成功")
    saved = json.loads(partial.read_text(encoding="utf-8"))
    check(
        saved["count"] == 1 and saved["stopped"] is True and saved["jobs"] == [item] and saved["pending_details"] == ["eid9"] and saved["cards"] == {"eid9": card9},
        f"快照形状：{sorted(saved)}",
    )
    check(re.fullmatch(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}[+-]\d{2}:\d{2}", saved["saved_at"]) is not None, "saved_at 为本地时区 ISO")
    check(not partial.with_name(partial.name + ".tmp").exists(), "临时文件已被替换")
    # parse_partial：与 write_partial 互逆；旧快照没有 cards → 空字典；脏条目丢弃；结构不对抛 ValueError
    check(parse_partial(partial.read_text(encoding="utf-8")) == {"jobs": [item], "pending_details": ["eid9"], "cards": {"eid9": card9}}, "parse_partial 与 write_partial 互逆")
    check(parse_partial({"jobs": ["x", {"encrypt_job_id": "a"}], "pending_details": [" ", None, 7], "cards": None}) == {"jobs": [{"encrypt_job_id": "a"}], "pending_details": ["7"], "cards": {}}, "parse_partial 丢弃脏条目、容忍没有 cards 的旧快照")
    for bad_snapshot in ("{nope", "[]", '{"pending_details": []}', '{"jobs": [], "pending_details": {}}'):
        try:
            parse_partial(bad_snapshot)
        except ValueError:
            pass
        else:
            check(False, f"parse_partial 应拒绝：{bad_snapshot}")
    blocker = Path(tmp) / "blocker"
    blocker.write_text("not a dir", encoding="utf-8")
    check(not write_partial(blocker / PARTIAL_FILE_NAME, [], [], stopped=False), "父路径不是目录 → False，不抛")

    # 9b. 应用内 Cookie 登录：attach(headless) → inject → probe → export；不打开 LOGIN_URL、不进入扫码轮询
    def attach_fake(backend: Any, page: FakePage, order: list[str]) -> None:
        def attach(profile: Path, port: int, emit: Emitter, headless: bool = False) -> FakePage:
            order.append(f"attach:{headless}")
            emit.login_state("pending", pid=FAKE_PID)
            return page

        backend._attach = attach

    cookie_cmd = {
        **_login_cmd("cookie-login"),
        "chrome_profile": str(Path(tmp) / "cookie-login" / ".chrome_profile"),
        "headless": True,
        "cookies": [
            {"name": "wt2", "value": "cookie-secret", "domain": ".zhipin.com", "path": "/", "secure": True, "http_only": True, "expires_at": FAKE_EXPIRES},
            {"name": "bst", "value": "bst-secret", "domain": "www.zhipin.com"},
        ],
    }
    page_login = FakePage()
    backend_login = _real_backend(page_login)
    order: list[str] = []
    attach_fake(backend_login, page_login, order)

    def record_inject(cookies: list[dict[str, Any]]) -> None:
        order.append("inject")
        page_login._set_cookies(cookies)

    original_new_tab = page_login.new_tab

    def record_probe(url: str) -> _FakeTab:
        order.append("probe")
        return original_new_tab(url)

    original_export = backend_login._emit_login_cookies

    def record_export(page: FakePage, emit: Emitter) -> str | None:
        order.append("export")
        return original_export(page, emit)

    page_login.set.cookies = record_inject
    page_login.new_tab = record_probe
    backend_login._emit_login_cookies = record_export
    buf_login = io.StringIO()
    w_login = Worker(buf_login, backend=backend_login)
    w_login.handle(cookie_cmd)
    check(w_login.wait(5), "Cookie 登录应在 5 s 内结束")
    ev_login = _events(buf_login)
    check(order == ["attach:True", "inject", "probe", "export"], f"Cookie 登录顺序：{order}")
    check(page_login.gets == [], f"Cookie 登录不得打开 LOGIN_URL 或其他导航页：{page_login.gets}")
    expected_injected = [
        {"name": "wt2", "value": "cookie-secret", "domain": ".zhipin.com", "path": "/", "secure": True, "httpOnly": True, "expires": datetime.fromisoformat(FAKE_EXPIRES).timestamp()},
        {"name": "bst", "value": "bst-secret", "domain": "www.zhipin.com"},
    ]
    check(page_login.cookie_sets == [expected_injected], f"Cookie 字段映射：{page_login.cookie_sets}")
    check(ev_login[-1]["type"] == "done" and ev_login[-1]["id"] == "cookie-login", f"Cookie 登录成功收尾：{ev_login[-1]}")
    check("cookie-secret" not in buf_login.getvalue() and "bst-secret" not in buf_login.getvalue(), "日志与错误不得泄漏注入的 Cookie 值")

    # 欺骗域 / 非子域在附着前拒绝；缺 wt2 按登录态失效处理，均不得回显 Cookie 值
    for index, domain in enumerate(("evilzhipin.com", "zhipin.com.evil.com", "evil.com/.zhipin.com")):
        page_bad = FakePage()
        backend_bad = _real_backend(page_bad)
        order_bad: list[str] = []
        attach_fake(backend_bad, page_bad, order_bad)
        secret = f"domain-secret-{index}"
        buf_bad = io.StringIO()
        w_bad = Worker(buf_bad, backend=backend_bad)
        w_bad.handle({**cookie_cmd, "id": f"cookie-bad-{index}", "cookies": [{"name": "wt2", "value": secret, "domain": domain}]})
        check(w_bad.wait(5), "非法域任务应结束")
        check(_events(buf_bad)[-1]["code"] == "PARSE_ERROR", f"欺骗域必须拒绝：{domain}")
        check(not order_bad and not page_bad.cookie_sets and page_bad.gets == [], "非法域不得附着或注入")
        check(secret not in buf_bad.getvalue(), "域校验错误不得回显 Cookie 值")

    page_missing = FakePage()
    backend_missing = _real_backend(page_missing)
    order_missing: list[str] = []
    attach_fake(backend_missing, page_missing, order_missing)
    buf_missing = io.StringIO()
    w_missing = Worker(buf_missing, backend=backend_missing)
    w_missing.handle({**cookie_cmd, "id": "cookie-missing", "cookies": [{"name": "bst", "value": "missing-secret", "domain": ".zhipin.com"}]})
    check(w_missing.wait(5), "缺 wt2 任务应结束")
    check(_events(buf_missing)[-1]["code"] == "COOKIE_EXPIRED" and not order_missing, "缺 wt2 → COOKIE_EXPIRED，且不附着浏览器")
    check("missing-secret" not in buf_missing.getvalue(), "缺 wt2 错误不得回显其他 Cookie 值")

    # 注入后探针失败仍走现有 COOKIE_EXPIRED / VERIFY_PAGE；不打开登录页兜底
    for suffix, logged_in, verify, expected_code in (("expired", False, False, "COOKIE_EXPIRED"), ("verify", False, True, "VERIFY_PAGE")):
        page_fail = FakePage(logged_in=logged_in, verify=verify)
        if verify:
            page_fail.title = "安全验证"
        backend_fail = _real_backend(page_fail)
        order_fail: list[str] = []
        attach_fake(backend_fail, page_fail, order_fail)
        buf_fail = io.StringIO()
        w_fail = Worker(buf_fail, backend=backend_fail)
        w_fail.handle({**cookie_cmd, "id": f"cookie-{suffix}"})
        check(w_fail.wait(5), f"{expected_code} 任务应结束")
        check(_events(buf_fail)[-1]["code"] == expected_code, f"注入后探针失败 → {expected_code}")
        check(len(page_fail.cookie_sets) == 1 and page_fail.gets == [], f"{expected_code} 前已注入，但不得打开登录页")

    # 已停止的 Cookie 登录在注入后直接收尾，不探针、不导出；旧停止语义不回退
    page_login_stop = FakePage()
    backend_login_stop = _real_backend(page_login_stop)
    order_stop: list[str] = []
    attach_fake(backend_login_stop, page_login_stop, order_stop)

    def stop_inject(cookies: list[dict[str, Any]]) -> None:
        order_stop.append("inject")
        page_login_stop._set_cookies(cookies)

    def stop_probe(url: str) -> _FakeTab:
        order_stop.append("probe")
        return _FakeTab("<html>请登录</html>")

    page_login_stop.set.cookies = stop_inject
    page_login_stop.new_tab = stop_probe
    stopped_login = threading.Event()
    stopped_login.set()
    buf_login_stop = io.StringIO()
    result_login_stop = backend_login_stop.login({**cookie_cmd, "id": "cookie-stop"}, StopToken(stopped_login), Emitter(Worker(buf_login_stop)))
    check(result_login_stop.data == {"stopped": True} and order_stop == ["attach:True", "inject"], f"停止时不探针、不导出：{order_stop}")
    check(page_login_stop.gets == [] and not [e for e in _events(buf_login_stop) if e["type"] == "cookies"], "停止路径不导航、不发 cookies")

    # 10. 真实 collect 循环（DrissionBackend + FakePage，不等待）：探针 / cookie、FAST 刷新、详情兜底、待补详情、三种上限、失效与验证页
    work = Path(tmp) / "p1"
    page = FakePage({("Rust", "101020100"): [[_card(i) for i in range(1, 7)], [_card(i) for i in range(5, 11)], []]})
    page.details["eid3"] = None  # 没有 API 响应 → DOM 兜底
    page.dom["eid3"] = _jd(130)
    page.details["eid4"] = ""  # 响应体为空、DOM 也没有 → 待补详情
    buf10 = io.StringIO()
    w10 = Worker(buf10, backend=_real_backend(page))
    w10.handle(_collect_cmd(str(work)))
    check(w10.wait(5), "collect 应在 5 s 内结束")
    ev10 = _events(buf10)
    check([e["type"] for e in ev10[:4]] == ["log", "login_state", "login_state", "cookies"], f"复用 Chrome：log + pending，探针通过后 ok + cookies：{[e['type'] for e in ev10[:4]]}")
    check("复用" in ev10[0]["message"] and ev10[1]["state"] == "pending" and ev10[1]["pid"] == FAKE_PID and ev10[2]["state"] == "ok", "login_state pending(pid) → ok")
    check([i["name"] for e in ev10 if e["type"] == "cookies" for i in e["items"]] == ["wt2"], "cookies 事件（无 cookie 值以外的泄漏字段）")
    check(page.gets[0] == "https://www.zhipin.com/web/geek/job?query=Rust&city=101020100&salary=405", f"搜索 URL：{page.gets[0]}")
    check(any(e["type"] == "log" and "筛选：薪资 405" in e["message"] and "1 个关键词 × 1 个城市" in e["message"] for e in ev10), "开始采集日志带规模与筛选摘要")
    check(page.scrolls >= 3, "max_scrolls=3：至少滚动 3 次（模拟真人浏览可能额外滚动）")
    progress = [e for e in ev10 if e["type"] == "progress"]
    check([p.get("scrolls") for p in progress] == [0, 1, 2, 3, None], f"progress：组合开始 + 每屏 + 详情批次结束：{[p.get('scrolls') for p in progress]}")
    check(all(p["keyword"] == "Rust" and p["keyword_index"] == 1 and p["keyword_total"] == 1 and p["city"] == "上海" and p["city_index"] == 1 and p["city_total"] == 1 for p in progress), "progress 索引 1 基")
    check(progress[-1]["collected"] == 10 and progress[-1]["added"] == 9, "collected 含已入库岗位，added 只计新岗位")
    check([g.rsplit("/", 1)[-1] for g in page.gets[1:]] == [f"eid{i}.html" for i in range(2, 11)], "已入库的 eid1 不取详情")
    batches = [e for e in ev10 if e["type"] == "jobs_batch"]
    check(len(batches) == 1 and [i["boss_job_id"] for i in batches[0]["items"]] == ["eid1", "eid2", "eid3", "eid5", "eid6", "eid7", "eid8", "eid9", "eid10"], f"先已入库（FAST）再按发现顺序；待补详情的不发：{[i['boss_job_id'] for e in batches for i in e['items']]}")
    check(batches[0]["items"][0]["desc"] == "" and batches[0]["items"][1]["desc"] == _jd() and batches[0]["items"][2]["desc"] == _jd(130), "desc：FAST 为空 / API / DOM 兜底")
    check(page.listen.starts == 10 and page.listen.stops == 10 and not page.listen.listening, "每次 start 都有对应的 stop（组合 1 + 详情 9）")
    done10 = ev10[-1]
    check(done10["type"] == "done" and done10["id"] == "c9" and done10["stats"] == {"collected": 10, "added": 9, "detail_fetched": 8, "stopped": False}, f"done stats：{done10}")
    check(done10.get("partial_file") == str(work / PARTIAL_FILE_NAME), "有待补详情 → done.partial_file")
    saved10 = json.loads((work / PARTIAL_FILE_NAME).read_text(encoding="utf-8"))
    card4 = {k: v for k, v in _card(4).items() if k != "bossAvatar"}
    check({k: v for k, v in saved10.items() if k != "saved_at"} == {"count": 0, "stopped": False, "jobs": [], "pending_details": ["eid4"], "cards": {"eid4": card4}}, f"快照只记待补详情（及其列表卡片）：{saved10}")

    # 全局上限：上限只计新岗位；达到后不再滚动、不浏览其他城市，但已发现岗位的详情照常补全
    work_b = Path(tmp) / "p2"
    page_b = FakePage({("Rust", "101020100"): [[_card(i) for i in range(1, 9)]], ("Rust", "101210100"): [[_card(i) for i in range(20, 25)]]})
    buf_b = io.StringIO()
    w_b = Worker(buf_b, backend=_real_backend(page_b))
    w_b.handle(_collect_cmd(str(work_b), id="c10", cities={"上海": 101020100, "杭州": 101210100}, limits={"new_job_target": 40, "max_jobs": 5, "max_scrolls": 3}))
    check(w_b.wait(5), "上限剧本应在 5 s 内结束")
    ev_b = _events(buf_b)
    search_b = [g for g in page_b.gets if "/web/geek/job" in g]
    check(len(search_b) == 1, f"达到上限后不再浏览其他城市：{search_b}")
    short_first = "city=101210100" in search_b[0]
    scrolls_b = [p.get("scrolls") for p in ev_b if p["type"] == "progress" and p.get("scrolls") is not None]
    check(scrolls_b == [0], f"达到上限后不再滚动：{scrolls_b}")
    ids_b = [i["boss_job_id"] for e in ev_b if e["type"] == "jobs_batch" for i in e["items"]]
    # 杭州（5 条全新）先到：首屏即满，上海不再浏览；上海（1 条已入库 + 7 条新）先到：已入库的不占名额，收满 5 条新岗位即止
    expect_ids = ["eid20", "eid21", "eid22", "eid23", "eid24"] if short_first else ["eid1", "eid2", "eid3", "eid4", "eid5", "eid6"]
    expect_stats = {"collected": 5 if short_first else 6, "added": 5, "detail_fetched": 5, "stopped": False}
    check(ids_b == expect_ids and ev_b[-1]["stats"] == expect_stats, f"上限只计新岗位，已入库的不占名额：{ids_b} / {ev_b[-1].get('stats')}")
    check(any(e["type"] == "log" and "新增上限 5 条" in e["message"] for e in ev_b), "日志说明达到新增上限")

    # 单组合目标 + 批次切分：首屏超过 new_job_target 即不滚动；30 条详情按 25 一批、每批 ≤20 条切分
    work_c = Path(tmp) / "p3"
    page_c = FakePage({("Rust", "101020100"): [[_card(i) for i in range(1, 31)]]})
    buf_c = io.StringIO()
    w_c = Worker(buf_c, backend=_real_backend(page_c))
    w_c.handle(_collect_cmd(str(work_c), id="c11", existing_job_ids=[], limits={"new_job_target": 10, "max_jobs": 100, "max_scrolls": 30}))
    check(w_c.wait(5), "目标剧本应在 5 s 内结束")
    ev_c = _events(buf_c)
    check([p.get("scrolls") for p in ev_c if p["type"] == "progress"] == [0, None, None], "首屏已超过 new_job_target → 不滚动（只有组合开始与两个详情批次的 progress）")
    sizes = [len(e["items"]) for e in ev_c if e["type"] == "jobs_batch"]
    check(sizes == [20, 5, 5], f"jobs_batch 切分：{sizes}")
    check(ev_c[-1]["stats"] == {"collected": 30, "added": 30, "detail_fetched": 30, "stopped": False} and "partial_file" not in ev_c[-1], f"无待补详情 → 不带 partial_file：{ev_c[-1]}")
    check([e["message"] for e in ev_c if e["type"] == "log" and e["message"].startswith("详情 ")] == ["详情 25/30：已取 25，待补 0", "详情 30/30：已取 30，待补 0"], "详情批次日志")

    # 登录态失效 → COOKIE_EXPIRED（不导出 cookie、不开搜索页）；搜索页命中验证 → VERIFY_PAGE（带 url，不绕过）
    work_d = Path(tmp) / "p4"
    page_d = FakePage({}, logged_in=False)
    buf_d = io.StringIO()
    w_d = Worker(buf_d, backend=_real_backend(page_d))
    w_d.handle(_collect_cmd(str(work_d), id="c12"))
    check(w_d.wait(5), "失效剧本应在 5 s 内结束")
    ev_d = _events(buf_d)
    check(ev_d[-1]["type"] == "error" and ev_d[-1]["id"] == "c12" and ev_d[-1]["code"] == "COOKIE_EXPIRED", f"探针失败 → COOKIE_EXPIRED：{ev_d[-1]}")
    check(not [e for e in ev_d if e["type"] in ("cookies", "jobs_batch")] and page_d.gets == [], "失效时不导出 cookie、不打开搜索页")
    page_e = FakePage({}, verify=True)
    buf_e = io.StringIO()
    w_e = Worker(buf_e, backend=_real_backend(page_e))
    w_e.handle(_collect_cmd(str(work_d), id="c13"))
    check(w_e.wait(5), "验证页剧本应在 5 s 内结束")
    ev_e = _events(buf_e)
    check(
        ev_e[-1]["type"] == "error" and ev_e[-1]["code"] == "VERIFY_PAGE" and ev_e[-1]["detail"] == {"url": "https://www.zhipin.com/web/geek/job?query=Rust&city=101020100&salary=405"},
        f"搜索页命中验证 → VERIFY_PAGE：{ev_e[-1]}",
    )
    check(not page_e.listen.listening and w_e.active is None, "失败后监听已停、没有在途任务")

    # 详情阶段 WorkerError：已补全的照常 flush；flush 清空 unsent 后仍保存 pending + cards，并在原 detail 上附加快照绝对路径
    work_err = Path(tmp) / "p4-error"

    def fail_on_eid3(url: str) -> None:
        if url.endswith("/eid3.html"):
            page_err.verify = True

    page_err = FakePage({("Rust", "101020100"): [[_card(1), _card(2), _card(3)]]}, on_get=fail_on_eid3)
    page_err.details["eid2"] = _detail_body(_jd(40))
    buf_err = io.StringIO()
    w_err = Worker(buf_err, backend=_real_backend(page_err))
    w_err.handle(_collect_cmd(str(work_err), id="c13-error", existing_job_ids=[], limits={"new_job_target": 3, "max_jobs": 100, "max_scrolls": 3}))
    check(w_err.wait(5), "WorkerError 快照剧本应在 5 s 内结束")
    ev_err = _events(buf_err)
    check([i["boss_job_id"] for e in ev_err if e["type"] == "jobs_batch" for i in e["items"]] == ["eid1"], "WorkerError 收尾仍 flush 已补全岗位")
    expected_partial_err = str((work_err / PARTIAL_FILE_NAME).resolve())
    expected_detail_err = {"url": "https://www.zhipin.com/job_detail/eid3.html", "partial_file": expected_partial_err}
    check(ev_err[-1]["type"] == "error" and ev_err[-1]["id"] == "c13-error" and ev_err[-1]["code"] == "VERIFY_PAGE" and ev_err[-1]["detail"] == expected_detail_err, f"WorkerError detail 保留 url 并携带 absolute partial_file：{ev_err[-1]}")
    check(Path(expected_partial_err).is_absolute(), "错误 detail.partial_file 必须是绝对路径")
    saved_err = json.loads((work_err / PARTIAL_FILE_NAME).read_text(encoding="utf-8"))
    card2 = {k: v for k, v in _card(2).items() if k != "bossAvatar"}
    check({k: v for k, v in saved_err.items() if k != "saved_at"} == {"count": 0, "stopped": False, "jobs": [], "pending_details": ["eid2"], "cards": {"eid2": card2}}, f"flush 后 unsent 为空，但 pending + cards 仍必须落盘：{saved_err}")
    check(w_err.active is None and not page_err.listen.listening, "WorkerError 收尾后无在途任务且监听已停")

    # 11. 采集中途 stop：详情阶段立即收尾，已补全但未发出的岗位写入断点快照；done{stopped:true} 后下一命令可受理
    work11 = Path(tmp) / "p5"
    reached = threading.Event()
    release = threading.Event()

    def on_get11(url: str) -> None:
        if url.endswith("/eid4.html"):
            reached.set()
            release.wait(5)

    page11 = FakePage({("Rust", "101020100"): [[_card(i) for i in range(1, 7)]]}, on_get=on_get11)
    page11.details["eid4"] = None
    backend11 = _real_backend(page11)
    buf11 = io.StringIO()
    w11 = Worker(buf11, backend=backend11)
    w11.handle(_collect_cmd(str(work11), id="c14"))
    check(reached.wait(2), "应已进入详情阶段")
    w11.handle(_collect_cmd(str(work11), id="c15"))
    ev11 = _events(buf11)
    check(ev11[-1]["type"] == "error" and ev11[-1]["id"] == "c15" and "busy" in ev11[-1]["message"], "采集进行中重复下发 → busy")
    t11 = time.monotonic()
    w11.handle({"type": "stop"})
    release.set()
    check(w11.wait(2), "stop 后任务应尽快结束")
    check(time.monotonic() - t11 < 1.0, "stop 必须在 1 s 内让采集收尾")
    ev11 = _events(buf11)
    check(not [e for e in ev11 if e["type"] == "jobs_batch"], "停止时不发 jobs_batch（改走断点快照）")
    done11 = ev11[-1]
    check(done11["type"] == "done" and done11["id"] == "c14" and done11["stats"] == {"collected": 6, "added": 5, "detail_fetched": 2, "stopped": True}, f"停止后的 stats：{done11}")
    check(done11["partial_file"] == str(work11 / PARTIAL_FILE_NAME), "停止 → done.partial_file")
    saved11 = json.loads((work11 / PARTIAL_FILE_NAME).read_text(encoding="utf-8"))
    check(saved11["stopped"] is True and saved11["count"] == 3 and [j["boss_job_id"] for j in saved11["jobs"]] == ["eid1", "eid2", "eid3"] and saved11["pending_details"] == [] and saved11["cards"] == {}, f"快照含已补全但未发出的岗位（含 FAST 刷新项），没有待补详情就没有 cards：{saved11['count']}")
    check(w11.active is None, "停止后没有在途任务")
    w11.handle({"type": "ping", "id": "p11"})
    check(_events(buf11)[-1]["id"] == "p11", "stop 之后 ping 立即应答")
    w11.handle(_collect_cmd(str(work11), id="c16", existing_job_ids=[]))
    check(w11.wait(5), "停止后的新采集应正常完成")
    ev11 = _events(buf11)
    check(ev11[-1]["type"] == "done" and ev11[-1]["id"] == "c16" and ev11[-1]["stats"]["stopped"] is False and ev11[-1]["stats"]["detail_fetched"] == 5, "新采集不受上一次停止影响（eid4 仍待补详情）")

    # 11b. 真实 process_partial 循环（DrissionBackend + FakePage）：先回传快照里详情完整者，再逐条补详情（卡片取自快照 cards，
    #      没有卡片用详情接口的 jobInfo 兜底）；全部补全 → done 不带 partial_file（Rust 删快照），仍待补 / 被停止 → 重写快照并带 partial_file
    work_pp = Path(tmp) / "p6"
    snap_pp = work_pp / PARTIAL_FILE_NAME
    ready_pp = job_item(_card(1), _jd(120))
    check(write_partial(snap_pp, [ready_pp, {"encrypt_job_id": "bad", "desc": "短"}], ["eid4", "eid5"], stopped=True, cards={"eid4": _card(4)}), "写入待续采的快照")
    page_pp = FakePage({})
    page_pp.details["eid4"] = None  # 有卡片、没有 API 响应 → DOM 兜底
    page_pp.dom["eid4"] = _jd(130)
    page_pp.details["eid5"] = {"code": 0, "zpData": {"jobInfo": {**_card(5), "postDescription": _jd(140)}}}  # 没有卡片 → 用 jobInfo
    buf_pp = io.StringIO()
    w_pp = Worker(buf_pp, backend=_real_backend(page_pp))
    pp_cmd: dict[str, Any] = {"type": "process_partial", "id": "pp1", "file": str(snap_pp), "chrome_profile": str(work_pp / ".chrome_profile"), "port": 9333}
    w_pp.handle(pp_cmd)
    check(w_pp.wait(5), "process_partial 应在 5 s 内结束")
    ev_pp = _events(buf_pp)
    check(any(e["type"] == "log" and "读取断点快照 crawl_partial.json：详情完整 1 条，待补详情 2 条" in e["message"] for e in ev_pp), "开始日志点名快照与条数")
    check(any(e["type"] == "log" and "bad 详情不完整，已丢弃" in e["message"] for e in ev_pp), "快照里 JD 不足的坏条目丢弃并告警")
    batches_pp = [e["items"] for e in ev_pp if e["type"] == "jobs_batch"]
    check([[i["boss_job_id"] for i in b] for b in batches_pp] == [["eid1"], ["eid4", "eid5"]], f"先回传快照里详情完整者，再回传补全的：{[[i['boss_job_id'] for i in b] for b in batches_pp]}")
    check(batches_pp[1][0]["desc"] == _jd(130) and batches_pp[1][0]["skills"] == ["Rust", "Tokio"] and batches_pp[1][1]["desc"] == _jd(140) and batches_pp[1][1]["company"] == "示例科技 5", "补全条目：卡片 + JD / jobInfo 兜底")
    check([e["state"] for e in ev_pp if e["type"] == "login_state"] == ["pending", "ok"] and [i["name"] for e in ev_pp if e["type"] == "cookies" for i in e["items"]] == ["wt2"], "有待补详情 → 复用 Chrome 并导出 Cookie")
    check(not [g for g in page_pp.gets if "/web/geek/job" in g] and [g.rsplit("/", 1)[-1] for g in page_pp.gets] == ["eid4.html", "eid5.html"], f"只打开待补岗位的详情页，不开搜索页：{page_pp.gets}")
    progress_pp = [e for e in ev_pp if e["type"] == "progress"]
    check(len(progress_pp) == 1 and progress_pp[0]["keyword"] == "" and progress_pp[0]["keyword_index"] == 0 and progress_pp[0]["collected"] == 3 and progress_pp[0]["added"] == 2, f"progress：补全批次结束一次，索引为零：{progress_pp}")
    done_pp = ev_pp[-1]
    check(done_pp["type"] == "done" and done_pp["id"] == "pp1" and done_pp["stats"] == {"collected": 3, "added": 2, "detail_fetched": 2, "stopped": False} and "partial_file" not in done_pp, f"全部处理完 → done 不带 partial_file：{done_pp}")
    check(snap_pp.is_file() and parse_partial(snap_pp.read_text(encoding="utf-8"))["pending_details"] == ["eid4", "eid5"], "sidecar 不删也不改已处理完的快照（由 Rust 删）")

    # 补到一半被停止：已补全未发出的进 jobs、未处理的留在 pending；done{stopped:true, partial_file}
    snap_stop = Path(tmp) / "p7" / PARTIAL_FILE_NAME
    check(write_partial(snap_stop, [], ["eid7", "eid8"], stopped=False, cards={"eid7": _card(7), "eid8": _card(8)}), "写入第二个快照")
    reached_pp = threading.Event()
    release_pp = threading.Event()

    def on_get_pp(url: str) -> None:
        if url.endswith("/eid8.html"):
            reached_pp.set()
            release_pp.wait(5)

    page_stop = FakePage({}, on_get=on_get_pp)
    buf_stop = io.StringIO()
    w_stop = Worker(buf_stop, backend=_real_backend(page_stop))
    w_stop.handle({**pp_cmd, "id": "pp2", "file": str(snap_stop)})
    check(reached_pp.wait(2), "应已进入第二条详情")
    w_stop.handle({**pp_cmd, "id": "pp3"})
    ev_stop = _events(buf_stop)
    check(ev_stop[-1]["type"] == "error" and ev_stop[-1]["id"] == "pp3" and "busy" in ev_stop[-1]["message"], "断点续采进行中重复下发 → busy")
    t_pp = time.monotonic()
    w_stop.handle({"type": "stop"})
    release_pp.set()
    check(w_stop.wait(2) and time.monotonic() - t_pp < 1.0, "stop 必须在 1 s 内让断点续采收尾")
    ev_stop = _events(buf_stop)
    check(not [e for e in ev_stop if e["type"] == "jobs_batch"], "停止时不发 jobs_batch")
    done_stop = ev_stop[-1]
    check(done_stop["type"] == "done" and done_stop["id"] == "pp2" and done_stop["stats"] == {"collected": 1, "added": 1, "detail_fetched": 1, "stopped": True} and done_stop["partial_file"] == str(snap_stop), f"停止 → done{{stopped:true, partial_file}}：{done_stop}")
    saved_stop = parse_partial(snap_stop.read_text(encoding="utf-8"))
    check([j["boss_job_id"] for j in saved_stop["jobs"]] == ["eid7"] and saved_stop["pending_details"] == ["eid8"] and set(saved_stop["cards"]) == {"eid8"}, f"重写的快照：已补全未发出的进 jobs，未处理的留待补：{saved_stop}")
    check(json.loads(snap_stop.read_text(encoding="utf-8"))["stopped"] is True, "重写的快照标记 stopped")

    # 仍待补：JD 仍不足 / 没有卡片也没有 jobInfo → 留在 pending，done 带 partial_file（Rust 保留快照）
    snap_left = Path(tmp) / "p8" / PARTIAL_FILE_NAME
    check(write_partial(snap_left, [], ["eid6", "eid9"], stopped=False, cards={"eid6": _card(6)}), "写入第三个快照")
    page_left = FakePage({})
    page_left.details["eid6"] = _detail_body(_jd(40))  # JD 仍不足
    page_left.details["eid9"] = ""  # 没有卡片，详情接口也没有岗位信息
    buf_left = io.StringIO()
    w_left = Worker(buf_left, backend=_real_backend(page_left))
    w_left.handle({**pp_cmd, "id": "pp4", "file": str(snap_left)})
    check(w_left.wait(5), "仍待补剧本应在 5 s 内结束")
    ev_left = _events(buf_left)
    done_left = ev_left[-1]
    check(done_left["type"] == "done" and done_left["stats"] == {"collected": 0, "added": 0, "detail_fetched": 0, "stopped": False} and done_left["partial_file"] == str(snap_left), f"仍待补 → done 带 partial_file：{done_left}")
    saved_left = parse_partial(snap_left.read_text(encoding="utf-8"))
    check(saved_left["jobs"] == [] and saved_left["pending_details"] == ["eid6", "eid9"] and set(saved_left["cards"]) == {"eid6"}, f"重写的快照只留待补：{saved_left}")
    check(any(e["type"] == "log" and "岗位 eid9 没有列表卡片" in e["message"] for e in ev_left) and any(e["type"] == "log" and "岗位 eid6 的详情仍不足" in e["message"] for e in ev_left), "告警说明为何仍待补")

    # 登录态失效：快照里详情完整者已先回传，再以 COOKIE_EXPIRED 终止；不开详情页、快照不动
    snap_exp = Path(tmp) / "p9" / PARTIAL_FILE_NAME
    check(write_partial(snap_exp, [ready_pp], ["eid4"], stopped=True, cards={"eid4": _card(4)}), "写入第四个快照")
    page_exp = FakePage({}, logged_in=False)
    buf_exp = io.StringIO()
    w_exp = Worker(buf_exp, backend=_real_backend(page_exp))
    w_exp.handle({**pp_cmd, "id": "pp5", "file": str(snap_exp)})
    check(w_exp.wait(5), "失效剧本应在 5 s 内结束")
    ev_exp = _events(buf_exp)
    check(ev_exp[-1]["type"] == "error" and ev_exp[-1]["id"] == "pp5" and ev_exp[-1]["code"] == "COOKIE_EXPIRED", f"探针失败 → COOKIE_EXPIRED：{ev_exp[-1]}")
    check([i["boss_job_id"] for e in ev_exp if e["type"] == "jobs_batch" for i in e["items"]] == ["eid1"] and page_exp.gets == [] and parse_partial(snap_exp.read_text(encoding="utf-8"))["jobs"] == [ready_pp], "失效前已回传详情完整者；不开详情页；快照不动")

    # 任务开始即已停止：原样返回 partial_file、不碰浏览器与文件；有待补却缺 chrome_profile / port、快照读不出或不合法 → PARSE_ERROR
    backend_now = _real_backend(FakePage({}))
    stop_now = threading.Event()
    stop_now.set()
    result_now = backend_now.process_partial({**pp_cmd, "id": "pp6", "file": str(snap_left)}, StopToken(stop_now), Emitter(Worker(io.StringIO())))
    check(result_now.stats == {"collected": 0, "added": 0, "detail_fetched": 0, "stopped": True} and result_now.partial_file == str(snap_left), "已停止：done{stopped:true, partial_file}")
    bad_path = Path(tmp) / "p10" / PARTIAL_FILE_NAME
    bad_path.parent.mkdir()
    bad_path.write_text("{nope", encoding="utf-8")
    broken_cmds = [
        {**pp_cmd, "id": "pp7", "file": str(Path(tmp) / "missing" / PARTIAL_FILE_NAME)},
        {**pp_cmd, "id": "pp8", "file": str(bad_path)},
        {**pp_cmd, "id": "pp9", "file": str(snap_left), "chrome_profile": None, "port": None},
    ]
    for broken in broken_cmds:
        try:
            backend_now.process_partial(broken, StopToken(threading.Event()), Emitter(Worker(io.StringIO())))
        except WorkerError as exc:
            check(exc.code == "PARSE_ERROR", f"坏快照 / 缺端口 → PARSE_ERROR：{exc.code} {exc.message}")
        else:
            check(False, f"应抛 PARSE_ERROR：{broken['id']}")
    check(not (Path(tmp) / "missing").exists() and bad_path.read_text(encoding="utf-8") == "{nope", "失败的续采不创建也不改写任何文件")

    # 12. 慢速 fake collect 中 stop：1 s 内 done{stopped:true}，request_stop 被调用，下一命令可受理
    started12 = threading.Event()

    def block12(emit: Emitter, stop: StopToken) -> None:
        emit.log("info", "慢速采集开始")
        emit.progress(keyword="Rust", keyword_index=1, keyword_total=1, city="上海", city_index=1, city_total=1, collected=3, added=3)
        started12.set()
        stop.wait(30)

    backend12 = FakeBackend(collect_steps=[block12])
    buf12 = io.StringIO()
    w12 = Worker(buf12, backend=backend12)
    w12.handle(_collect_cmd("<HOME>/projects/p_1", id="c17"))
    check(started12.wait(2), "慢速采集应已开始")
    t12 = time.monotonic()
    w12.handle({"type": "stop", "id": "c17"})
    check(w12.wait(2), "stop 后采集应尽快结束")
    check(time.monotonic() - t12 < 1.0, "stop 必须在 1 s 内让采集收尾")
    ev12 = _events(buf12)
    check([e["type"] for e in ev12] == ["log", "progress", "done"] and ev12[-1]["stats"]["stopped"] is True and "partial_file" not in ev12[-1], f"停止后只回一次 done{{stopped:true}}：{[e['type'] for e in ev12]}")
    check(backend12.stop_requests == 1, "stop 应调用 backend.request_stop 一次")
    w12.handle({"type": "ping", "id": "p12"})
    check(_events(buf12)[-1]["id"] == "p12", "stop 之后 ping 立即应答")

    shutil.rmtree(tmp, ignore_errors=True)

    # 13. 整个 self-test 不得导入 DrissionPage（D3：懒导入）
    check("DrissionPage" not in sys.modules, "self-test 不得导入 DrissionPage")

    if failures:
        for f in failures:
            print(f"FAIL {f}", file=sys.stderr)
        return 1
    print(f"self-test ok: {len(commands)} commands, {len(EVENT_FIELDS)} event types, {len(events)} replay events")
    return 0


def import_check() -> int:
    """真实执行 DrissionPage 的延迟导入并打印版本后退出（打包验收用）。

    golden 自检刻意不导入 DrissionPage，覆盖不到 PyInstaller 冻结后这条路径；``--import-check`` 只做这一件事，不读 stdin、不碰浏览器。
    """
    try:
        import DrissionPage
    except Exception as exc:
        print(f"import-check failed: {type(exc).__name__}: {exc}", file=sys.stderr, flush=True)
        return 1
    print(f"import-check ok: DrissionPage {getattr(DrissionPage, '__version__', '?')}")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="BossAgent Python sidecar")
    parser.add_argument("--self-test", action="store_true", help="回放 golden 文件并自检协议与线程模型，不读 stdin、不碰浏览器")
    parser.add_argument("--import-check", action="store_true", help="真实导入 DrissionPage 并打印版本后退出（打包验收用），不读 stdin、不碰浏览器")
    args = parser.parse_args(argv)
    # Windows 管道默认可能是本地代码页；统一 UTF-8 + LF，确保中文与 "…" 之类字符单行可达
    for stream in (sys.stdin, sys.stdout):
        stream.reconfigure(encoding="utf-8", errors="replace", newline="\n")  # type: ignore[attr-defined]
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")  # type: ignore[attr-defined]
    if args.self_test:
        return self_test()
    if args.import_check:
        return import_check()

    # Windows 下主线程阻塞读 stdin 时，工作线程首次导入 DrissionPage 的 NumPy/OpenBLAS
    # 传递依赖可能卡死。真实模式先在主线程完成导入；失败只诊断，保留无依赖时 ping 等协议能力。
    try:
        import DrissionPage  # noqa: F401
    except Exception as exc:
        print(f"DrissionPage preload failed: {type(exc).__name__}: {exc}", file=sys.stderr, flush=True)

    worker = Worker(sys.stdout)
    print(f"worker {WORKER_VERSION} ready (python {platform.python_version()})", file=sys.stderr, flush=True)
    try:
        run(worker, sys.stdin)
    except KeyboardInterrupt:
        pass
    # stdin 关闭 = Rust 要求退出
    print("worker stdin closed, exiting", file=sys.stderr, flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
