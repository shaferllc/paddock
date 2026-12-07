

# ---- completion mode -----------------------------------------------------------
# Appended to runner.py (minus its `main()` call). REQ["code"] is the text before
# the cursor. The user's code is parsed, never evaluated: names come from imports
# and assignments in the syntax tree, members from the objects' dictionaries, so
# no property, __getattr__ or __dir__ runs.
import builtins, importlib, importlib.util, keyword

GUARD = os.environ.pop("PADDOCK_TINKER_GUARD", "")  # set while untrusted
SKIP = {"antigravity", "this"}  # stdlib modules that act on import


class Inst:
    """An instance of `cls` that is never constructed."""

    def __init__(self, cls):
        self.cls = cls


def load(name):
    try:
        top = name.split(".")[0]
        if top in SKIP:
            return None
        spec = importlib.util.find_spec(top)
        if spec is None:
            return None
        if GUARD:  # e.g. an editable install of the project in site-packages
            places = [spec.origin or "", *(spec.submodule_search_locations or [])]
            if any(os.path.realpath(p).startswith(GUARD + os.sep) for p in places if os.path.exists(p)):
                return None
        return importlib.import_module(name)
    except BaseException:
        return None


def parse(head, last):
    indent = last[: len(last) - len(last.lstrip())]
    lines = head.split("\n")
    for _ in range(20):
        try:
            return ast.parse("\n".join(lines + [indent + "pass"]))
        except SyntaxError:
            if not lines:
                break
            lines.pop()
    return ast.Module(body=[], type_ignores=[])


def raw_dict(obj):
    try:
        return object.__getattribute__(obj, "__dict__")
    except BaseException:
        return {}


def members(obj):
    if inspect.ismodule(obj):
        return dict(raw_dict(obj))
    inst = isinstance(obj, Inst)
    cls = obj.cls if inst else obj if isinstance(obj, type) else type(obj)
    out = {}
    for k in reversed(type.__dict__["__mro__"].__get__(cls)):
        out.update(k.__dict__)
    if not inst and not isinstance(obj, type):
        out.update(raw_dict(obj))
    return out


def step(obj, name):
    """`obj.name` without running anything; None when that cannot be done."""
    v = members(obj).get(name)
    if v is None and inspect.ismodule(obj):
        return load(obj.__name__ + "." + name)
    if isinstance(v, (staticmethod, classmethod)):
        return v.__func__
    if isinstance(v, property):
        return None
    manager = raw_dict(v).get("manager") if type(v).__name__ == "ManagerDescriptor" else None
    return Inst(type(manager)) if manager is not None else v


def infer(node, env, depth=0):
    if depth > 8:
        return None
    if isinstance(node, ast.Constant):
        return Inst(type(node.value))
    for kinds, cls in (((ast.List, ast.ListComp), list), ((ast.Dict, ast.DictComp), dict), ((ast.Set, ast.SetComp), set), ((ast.Tuple,), tuple), ((ast.JoinedStr,), str)):
        if isinstance(node, kinds):
            return Inst(cls)
    if isinstance(node, ast.Name):
        return env.get(node.id, builtins.__dict__.get(node.id))
    if isinstance(node, ast.Attribute):
        base = infer(node.value, env, depth + 1)
        return None if base is None else step(base, node.attr)
    if isinstance(node, ast.Call):
        f = infer(node.func, env, depth + 1)
        return Inst(f) if isinstance(f, type) else None
    if isinstance(node, ast.Await):
        return None
    return None


def bind(tree, env):
    nodes = [n for n in ast.walk(tree) if isinstance(n, (ast.Import, ast.ImportFrom, ast.Assign, ast.AnnAssign, ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef, ast.For))]
    for n in sorted(nodes, key=lambda n: n.lineno):
        if isinstance(n, ast.Import):
            for a in n.names:
                m = load(a.name)
                if m is not None:
                    env[a.asname or a.name.split(".")[0]] = m if a.asname else sys.modules.get(a.name.split(".")[0])
        elif isinstance(n, ast.ImportFrom):
            m = load(n.module) if n.module and not n.level else None
            for a in n.names:
                env[a.asname or a.name] = None if m is None else step(m, a.name)
        elif isinstance(n, (ast.Assign, ast.AnnAssign)):
            targets = n.targets if isinstance(n, ast.Assign) else [n.target]
            value = infer(n.value, env) if n.value is not None else None
            for t in targets:
                if isinstance(t, ast.Name):
                    env[t.id] = value
        elif isinstance(n, ast.For):
            for t in ast.walk(n.target):
                if isinstance(t, ast.Name):
                    env.setdefault(t.id, None)
        else:
            env.setdefault(n.name, None)


def item(name, v):
    detail = ""
    if isinstance(v, (staticmethod, classmethod)):
        v = v.__func__
    if inspect.ismodule(v):
        kind = "module"
    elif isinstance(v, type):
        kind = "class"
    elif inspect.isroutine(v) and callable(v):
        kind = "method"
        try:
            detail = str(inspect.signature(v))[:80]
        except BaseException:
            pass
    else:
        kind = "property"
        if isinstance(v, (int, float, str, bool)):
            kind, detail = "const", type(v).__name__
    return {"label": name, "kind": kind, "detail": detail}


def complete():
    sys.stdout = sys.stderr = io.StringIO()  # imports may print
    cwd = REQ.get("cwd") or os.getcwd()
    os.chdir(cwd)
    env = {}
    if REQ.get("project"):
        sys.path[0:0] = [cwd, os.path.join(cwd, "src")]
        try:
            boot(env)
        except BaseException:
            pass
    head, _, last = REQ.get("code", "").rpartition("\n")
    found, prefix = {}, ""
    importing = re.match(r"\s*(?:from\s+([\w.]+)\s+import\s+(?:[\w\s,]*,\s*)?|(?:import|from)\s+)(\w*)$", last)
    seg = r"(?:\.[A-Za-z_]\w*|\([^()]*\))"
    recv = re.search(r"((?:\"[^\"]*\"|'[^']*'|\[[^\[\]]*\]|\{[^{}]*\}|[A-Za-z_]\w*)" + seg + r"*)\.(\w*)$", last)
    if importing:
        prefix = importing.group(2)
        if importing.group(1):
            m = load(importing.group(1))
            found = {} if m is None else members(m)
        else:
            local = [n.split(".")[0] for n in os.listdir(cwd) if n.endswith(".py") or os.path.isfile(os.path.join(cwd, n, "__init__.py"))] if REQ.get("project") else []
            found = {n: sys for n in [*getattr(sys, "stdlib_module_names", ()), *local]}
    else:
        bind(parse(head, last), env)
        if recv:
            prefix = recv.group(2)
            try:
                obj = infer(ast.parse(recv.group(1), mode="eval").body, env)
            except SyntaxError:
                obj = None
            found = {} if obj is None else members(obj)
        else:
            prefix = re.search(r"\w*$", last).group()
            found = {**builtins.__dict__, **{k: None for k in keyword.kwlist}, **env}
    names = sorted(
        (n for n in found if isinstance(n, str) and n.lower().startswith(prefix.lower()) and (prefix.startswith("_") or not n.startswith("_"))),
        key=lambda n: (not n.startswith(prefix), n.lower()),
    )[:200]
    items = []
    for n in names:
        try:
            items.append({"label": n, "kind": "keyword", "detail": ""} if keyword.iskeyword(n) else item(n, found[n]))
        except BaseException:
            items.append({"label": n, "kind": "property", "detail": ""})
    emit("completions", items=items, prefix=prefix)
    emit("end", ms=round((time.time() - START) * 1000, 2), memory_peak=0, queries=0, ok=True)
    OUT.flush()
    os._exit(0)


complete()
