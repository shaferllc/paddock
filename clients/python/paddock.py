# Copyright (c) 2026 Shafer LLC. MIT License (see LICENSE-MIT in the repo root).
"""Paddock client for Python 3.9+ (stdlib only). Never raises, never waits more than 1s.

    import paddock
    paddock.dump({"a": 1}, label="state", color="blue")
    with paddock.measure("checkout"): ...
    app = paddock.WSGIMiddleware(app)      # or paddock.ASGIMiddleware(app)
    paddock.install_excepthook()
    logging.getLogger().addHandler(paddock.Handler())   # or paddock.log("warning", "msg", "name")

Env: DUMPS_HOST / DUMPS_PORT (default 127.0.0.1:9912), PADDOCK_TRACES_PORT
(4318, errors), PADDOCK_SITE (default: script name), PADDOCK_ENV / APP_ENV
(environment tag), PADDOCK_RELEASE, PADDOCK_INGEST_URL + PADDOCK_INGEST_TOKEN (remote). Calls are synchronous with
a 1s timeout; wrap in a thread if the daemon may hang.
"""
import contextvars
import json
import logging
import os
import re
import sys
import time
import traceback
import urllib.request
import uuid
from contextlib import contextmanager
from datetime import datetime, timezone

_request = contextvars.ContextVar("paddock_request", default=None)


def _host():
    return os.environ.get("DUMPS_HOST") or "127.0.0.1"


def _site():
    return os.environ.get("PADDOCK_SITE") or os.path.basename(sys.argv[0] or "") or "python"


def _env():
    """PADDOCK_ENV, else APP_ENV/FLASK_ENV, normalised: local | staging | production | custom."""
    e = (os.environ.get("PADDOCK_ENV") or os.environ.get("APP_ENV") or os.environ.get("FLASK_ENV") or "").strip().lower()
    e = {"prod": "production", "stage": "staging", "": "local", "dev": "local", "development": "local", "testing": "local"}.get(e, e)
    return e if re.fullmatch(r"[a-z0-9._-]{1,32}", e) else "local"


def _remote():
    """(base URL, token) when PADDOCK_INGEST_URL + PADDOCK_INGEST_TOKEN are both set."""
    u, t = os.environ.get("PADDOCK_INGEST_URL"), os.environ.get("PADDOCK_INGEST_TOKEN")
    return (u.rstrip("/"), t) if u and t else None


def _post(url, body, ctype, timeout):
    try:
        hdr = {"content-type": ctype, "x-paddock-env": _env()}
        if _remote():
            hdr["authorization"] = "Bearer " + _remote()[1]
        req = urllib.request.Request(url, body, hdr)
        urllib.request.urlopen(req, timeout=timeout).read()
    except Exception:
        pass


def _send(payload, timeout=1):
    payload.setdefault("site", _site())
    payload.setdefault("environment", _env())
    if os.environ.get("PADDOCK_RELEASE"):
        payload.setdefault("release", os.environ["PADDOCK_RELEASE"])
    if payload.get("request") is None and _request.get():
        payload["request"] = _request.get()
    url = _remote()[0] + "/dumps" if _remote() else "http://%s:%s/" % (_host(), os.environ.get("DUMPS_PORT") or "9912")
    try:
        body = json.dumps(payload, default=str).encode()
    except Exception:
        body = json.dumps({**payload, "value": repr(payload.get("value"))}, default=str).encode()
    _post(url, body, "application/json", timeout)


def dump(value, label=None, color=None, pause=False, screen=None, **extra):
    _send({"type": "dump", "value": value, "label": label, "color": color, "pause": pause, "screen": screen, **extra},
          65 if pause else 1)


@contextmanager
def measure(name):
    """`with paddock.measure("name"):` times the block."""
    _send({"type": "measure", "name": name, "action": "start", "time_ms": time.time() * 1000})
    try:
        yield
    finally:
        _send({"type": "measure", "name": name, "action": "stop", "time_ms": time.time() * 1000})


def query(sql, bindings=None, time_ms=0, **extra):
    _send({"type": "query", "sql": sql, "bindings": list(bindings or []), "time_ms": time_ms, **extra})


def request(method, url, status, time_ms):
    _send({"type": "request", "method": method, "url": url, "status": status, "time_ms": time_ms, "request": url})


class WSGIMiddleware:
    def __init__(self, app):
        self.app = app

    def __call__(self, environ, start_response):
        t = time.perf_counter()
        url = environ.get("PATH_INFO", "/") + ("?" + environ["QUERY_STRING"] if environ.get("QUERY_STRING") else "")
        tok, seen = _request.set(url), [500]

        def sr(status, headers, exc_info=None):
            seen[0] = int(status.split()[0])
            return start_response(status, headers, exc_info)

        try:
            return self.app(environ, sr)
        except Exception as e:
            capture_exception(e)
            raise
        finally:
            request(environ.get("REQUEST_METHOD", "GET"), url, seen[0], (time.perf_counter() - t) * 1000)
            _request.reset(tok)


class ASGIMiddleware:
    def __init__(self, app):
        self.app = app

    async def __call__(self, scope, receive, send):
        if scope["type"] != "http":
            return await self.app(scope, receive, send)
        import asyncio
        t, seen = time.perf_counter(), [500]
        url = scope.get("path", "/") + ("?" + scope["query_string"].decode() if scope.get("query_string") else "")
        tok = _request.set(url)

        async def snd(msg):
            if msg["type"] == "http.response.start":
                seen[0] = msg["status"]
            await send(msg)

        try:
            await self.app(scope, receive, snd)
        except Exception as e:
            await asyncio.to_thread(capture_exception, e)
            raise
        finally:
            await asyncio.to_thread(request, scope.get("method", "GET"), url, seen[0], (time.perf_counter() - t) * 1000)
            _request.reset(tok)


def capture_exception(exc=None, level="error"):
    """Post an exception (default: the one being handled) to the Errors page."""
    try:
        exc = exc or sys.exc_info()[1]
        if exc is None:
            return
        frames = [{"filename": f.filename, "lineno": f.lineno, "function": f.name,
                   "in_app": "site-packages" not in f.filename and "/lib/python" not in f.filename}
                  for f in traceback.extract_tb(exc.__traceback__)]  # oldest first
        eid = uuid.uuid4().hex
        now = datetime.now(timezone.utc).isoformat()
        event = {"event_id": eid, "timestamp": now, "platform": "python", "level": level, "environment": _env(),
                 "release": os.environ.get("PADDOCK_RELEASE"), "server_name": _site(),
                 "exception": {"values": [{"type": type(exc).__name__, "value": str(exc), "stacktrace": {"frames": frames}}]}}
        body = "%s\n{\"type\":\"event\"}\n%s\n" % (json.dumps({"event_id": eid, "sent_at": now, "dsn": "http://%s@%s/1" % (_site(), _host())}), json.dumps(event, default=str))
        _post(_remote()[0] + "/api/1/envelope/" if _remote() else
              "http://%s:%s/api/1/envelope/" % (_host(), os.environ.get("PADDOCK_TRACES_PORT") or "4318"),
              body.encode(), "application/x-sentry-envelope", 1)
    except Exception:
        pass


def install_excepthook():
    """Report uncaught exceptions, then run the previous hook."""
    prev = sys.excepthook

    def hook(t, v, tb):
        v.__traceback__ = v.__traceback__ or tb
        capture_exception(v, "fatal")
        prev(t, v, tb)

    sys.excepthook = hook


def log(level, message, logger=None):
    """Remote: POST one line to <ingest>/logs (the daemon redacts secrets). Local: a dump labelled `log:LEVEL`."""
    try:
        level, message = str(level).lower(), str(message)
        if _remote():
            body = {"level": level, "message": message[:4000], "logger": logger, "site": _site(), "environment": _env(),
                    "time": int(time.time() * 1000)}
            if os.environ.get("PADDOCK_RELEASE"):
                body["release"] = os.environ["PADDOCK_RELEASE"]
            _post(_remote()[0] + "/logs", json.dumps(body).encode(), "application/json", 1)
        else:
            color = "red" if level in ("error", "critical", "fatal") else "orange" if level in ("warning", "warn") else "gray"
            dump({"message": message, "logger": logger}, label="log:" + level.upper(), color=color)
    except Exception:
        pass


class Handler(logging.Handler):
    """logging.Handler: remote -> POST /logs; local -> dumps labelled `log:LEVEL`. Exceptions go to Errors too."""

    def emit(self, record):
        try:
            n = record.levelno
            log("critical" if n >= 50 else "error" if n >= 40 else "warning" if n >= 30 else "info" if n >= 20 else "debug",
                record.getMessage(), record.name)
            if record.exc_info and record.exc_info[1]:
                capture_exception(record.exc_info[1])
        except Exception:
            pass
