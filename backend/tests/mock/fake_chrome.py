"""假 Chrome DevTools 端点（tests/cdp_preflight.rs）：在 --remote-debugging-port 指定端口回 /json/version，直到被结束。

命令行与本应用启动的 Chrome 主进程同样带 --user-data-dir=<HOME>/projects/p_<id>/.chrome_profile，
供启动对账 / 预检按命令行识别归属；只监听回环，不访问网络。
"""
import http.server
import sys

PREFIX = "--remote-debugging-port="
PORT = int(next(a[len(PREFIX):] for a in sys.argv if a.startswith(PREFIX)))


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = b'{"Browser": "FakeChrome/130.0.0.0", "webSocketDebuggerUrl": ""}'
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


http.server.HTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
