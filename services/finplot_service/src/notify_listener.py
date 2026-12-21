"""
notify_listener.py — Push-notification receiver for backfill completion.

Analytics service POSTs {"job_name":"...","status":"done","rows":N}
to /backfill-done when an indicator backfill finishes.

DataWorker.drain_completed() picks these up each cycle, clears
the HTF cache + enqueue cooldown, and forces an immediate re-query
so the indicator appears on the chart within seconds instead of
waiting up to 5 minutes.

Usage:
    from notify_listener import start_listener, drain_completed
    start_listener()          # once at startup
    completed = drain_completed()  # each DataWorker cycle
"""
import json
import logging
import os
import threading
from http.server import HTTPServer, BaseHTTPRequestHandler
from typing import Dict

log = logging.getLogger("notify_listener")

_completed: Dict[str, dict] = {}
_lock = threading.Lock()

LISTEN_PORT = int(os.getenv("NOTIFY_LISTEN_PORT", "8082"))


class _Handler(BaseHTTPRequestHandler):

    def do_POST(self):
        if self.path == "/backfill-done":
            length = int(self.headers.get("Content-Length", 0))
            body = json.loads(self.rfile.read(length)) if length else {}
            job_name = body.get("job_name", "")
            if job_name:
                with _lock:
                    _completed[job_name] = body
                log.info("backfill-done: %s  rows=%s", job_name, body.get("rows", "?"))
            try:
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b"ok")
            except BrokenPipeError:
                pass
        else:
            try:
                self.send_response(404)
                self.end_headers()
            except BrokenPipeError:
                pass

    def log_message(self, *args):
        pass


def start_listener(port: int = LISTEN_PORT):
    """Start the notification listener in a daemon thread.

    Tolerates port conflicts (e.g. native run while docker container holds
    the default port): tries up to 5 sequential ports, then returns None
    so the app keeps running without backfill notifications.
    """
    for candidate in (port, port + 1, port + 2, port + 3, port + 4):
        try:
            server = HTTPServer(("0.0.0.0", candidate), _Handler)
            t = threading.Thread(target=server.serve_forever, daemon=True, name="notify-listen")
            t.start()
            log.info("listening on 0.0.0.0:%d/backfill-done", candidate)
            return server
        except OSError as e:
            log.warning("port %d unavailable (%s) — trying next", candidate, e)
    log.warning("no free port — backfill notifications disabled")
    return None


def drain_completed() -> Dict[str, dict]:
    """Atomically drain all received notifications since last call."""
    with _lock:
        out = dict(_completed)
        _completed.clear()
    return out


def has_pending() -> bool:
    """Non-destructive check: are there un-drained notifications?"""
    with _lock:
        return len(_completed) > 0