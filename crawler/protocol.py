"""sidecar 内部契约（ARCH §9.6、附录 B）：命令分发器（worker.py）与浏览器后端（boss_crawler.py）共用。

只用标准库；真实模式由 worker 主线程预导入 DrissionPage，浏览器命令仍在工作线程执行。单独成模块是为了避免
``python worker.py`` 以 ``__main__`` 身份运行时再被 ``from worker import …`` 重复导入
（两份 ``WorkerError`` 类互不相等，异常映射会失效）。
"""

from __future__ import annotations

import threading
from typing import Any, NamedTuple

WORKER_VERSION = "0.2.0"

# error.code 枚举（附录 B）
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


class WorkerError(Exception):
    """后端以协议错误码终止任务；分发器把它映射为 ``error{id, code, message, detail}``。"""

    def __init__(self, code: str, message: str, detail: Any = None) -> None:
        super().__init__(message)
        assert code in ERROR_CODES, code
        self.code = code
        self.message = message
        self.detail = detail


class JobResult(NamedTuple):
    """任务正常结束的载荷：``collect`` / ``process_partial`` 填 ``stats``（停止时 ``stats.stopped``）与可选的 ``partial_file``，
    ``login`` 填 ``data``（停止时 ``data.stopped``）。"""

    data: dict[str, Any] | None = None
    stats: dict[str, Any] | None = None
    partial_file: str | None = None


class StopToken:
    """停止信号：主线程 ``set``，工作线程在可中断点检查或用它睡眠。"""

    def __init__(self, event: threading.Event) -> None:
        self._event = event

    @property
    def stopped(self) -> bool:
        return self._event.is_set()

    def wait(self, seconds: float) -> bool:
        """可被 ``stop`` 立刻打断的等待；返回 ``True`` 表示停止已请求。"""
        return self._event.wait(seconds)


class Backend:
    """后端接口：``login`` / ``collect`` / ``process_partial`` 收 ``(cmd, stop, emit)`` 并返回 :class:`JobResult`，失败抛 :class:`WorkerError`。

    ``request_stop`` 由主线程在收到 ``stop`` 时调用，用于打断阻塞中的浏览器等待；
    工作线程随后仍会在下一个可中断点通过 ``stop.stopped`` 自行退出。
    """

    def login(self, cmd: dict[str, Any], stop: StopToken, emit: Any) -> JobResult:
        raise NotImplementedError

    def collect(self, cmd: dict[str, Any], stop: StopToken, emit: Any) -> JobResult:
        raise NotImplementedError

    def process_partial(self, cmd: dict[str, Any], stop: StopToken, emit: Any) -> JobResult:
        """断点续采（PRD F-02-05）：回传快照里详情完整的岗位，并补全待补详情；仍有剩余时重写快照并带 ``partial_file``。"""
        raise NotImplementedError

    def request_stop(self) -> None:
        raise NotImplementedError
