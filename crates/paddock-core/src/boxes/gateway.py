# The box's only way in or out. Runs in its own container, joined to the box's
# internal network and a per-box outbound network. The box cannot change it.
import http.client, ipaddress, json, os, select, socket, socketserver, threading

MODE = os.environ.get("PBX_MODE", "off")  # off | allow | open
ALLOW = [h for h in os.environ.get("PBX_ALLOW", "").split(",") if h]
BOX = os.environ.get("PBX_BOX", "box")
APP_PORT = int(os.environ.get("PBX_APP_PORT", "8000"))
TOKEN = os.environ.get("PBX_INGEST_TOKEN", "")
INGEST_PORT = int(os.environ.get("PBX_INGEST_PORT", "9915"))
MODEL_PORT = int(os.environ.get("PBX_MODEL_PORT", "0"))
HOST = "host.docker.internal"
MAX_BODY = 1 << 20


def log(*a):
    print(*a, flush=True)


def pipe(a, b):
    socks = [a, b]
    while True:
        ready, _, _ = select.select(socks, [], [], 600)
        if not ready:
            return
        for s in ready:
            data = s.recv(65536)
            if not data:
                return
            (b if s is a else a).sendall(data)


def allowed(host):
    if MODE == "open":
        return True
    return any(host == a or (a.startswith(".") and host.endswith(a)) for a in ALLOW)


def upstream(host, port):
    """Connect to an allowed public host, to the very address that was checked."""
    host = host.lower().rstrip(".")
    try:
        ipaddress.ip_address(host.strip("[]"))
        raise PermissionError("IP addresses are not allowed")
    except ValueError:
        pass
    if MODE == "off" or port not in (80, 443) or not allowed(host):
        raise PermissionError("not on the allow-list")
    # IPv4 only: one address family to reason about.
    ips = [r[4][0] for r in socket.getaddrinfo(host, port, socket.AF_INET, socket.SOCK_STREAM)]
    for ip in ips:
        a = ipaddress.ip_address(ip)
        if not a.is_global or a.is_multicast:
            raise PermissionError("resolves to a private address")
    return socket.create_connection((ips[0], port), timeout=20)


def read_head(sock):
    buf = b""
    while b"\r\n\r\n" not in buf:
        chunk = sock.recv(4096)
        if not chunk or len(buf) > 65536:
            return None, b""
        buf += chunk
    head, rest = buf.split(b"\r\n\r\n", 1)
    return head.decode("latin-1").split("\r\n"), rest


class Proxy(socketserver.BaseRequestHandler):
    def handle(self):
        c = self.request
        lines, rest = read_head(c)
        if not lines:
            return
        target = ""
        try:
            method, target, _ = lines[0].split(" ", 2)
            if method == "CONNECT":
                host, port = target.rsplit(":", 1)
                u = upstream(host, int(port))
                c.sendall(b"HTTP/1.1 200 Connection established\r\n\r\n")
            else:
                if not target.startswith("http://"):
                    raise PermissionError("proxy requests only")
                netloc, _, path = target[7:].partition("/")
                if netloc.startswith("["):
                    raise PermissionError("IP addresses are not allowed")
                if "@" in netloc:
                    raise PermissionError("userinfo is not allowed")
                host, _, port = netloc.partition(":")
                u = upstream(host, int(port or 80))
                keep = [l for l in lines[1:] if l.split(":")[0].lower() not in ("host", "connection", "proxy-connection")]
                head = [f"{method} /{path} HTTP/1.1", f"Host: {netloc}", "Connection: close"] + keep
                u.sendall(("\r\n".join(head) + "\r\n\r\n").encode("latin-1"))
            if rest:
                u.sendall(rest)
            log("ALLOW", target)
            with u:
                pipe(c, u)
        except PermissionError as e:
            log("DENY", target, e)
            c.sendall(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        except (OSError, ValueError) as e:
            log("FAIL", target, e)
            c.sendall(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")


def forward(host, port):
    class F(socketserver.BaseRequestHandler):
        def handle(self):
            try:
                with socket.create_connection((host, port), timeout=20) as u:
                    pipe(self.request, u)
            except OSError:
                pass

    return F


def ingest(path, body, ctype):
    """POST to Paddock's token-gated ingest listener, and to nothing else there."""
    h = http.client.HTTPConnection(HOST, INGEST_PORT, timeout=5)
    try:
        h.request("POST", path, body, {"Authorization": "Bearer " + TOKEN, "Content-Type": ctype})
        return h.getresponse().status
    finally:
        h.close()


def ingest_path(p):
    p = p.split("?")[0]
    if p.startswith("/ingest/"):
        p = p[7:]
    if p in ("/", "/dumps"):
        return "/ingest/dumps"
    if p in ("/logs", "/v1/traces"):
        return "/ingest" + p
    parts = p.strip("/").split("/")
    if len(parts) == 3 and parts[0] == "api" and parts[1].isdigit() and parts[2] == "envelope":
        return "/ingest/api/%s/envelope/" % parts[1]
    return None


class Relay(socketserver.BaseRequestHandler):
    def handle(self):
        c = self.request
        c.settimeout(10)
        lines, body = read_head(c)
        if not lines:
            return
        status = 404
        try:
            method, path, _ = lines[0].split(" ", 2)
            headers = dict((k.lower(), v.strip()) for k, _, v in (l.partition(":") for l in lines[1:]))
            dest = ingest_path(path)
            n = int(headers.get("content-length", "0"))
            if method == "POST" and dest and TOKEN and 0 <= n <= MAX_BODY:
                while len(body) < n:
                    chunk = c.recv(65536)
                    if not chunk:
                        break
                    body += chunk
                status = ingest(dest, body[:n], headers.get("content-type", "application/json"))
        except (OSError, ValueError, http.client.HTTPException) as e:
            log("INGEST", e)
            status = 502
        c.sendall(b"HTTP/1.1 %d x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n" % status)


class Smtp(socketserver.StreamRequestHandler):
    timeout = 30

    def say(self, s):
        self.wfile.write((s + "\r\n").encode())

    def handle(self):
        self.say("220 paddock box mail")
        frm, to = "", []
        while True:
            line = self.rfile.readline(4096).decode("utf-8", "replace")
            if not line:
                return
            verb = line[:4].upper()
            if verb == "MAIL":
                frm, to = line.partition(":")[2].strip(), []
                self.say("250 ok")
            elif verb == "RCPT":
                to.append(line.partition(":")[2].strip())
                self.say("250 ok")
            elif verb == "DATA":
                self.say("354 go")
                data = []
                size = 0
                while True:
                    l = self.rfile.readline(65536)
                    if not l or l in (b".\r\n", b".\n"):
                        break
                    size += len(l)
                    if size < MAX_BODY // 2:
                        data.append(l[1:] if l.startswith(b"..") else l)
                raw = b"".join(data).decode("utf-8", "replace")
                subject = next((l[8:].strip() for l in raw.splitlines() if l.lower().startswith("subject:")), "")
                log("MAIL", to, subject)
                if TOKEN:
                    try:
                        ingest("/ingest/dumps", json.dumps({"type": "mail", "label": "mail: " + subject, "from": frm, "to": to, "subject": subject, "value": raw[:200000]}), "application/json")
                    except (OSError, http.client.HTTPException) as e:
                        log("INGEST", e)
                self.say("250 captured")
            elif verb == "QUIT":
                self.say("221 bye")
                return
            else:
                self.say("250 ok")


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


def serve(port, handler):
    s = Server(("0.0.0.0", port), handler)
    threading.Thread(target=s.serve_forever, daemon=True).start()


serve(8000, forward(BOX, APP_PORT))
if MODE != "off":
    serve(3128, Proxy)
for p in (9912, 9915, 4318):
    serve(p, Relay)
serve(1025, Smtp)
if MODEL_PORT:
    serve(MODEL_PORT, forward(HOST, MODEL_PORT))
log("gateway ready", MODE)
threading.Event().wait()
