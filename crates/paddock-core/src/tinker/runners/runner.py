# Paddock Tinker runner for Python. Piped on stdin; request in PADDOCK_TINKER_REQ.
# Speaks docs/tinker-protocol.md.
import ast, asyncio, base64, dataclasses, datetime, decimal, enum, inspect, io, json, math, os, re, sys, time, traceback, warnings

REQ = json.loads(base64.b64decode(os.environ.pop("PADDOCK_TINKER_REQ")))
OPT = REQ.get("options", {})
NONCE = REQ.get("nonce")
OUT = sys.__stdout__
START = time.time()
QUERIES = 0
KEEP = []  # context managers entered during boot must outlive it


def emit(t, **f):
    f = {"t": t, **f}
    if NONCE:
        f["n"] = NONCE
    OUT.write(json.dumps(f, default=str) + "\n")
    OUT.flush()


def user_line():
    f = sys._getframe(1)
    while f:
        if f.f_code.co_filename == "tinker":
            return f.f_lineno
        f = f.f_back
    return None


class Capture(io.TextIOBase):
    def writable(self):
        return True

    def write(self, s):
        if s:
            emit("stdout", line=user_line(), text=str(s))
        return len(s)


class Nodes:
    def __init__(self):
        self.depth = OPT.get("max_depth", 6)
        self.items = OPT.get("max_items", 200)
        self.string = OPT.get("max_string", 20000)
        self.budget = OPT.get("max_nodes", 20000)

    def node(self, v, d=0, seen=()):
        self.budget -= 1
        name = (type(v).__module__ + "." + type(v).__qualname__).replace("builtins.", "").replace("__tinker__.", "")
        if v is None:
            return {"k": "null"}
        if isinstance(v, enum.Enum):
            return {"k": "enum", "class": name, "case": v.name, "value": v.value if isinstance(v.value, (int, str)) else repr(v.value)}
        if isinstance(v, bool):
            return {"k": "bool", "v": v}
        if isinstance(v, int):
            if abs(v) < 2**53:
                return {"k": "int", "v": int(v)}
            return {"k": "int", "v": 0, "s": str(v)}
        if isinstance(v, float):
            return {"k": "float", "v": v} if math.isfinite(v) else {"k": "float", "v": None, "repr": repr(v)}
        if isinstance(v, str):
            return {"k": "string", "v": v[: self.string], "len": len(v), "truncated": len(v) > self.string}
        if isinstance(v, (bytes, bytearray)):
            return {"k": "string", "v": base64.b64encode(v[: self.string]).decode(), "len": len(v), "truncated": len(v) > self.string, "binary": True, "encoding": "base64"}
        if isinstance(v, (datetime.date, datetime.time)):
            return {"k": "datetime", "class": name, "iso": v.isoformat(), "human": str(v)}
        if isinstance(v, decimal.Decimal):
            return {"k": "string", "v": str(v), "len": len(str(v)), "class": name}
        if inspect.isroutine(v):
            code = getattr(v, "__code__", None)
            return {"k": "closure", "file": code.co_filename if code else "", "line": code.co_firstlineno if code else 0}
        ref = "#%d" % (id(v) % 100000)
        if id(v) in seen:
            return {"k": "recursion", "ref": ref}
        if d >= self.depth or self.budget <= 0:
            return {"k": "depth", "class": name}
        seen = (*seen, id(v))
        kid = lambda x: self.node(x, d + 1, seen)

        meta = getattr(type(v), "_meta", None)
        if meta is not None and hasattr(v, "_state") and hasattr(meta, "concrete_fields"):  # Django model
            attrs = {f.attname: kid(v.__dict__.get(f.attname)) for f in meta.concrete_fields}
            rel = {k: kid(x) for k, x in getattr(v._state, "fields_cache", {}).items()}
            return {"k": "model", "class": name, "table": meta.db_table, "attributes": attrs, "relations": rel, "dirty": [], "exists": not v._state.adding, "id": ref, "key": str(v.pk)}
        table = getattr(type(v), "__tablename__", None)
        if table and hasattr(v, "_sa_instance_state"):  # SQLAlchemy model
            attrs = {k: kid(x) for k, x in vars(v).items() if not k.startswith("_")}
            return {"k": "model", "class": name, "table": table, "attributes": attrs, "relations": {}, "dirty": [], "exists": v._sa_instance_state.persistent, "id": ref}
        if hasattr(v, "_iterable_class") and hasattr(v, "model"):  # Django QuerySet
            rows = list(v[: self.items + 1])
            return {"k": "collection", "class": name, "len": len(rows[: self.items]), "items": [kid(x) for x in rows[: self.items]], "truncated": len(rows) > self.items}
        if isinstance(v, dict):
            pairs = list(v.items())
            items = [{"key": k if isinstance(k, (str, int)) else repr(k), "value": kid(x)} for k, x in pairs[: self.items]]
            return {"k": "array", "len": len(pairs), "list": False, "items": items, "truncated": len(pairs) > self.items}
        if isinstance(v, (list, tuple, set, frozenset)):
            xs = list(v)
            items = [{"key": i, "value": kid(x)} for i, x in enumerate(xs[: self.items])]
            return {"k": "array", "len": len(xs), "list": True, "items": items, "truncated": len(xs) > self.items}

        props = None
        if dataclasses.is_dataclass(v) and not isinstance(v, type):
            props = {f.name: getattr(v, f.name, None) for f in dataclasses.fields(v)}
        elif hasattr(type(v), "model_fields") and not isinstance(v, type):  # pydantic
            props = {k: getattr(v, k, None) for k in type(v).model_fields}
        elif not isinstance(v, (type, type(sys))) and getattr(v, "__dict__", None):
            props = vars(v)
        if props is not None:
            ps = [{"name": k, "vis": "private" if k.startswith("_") else "public", "value": kid(x)} for k, x in list(props.items())[: self.items]]
            return {"k": "object", "class": name, "id": ref, "props": ps, "truncated": len(props) > self.items}
        r = repr(v)
        return {"k": "string", "v": r[: self.string], "len": len(r), "truncated": len(r) > self.string, "class": name}


def fail(e):
    tb = traceback.extract_tb(e.__traceback__)
    frames = [{"file": f.filename, "line": f.lineno or 0, "call": f.name} for f in reversed(tb) if f.filename != "<stdin>"]
    line = next((f["line"] for f in frames if f["file"] == "tinker"), 0)
    msg = str(e)
    if isinstance(e, SyntaxError) and e.filename == "tinker":
        line, msg = e.lineno or 0, e.msg
    emit("error", **{"class": type(e).__name__, "message": msg, "file": "tinker" if line else "", "line": line, "trace": frames[:30]})


def hook_sql(sql, params, ms, conn):
    global QUERIES
    QUERIES += 1
    if OPT.get("trace_queries", True):
        if isinstance(params, dict):
            params = list(params.values())
        binds = [p if isinstance(p, (int, float, str, bool, type(None))) else str(p) for p in (params or [])]
        emit("query", sql=str(sql), bindings=binds, ms=round(ms, 2), connection=conn, line=user_line())


def read(p):
    if not os.path.isfile(p):
        return ""
    with open(p, encoding="utf-8", errors="replace") as f:
        return f.read()


def boot(ns):
    """Framework bootstrap. Returns (driver, version, cleanup)."""
    deps = (read("requirements.txt") + read("pyproject.toml") + read("Pipfile")).lower()
    if os.path.isfile("manage.py"):
        m = re.search(r"DJANGO_SETTINGS_MODULE['\"]\s*,\s*['\"]([\w.]+)", read("manage.py"))
        if m:
            os.environ.setdefault("DJANGO_SETTINGS_MODULE", m.group(1))
        os.environ.setdefault("DJANGO_ALLOW_ASYNC_UNSAFE", "true")
        import django
        django.setup()
        from django.apps import apps
        from django.conf import settings
        from django.db import connections, transaction

        for model in apps.get_models():
            ns.setdefault(model.__name__, model)
        ns["settings"] = settings

        def wrapper(alias):
            def run(execute, sql, params, many, context):
                t = time.time()
                try:
                    return execute(sql, params, many, context)
                finally:
                    hook_sql(sql, params, (time.time() - t) * 1000, alias)

            return run

        for a in connections:
            hook = connections[a].execute_wrapper(wrapper(a))
            hook.__enter__()
            KEEP.append(hook)
        cleanup = None
        if OPT.get("read_only"):
            aliases = list(connections)
            atomics = [transaction.atomic(using=a) for a in aliases]
            for a in atomics:
                a.__enter__()

            def cleanup():
                for alias, a in reversed(list(zip(aliases, atomics))):
                    transaction.set_rollback(True, using=alias)
                    a.__exit__(None, None, None)

        return "django", django.get_version(), cleanup

    if any(x in deps for x in ("sqlalchemy", "flask", "fastapi")):
        try:
            from sqlalchemy import event
            from sqlalchemy.engine import Engine

            @event.listens_for(Engine, "before_cursor_execute")
            def before(conn, cursor, statement, params, context, many):
                context._pd_t = time.time()

            @event.listens_for(Engine, "after_cursor_execute")
            def after(conn, cursor, statement, params, context, many):
                hook_sql(statement, params, (time.time() - context._pd_t) * 1000, conn.engine.name)
        except ImportError:
            pass

    for mod in ("app.main", "main", "app", "wsgi", "src.main"):
        path = mod.replace(".", "/")
        file = path + ".py" if os.path.isfile(path + ".py") else os.path.join(path, "__init__.py")
        src = read(file)
        framework = "fastapi" if "FastAPI(" in src else "flask" if "Flask(" in src else None
        if framework is None and "create_app" in src and "flask" in deps:
            framework = "flask"
        if framework is None:
            continue
        m = __import__(mod, fromlist=["*"])
        app = getattr(m, "app", None)
        if app is None and hasattr(m, "create_app"):
            app = m.create_app()
        ns.update({k: v for k, v in vars(m).items() if not k.startswith("__")})
        if app is not None:
            ns["app"] = app
            if framework == "flask":
                app.app_context().push()
        return framework, None, None
    return "plain", None, None


def main():
    sys.stdout = sys.stderr = Capture()
    cwd = REQ.get("cwd") or os.getcwd()
    os.chdir(cwd)
    sys.path[0:0] = [cwd, os.path.join(cwd, "src")]
    ns = {"__name__": "__tinker__"}
    nodes = Nodes()

    def dump(*values):
        for v in values:
            emit("dump", line=user_line(), value=nodes.node(v))
        return values[0] if values else None

    ns["dump"] = dump
    warnings.showwarning = lambda m, c, f, l, file=None, line=None: emit("warning", severity=c.__name__, message=str(m), file=f, line=l)
    import logging

    class Log(logging.Handler):
        def emit(self, r):
            emit("log", level=r.levelname.lower(), message=r.getMessage())

    ok, driver, version, cleanup, boot_error = True, "plain", None, None, None
    try:
        if REQ.get("project"):
            driver, version, cleanup = boot(ns)
    except BaseException as e:
        boot_error = e
    start = {"driver": driver, "language": "python", "runtime": "Python " + sys.version.split()[0], "cwd": cwd}
    if version:
        start["framework_version"] = version
    emit("start", **start)
    if boot_error is not None:
        fail(boot_error)
        ok = False
    elif OPT.get("read_only") and driver != "django":
        emit("error", **{"class": "ReadOnly", "message": "Read-only runs are only supported for Django projects in Python.", "file": "", "line": 0, "trace": []})
        ok = False
    else:
        logging.getLogger().addHandler(Log())
        try:
            tree = ast.parse(REQ["code"], "tinker")
            last = tree.body.pop() if tree.body and isinstance(tree.body[-1], ast.Expr) else None
            flags = ast.PyCF_ALLOW_TOP_LEVEL_AWAIT
            loop = asyncio.new_event_loop()
            asyncio.set_event_loop(loop)

            def run(code):
                r = eval(code, ns)
                return loop.run_until_complete(r) if code.co_flags & inspect.CO_COROUTINE else r

            run(compile(tree, "tinker", "exec", flags))
            if last is not None:
                value = run(compile(ast.Expression(last.value), "tinker", "eval", flags))
                # A trailing print() or other None-returning call is not worth a result.
                if value is not None or not isinstance(last.value, ast.Call):
                    emit("result", line=last.lineno, value=nodes.node(value), expr=ast.unparse(last.value)[:200])
        except SystemExit:
            pass
        except BaseException as e:
            fail(e)
            ok = False
    if cleanup:
        cleanup()
    peak = 0
    try:
        import resource

        peak = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss * (1 if sys.platform == "darwin" else 1024)
    except ImportError:
        pass
    emit("end", ms=round((time.time() - START) * 1000, 2), memory_peak=peak, queries=QUERIES, ok=ok)
    OUT.flush()
    os._exit(0)  # do not wait on threads the app started


main()
