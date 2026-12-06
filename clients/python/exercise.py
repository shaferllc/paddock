import asyncio, logging, os, sys
sys.path.insert(0, os.path.dirname(__file__))
import paddock as p

if os.environ.get("PADDOCK_EXERCISE") == "log":
    log = logging.getLogger("t"); log.addHandler(p.Handler()); log.warning("remote slow %s password=hunter2", 12)
    sys.exit(0)

p.dump({"a": 1}, label="lbl", color="green", request="/x")
p.dump(object(), label="odd")
with p.measure("work"):
    pass
p.query("select * from users where id = ?", [1], 12)

def app(environ, sr):
    sr("201 Created", [])
    return [b""]
p.WSGIMiddleware(app)({"REQUEST_METHOD": "GET", "PATH_INFO": "/hello", "QUERY_STRING": "x=1"}, lambda *a: None)

async def asgi(scope, receive, send):
    await send({"type": "http.response.start", "status": 202})
async def noop(m): pass
asyncio.run(p.ASGIMiddleware(asgi)({"type": "http", "method": "GET", "path": "/asgi", "query_string": b""}, None, noop))

p.install_excepthook()
try:
    raise ValueError("boom")
except ValueError:
    sys.excepthook(*sys.exc_info())
log = logging.getLogger("t"); log.addHandler(p.Handler()); log.warning("slow %s", 12)
