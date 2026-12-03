#!/usr/bin/env python
"""BossAgent Python sidecar（ARCH §5.6、§9.6、附录 B）。

协议：stdin 每行一个 JSON 命令；stdout 每行一个 JSON 事件；自身诊断只走 stderr。
`id` 由 Rust 生成并原样回显在 `done` / `error` 中，`seq` 由本进程递增——递增与写入在同一把锁内，跨线程严格单调。

线程模型：主线程只读 stdin 并分发。`ping` / `stop` / `process_partial` / `ocr` 内联应答（`stop` 永不等工作线程）；
`login` / `collect` 在**单个** daemon 工作线程执行，同时只允许一个（重复下发 → ``error(INTERNAL, busy)``）。
浏览器后端 :class:`boss_crawler.DrissionBackend` 在工作线程内懒导入 DrissionPage；``--self-test`` 注入
:class:`FakeBackend`，不碰浏览器。Chrome 由 sidecar 启动但**不关闭**：实例留给后续任务，由 Rust 在退出 / 删方向 /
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
import re
import sys
import threading
import time
from pathlib import Path
from typing import Any, Callable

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
# 在工作线程执行、同一时间只允许一个的命令
JOB_KINDS = ("login", "collect")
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
        self.error(cmd["id"], "INTERNAL", "process_partial 尚未实现（M1 S7.1）")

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
    # stdin 关闭 = Rust 要求退出：通知在途任务收尾（工作线程是 daemon，不会阻塞进程退出）
    job = worker.active
    if job is not None:
        job.stop.set()


# ---- --self-test ----------------------------------------------------------------

FAKE_PID = 4242
FAKE_EXPIRES = "2026-12-09T00:00:00+08:00"

Step = Callable[["Emitter", StopToken], None]


def _golden(name: str) -> list[dict[str, Any]]:
    path = Path(__file__).resolve().parent / "golden" / name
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


class FakeBackend(Backend):
    """脚本化后端（--self-test）：按剧本回放事件，不碰浏览器；``request_stop`` 只计数。

    ``login_steps`` / ``collect_steps`` 是步骤列表，或每次任务调用时返回列表的函数（用于「第一次慢、之后快」之类剧本）。
    剧本执行中若停止已置位，任务以 ``stopped`` 收尾。
    """

    def __init__(self, login_steps: Any = None, collect_steps: Any = None) -> None:
        self.login_steps = login_steps if login_steps is not None else _login_ok_steps()
        self.collect_steps = collect_steps if collect_steps is not None else _collect_steps()
        self.stop_requests = 0

    def login(self, cmd: dict[str, Any], stop: StopToken, emit: Emitter) -> JobResult:
        return self._play(self.login_steps, stop, emit, "data")

    def collect(self, cmd: dict[str, Any], stop: StopToken, emit: Emitter) -> JobResult:
        return self._play(self.collect_steps, stop, emit, "stats")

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
    lines = buf.getvalue().split("\n")
    check(lines[-1] == "", "输出应以换行结束")
    events = [json.loads(l) for l in lines if l]
    check([e["seq"] for e in events] == list(range(1, len(events) + 1)), "seq 必须从 1 连续递增")
    check(all("\n" not in l for l in lines), "每个事件只占一行")
    # done(c1) · login(c2)：log/pending/log/ok/cookies/done · collect(c3)：log/progress/jobs_batch/done · done(c4) · error(c5) · error(c6) · 4 个 error
    expected_types = ["done", "log", "login_state", "log", "login_state", "cookies", "done", "log", "progress", "jobs_batch", "done", "done", "error", "error"] + ["error"] * 4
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
    check(events[13]["code"] == "INTERNAL" and events[13]["id"] == "c6", "ocr 尚未实现")
    check(events[14]["code"] == "PARSE_ERROR" and events[14]["id"] is None, "非 JSON 行 → PARSE_ERROR 无 id")
    check(events[15]["code"] == "INTERNAL" and events[15]["id"] == "x9", "未知命令 → INTERNAL")
    check(events[16]["code"] == "PARSE_ERROR" and events[16]["id"] is None, "缺 id 的 ping → PARSE_ERROR")
    check(events[17]["code"] == "PARSE_ERROR" and "keywords" in events[17]["message"], "collect 缺字段逐项列出")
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
        ]
    )
    check([i["name"] for i in exported] == ["wt2", "__zp_stoken__"], f"只导出登录态三项且值非空：{[i['name'] for i in exported]}")
    check(all(set(i) == {"name", "value", "domain", "expires_at"} for i in exported), "导出字段固定为 name / value / domain / expires_at")
    check(re.fullmatch(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}[+-]\d{2}:\d{2}", exported[0]["expires_at"]) and "2027-01-1" in exported[0]["expires_at"], f"到期时间为本地时区 ISO：{exported[0]['expires_at']}")
    check(exported[1]["expires_at"] is None, "会话 cookie（expires -1）→ expires_at null")
    check(cookie_expires_at(exported) == exported[0]["expires_at"] and cookie_expires_at([exported[1]]) is None, "到期取三项最晚者")
    check(is_verify_page("https://www.zhipin.com/security/security-check.html", ""), "security-check URL → 验证页")
    check(is_verify_page("", "安全验证"), "标题含「安全验证」→ 验证页")
    check(not is_verify_page("https://www.zhipin.com/web/user/?ka=header-login", "BOSS直聘 - 登录"), "登录页不是验证页")

    # 9. 整个 self-test 不得导入 DrissionPage（D3：懒导入）
    check("DrissionPage" not in sys.modules, "self-test 不得导入 DrissionPage")

    if failures:
        for f in failures:
            print(f"FAIL {f}", file=sys.stderr)
        return 1
    print(f"self-test ok: {len(commands)} commands, {len(EVENT_FIELDS)} event types, {len(events)} replay events")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="BossAgent Python sidecar")
    parser.add_argument("--self-test", action="store_true", help="回放 golden 文件并自检协议与线程模型，不读 stdin、不碰浏览器")
    args = parser.parse_args(argv)
    # Windows 管道默认可能是本地代码页；统一 UTF-8 + LF，确保中文与 "…" 之类字符单行可达
    for stream in (sys.stdin, sys.stdout):
        stream.reconfigure(encoding="utf-8", errors="replace", newline="\n")  # type: ignore[attr-defined]
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")  # type: ignore[attr-defined]
    if args.self_test:
        return self_test()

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
