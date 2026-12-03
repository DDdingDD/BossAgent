#!/usr/bin/env python
"""BossAgent Python sidecar（ARCH §5.6、§9.6、附录 B）。

协议：stdin 每行一个 JSON 命令；stdout 每行一个 JSON 事件；自身诊断只走 stderr。
`id` 由 Rust 生成并原样回显在 `done` / `error` 中，`seq` 由本进程递增。

M0 只实现 `ping` 与 `stop`；`login` / `collect` / `process_partial` / `ocr` 在后续里程碑接入
BossFlow 的 `BossCrawler`，当前统一返回 ``error(INTERNAL)``。不依赖任何第三方包。
"""

from __future__ import annotations

import argparse
import io
import json
import os
import platform
import sys
from pathlib import Path
from typing import Any

WORKER_VERSION = "0.1.0"
ERROR_CODES = {
    "COOKIE_EXPIRED",
    "VERIFY_PAGE",
    "LOGIN_TIMEOUT",
    "CHROME_LAUNCH_FAILED",
    "PARSE_ERROR",
    "NETWORK",
    "TIMEOUT",
    "INTERNAL",
}
# 每种命令的必填字段（附录 B）；缺失 → error(PARSE_ERROR)
REQUIRED_FIELDS: dict[str, tuple[str, ...]] = {
    "ping": ("id",),
    "login": ("id", "chrome_profile", "port"),
    "collect": ("id", "chrome_profile", "port", "keywords", "cities", "filters", "limits"),
    "stop": (),
    "process_partial": ("id", "file"),
    "ocr": ("id", "file"),
}
# 每种事件的必填字段，供 --self-test 校验 golden 文件
EVENT_FIELDS: dict[str, tuple[str, ...]] = {
    "log": ("seq", "level", "message"),
    "progress": ("seq", "keyword", "keyword_index", "keyword_total", "city", "city_index", "city_total", "collected", "added"),
    "jobs_batch": ("seq", "items"),
    "login_state": ("seq", "state"),
    "cookies": ("seq", "items"),
    "done": ("seq", "id"),
    "error": ("seq", "code", "message"),
    "ocr_result": ("seq", "id", "text"),
}


class Worker:
    """按 `type` 分发命令；所有输出经 :meth:`emit` 单行写到 ``out``。"""

    def __init__(self, out: io.TextIOBase) -> None:
        self.out = out
        self.seq = 0
        self.stop_requested = False

    def emit(self, event: dict[str, Any]) -> None:
        self.seq += 1
        line = {"seq": self.seq, **event}
        self.out.write(json.dumps(line, ensure_ascii=False, separators=(",", ":")) + "\n")
        self.out.flush()

    def log(self, level: str, message: str, **extra: Any) -> None:
        self.emit({"type": "log", "level": level, "message": message, **extra})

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
        self.stop_requested = True
        self.done(cmd.get("id"), data={"stopped": True})

    def handle_login(self, cmd: dict[str, Any]) -> None:
        self.error(cmd["id"], "INTERNAL", "login 尚未实现（M0）")

    def handle_collect(self, cmd: dict[str, Any]) -> None:
        self.error(cmd["id"], "INTERNAL", "collect 尚未实现（M0）")

    def handle_process_partial(self, cmd: dict[str, Any]) -> None:
        self.error(cmd["id"], "INTERNAL", "process_partial 尚未实现（M0）")

    def handle_ocr(self, cmd: dict[str, Any]) -> None:
        self.error(cmd["id"], "INTERNAL", "ocr 尚未实现（M0）")


def run(worker: Worker, stdin: io.TextIOBase) -> None:
    for line in stdin:
        worker.handle_line(line)
        # 后续里程碑在关键词 / 详情批次之间检查 stop_requested；M0 没有长任务


# ---- --self-test ----------------------------------------------------------------


def _golden(name: str) -> list[dict[str, Any]]:
    path = Path(__file__).resolve().parent / "golden" / name
    rows = [json.loads(l) for l in path.read_text(encoding="utf-8").splitlines() if l.strip()]
    return rows


def self_test() -> int:
    failures: list[str] = []

    def check(cond: bool, message: str) -> None:
        if not cond:
            failures.append(message)

    # 1. 分发器回放：合法 / 非法命令都得到单行 JSON，seq 递增
    buf = io.StringIO()
    w = Worker(buf)
    commands = _golden("sidecar_commands.jsonl")
    for cmd in commands:
        w.handle(cmd)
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
    # 6 条 golden 命令依次：done(c1) · error(c2) · error(c3) · done(c4) · error(c5) · error(c6)
    expected_types = ["done", "error", "error", "done", "error", "error"] + ["error"] * 4
    check([e["type"] for e in events] == expected_types, f"回放类型不符：{[e['type'] for e in events]}")
    check(events[0]["data"]["pong"] is True and events[0]["data"]["worker_version"] == WORKER_VERSION, "ping 回包")
    check(events[1]["code"] == "INTERNAL" and events[1]["id"] == "c2", "login 在 M0 返回 INTERNAL")
    check(events[3]["data"] == {"stopped": True} and events[3]["id"] == "c4", "stop 回包")
    check(events[5]["code"] == "INTERNAL" and events[5]["id"] == "c6", "ocr 在 M0 返回 INTERNAL")
    check(events[6]["code"] == "PARSE_ERROR" and events[6]["id"] is None, "非 JSON 行 → PARSE_ERROR 无 id")
    check(events[7]["code"] == "INTERNAL" and events[7]["id"] == "x9", "未知命令 → INTERNAL")
    check(events[8]["code"] == "PARSE_ERROR" and events[8]["id"] is None, "缺 id 的 ping → PARSE_ERROR")
    check(events[9]["code"] == "PARSE_ERROR" and "keywords" in events[9]["message"], "collect 缺字段逐项列出")
    check(w.stop_requested, "stop 置位")

    # 2. env 回显：只含键名
    buf2 = io.StringIO()
    Worker(buf2).handle({"type": "ping", "id": "e1", "env_keys": True})
    keys = json.loads(buf2.getvalue())["data"]["env_keys"]
    check(keys == sorted(set(keys)), "env_keys 为排序后的键名")
    check("PATH" in keys or "Path" in keys, "继承 PATH")

    # 3. golden 事件：附录 B 必填字段齐全、错误码在枚举内
    kinds = set()
    for ev in _golden("sidecar_events.jsonl"):
        kind = ev["type"]
        kinds.add(kind)
        missing = [k for k in EVENT_FIELDS[kind] if k not in ev]
        check(not missing, f"{kind} 缺字段 {missing}")
        if kind == "error":
            check(ev["code"] in ERROR_CODES, f"错误码不在枚举内：{ev['code']}")
    check(kinds == set(EVENT_FIELDS), f"golden 事件类型不全：{sorted(set(EVENT_FIELDS) - kinds)}")

    if failures:
        for f in failures:
            print(f"FAIL {f}", file=sys.stderr)
        return 1
    print(f"self-test ok: {len(commands)} commands, {len(EVENT_FIELDS)} event types")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="BossAgent Python sidecar")
    parser.add_argument("--self-test", action="store_true", help="回放 golden 文件并自检协议，不读 stdin")
    args = parser.parse_args(argv)
    if args.self_test:
        return self_test()

    # Windows 管道默认可能是本地代码页；统一 UTF-8 + LF，确保中文与 "…" 之类字符单行可达
    for stream in (sys.stdin, sys.stdout):
        stream.reconfigure(encoding="utf-8", errors="replace", newline="\n")  # type: ignore[attr-defined]
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")  # type: ignore[attr-defined]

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
