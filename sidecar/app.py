"""HTTP sidecar for Shoelace.

Sends Shoelace's requests to Threads with the TLS and HTTP/2 fingerprint of
Firefox (curl_cffi / curl-impersonate) instead of the one of a Rust library,
which no browser has. Shoelace chooses every header and their order. The
sidecar only changes how the connection looks.

Protocol: POST /fetch with JSON {"url", "method", "headers": [[name, value],
...], "body", "client", "stream"}. The answer is the body as Threads sent it,
already decompressed, with its status in Fetch-Status and its headers in
Fetch-Headers, as a JSON list of [name, value]. When the request fails, the
answer is a 502 with JSON {"error"}. With "stream" the body is sent as it
arrives, and only as fast as Shoelace reads it.

A browser keeps its connections open and sends every request over them, so the
sidecar does too. Each client that Shoelace names is a different browser, with
its own connections. The exception is "stream", where each request opens one.
Cookies are up to Shoelace: the sidecar keeps none.
"""

import json
import os
import re
import signal
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit

from curl_cffi import CurlOpt, requests

IMPERSONATE = os.environ.get("IMPERSONATE", "firefox160")
ALLOWED_HOSTS = [
    host.strip().lower()
    for host in os.environ.get(
        "ALLOWED_HOSTS", "threads.com,cdninstagram.com,fbcdn.net"
    ).split(",")
    if host.strip()
]
TIMEOUT = float(os.environ.get("TIMEOUT", "30"))
PORT = int(os.environ.get("PORT", "35358"))
MAX_REQUEST = 1 << 20

# Without "stream", the whole body is in memory
MAX_BODY = 64 << 20

# Requests that a client can have at once. The rest wait for their turn
MAX_SESSIONS = int(os.environ.get("MAX_SESSIONS", "6"))
CLIENT_NAME = re.compile(r"[a-z]{1,16}")

# The body is sent already decompressed, so these no longer describe it
DROPPED_HEADERS = {"content-encoding", "content-length", "transfer-encoding"}


def is_allowed(url):
    """Only HTTPS to Threads, so that nobody can use this as an open proxy."""
    parts = urlsplit(url)
    host = (parts.hostname or "").lower()
    return parts.scheme == "https" and any(
        host == allowed or host.endswith("." + allowed) for allowed in ALLOWED_HOSTS
    )


def new_session():
    # Any thread can use it. By default, each one would connect again
    return requests.Session(
        impersonate=IMPERSONATE, default_headers=False, use_thread_local_curl=False
    )


class Pool:
    """Sessions of a client. The last one used goes first, so that most
    requests share a connection, as in a browser."""

    def __init__(self):
        self.free = threading.Condition()
        self.idle = []
        self.count = 0

    def take(self):
        with self.free:
            while not self.idle and self.count >= MAX_SESSIONS:
                self.free.wait()
            if self.idle:
                return self.idle.pop()
            self.count += 1
        return new_session()

    def give(self, session, broken):
        with self.free:
            if broken:
                self.count -= 1
            else:
                self.idle.append(session)
            self.free.notify()
        if broken:
            session.close()


POOLS = {}
POOLS_LOCK = threading.Lock()


def pool(client):
    with POOLS_LOCK:
        return POOLS.setdefault(client, Pool())


def send(session, request, stream):
    body = (request.get("body") or "").encode("utf-8")

    # curl adds these on its own. The rest go as Shoelace says
    accept_encoding = None
    headers = []
    order = ["host"]
    for name, value in request.get("headers") or []:
        if body and name.lower() == "origin":
            order.append("content-length")
        order.append(name.lower())
        if name.lower() == "accept-encoding":
            accept_encoding = value
        elif name.lower() == "cookie":
            # Firefox sends each one in a header of its own
            headers += [(name, cookie) for cookie in value.split("; ")]
        else:
            headers.append((name, value))

    session.curl_options = {CurlOpt.HTTPHEADER_ORDER: ",".join(order)}
    if not stream:
        session.curl_options[CurlOpt.MAXFILESIZE_LARGE] = MAX_BODY
    return session.request(
        request.get("method") or "GET",
        request["url"],
        headers=headers,
        data=body or None,
        accept_encoding=accept_encoding,
        allow_redirects=False,  # Shoelace decides whether to follow them
        discard_cookies=True,
        stream=stream,
        timeout=TIMEOUT,
    )


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        if not self.path == "/fetch":
            return self.answer(404, {"error": "not found"})

        length = int(self.headers.get("Content-Length") or 0)
        if length > MAX_REQUEST:
            return self.answer(413, {"error": "request too large"})
        try:
            request = json.loads(self.rfile.read(length))
            client = request.get("client") or "visitor"
            if not is_allowed(request.get("url") or ""):
                raise ValueError("host not allowed")
            if not CLIENT_NAME.fullmatch(client):
                raise ValueError("bad client name")
        except (AttributeError, TypeError, ValueError) as error:
            return self.answer(400, {"error": str(error)})

        self.fetch(request, pool(client))

    def fetch(self, request, sessions):
        # Someone can leave a video paused for hours, so these don't wait in line
        stream = request.get("stream") is True
        session = new_session() if stream else sessions.take()
        response = None
        broken = True
        started = False
        try:
            response = send(session, request, stream)
            headers = [
                [name, value]
                for name, value in response.headers.multi_items()
                if name.lower() not in DROPPED_HEADERS
            ]
            started = True
            self.send_response(200)
            self.send_header("Fetch-Status", str(response.status_code))
            self.send_header("Fetch-Headers", json.dumps(headers))
            # With its size, Shoelace can tell if a file was cut
            size = response.headers.get("content-length")
            if not stream:
                size = len(response.content)
            elif "content-encoding" in response.headers:
                size = None
            if size is not None:
                self.send_header("Content-Length", str(size))
            self.end_headers()
            for chunk in response.iter_content() if stream else [response.content]:
                self.wfile.write(chunk)
            broken = False
        except Exception as error:  # noqa: BLE001 - Shoelace says what went wrong
            # Once the answer starts, all that is left is to cut it
            self.close_connection = True
            if not started:
                self.answer(502, {"error": f"{type(error).__name__}: {error}"})
        finally:
            if stream:
                if response is not None:
                    response.close()
                session.close()
            else:
                sessions.give(session, broken)

    def do_GET(self):
        if self.path == "/health":
            return self.answer(200, {"ok": True, "impersonate": IMPERSONATE})
        return self.answer(404, {"error": "not found"})

    def answer(self, status, payload):
        data = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *args):
        # Nothing is logged, since requests say what visitors look at
        pass


if __name__ == "__main__":
    # Docker stops it with SIGTERM, which the first process of a container ignores
    # unless it says otherwise. Without this it takes ten seconds to give up
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    print(f"Listening on port {PORT} as {IMPERSONATE}, for {ALLOWED_HOSTS}", flush=True)
    ThreadingHTTPServer(("0.0.0.0", PORT), Handler).serve_forever()
