"""fast-anything harness for Python (fa_core::protocol::HarnessRequest / HarnessReply).

A long-lived process started inside a source tree. It reads one JSON request per line on stdin and answers
each with one JSON line on stdout. The channel is a private copy of the real stdout: file descriptor 1 is
pointed at stderr before anything else runs, so whatever the program prints cannot corrupt the protocol.
Standard library only.

The code runs in a pinned world (fast_pin.py: the same clock and "random" numbers on every run) and in a
closed room (fast_hooks.py, fast_outside.py: the database, the network, processes and file writes outside
the temp folder are refused unless the case recorded an answer). Each reply says what was refused.

Two processes: the one the referee starts only reads requests and watches the clock; the code under test
runs in a second one (``--worker``) that it starts, restarts after a timeout or a crash, and loads again
(same handles). A call that is stuck inside C code (``sum(range(10**9))``, a runaway regular expression)
holds the interpreter lock, so no thread of the same process could ever answer for it: the watcher can.

The program's own prints go to the harness's stderr: whoever starts the harness must read it or send it to
a file, or a program that prints a lot will fill the pipe and block.
"""

import io
import os
import sys

_IS_WORKER = "--worker" in sys.argv[1:]

# -- the channel: do this before anything can print --------------------------------------------------
_OUT = io.open(os.dup(1), "wb")
_IN = io.open(os.dup(0), "rb")
os.dup2(2, 1)
_null = os.open(os.devnull, os.O_RDONLY)
os.dup2(_null, 0)
os.close(_null)
sys.stdin = io.open(os.devnull, "r")
for _stream in (sys.stdout, sys.stderr):
    try:
        _stream.reconfigure(errors="backslashreplace")
    except Exception:
        pass
sys.dont_write_bytecode = True

import json  # noqa: E402
import threading  # noqa: E402
import time  # noqa: E402

import fast_pin  # noqa: E402

PROTOCOL_VERSION = 1
# The harness measures itself with the real clock, whatever the pin does to the program's.
perf = fast_pin.REAL.perf_counter

if _IS_WORKER:
    import gc  # noqa: E402
    import importlib  # noqa: E402
    import importlib.util  # noqa: E402
    import inspect  # noqa: E402

    import fast_hooks  # noqa: E402
    import fast_outside  # noqa: E402
    import fast_wire  # noqa: E402

_handles = {}
_loaded = {}
_roots = []


class _Stop(BaseException):
    """Raised inside a call that ran out of time."""


def _send(reply):
    data = json.dumps(reply, ensure_ascii=True, allow_nan=False, separators=(",", ":")) + "\n"
    _OUT.write(data.encode("ascii"))
    _OUT.flush()


def _fail(message):
    return {"ok": False, "error": message}


# -- finding code ------------------------------------------------------------------------------------


def _setup_paths():
    """Put the tree's source roots first on sys.path (they win over an installed copy)."""
    cwd = os.getcwd()
    given = [p for p in os.environ.get("FAST_HARNESS_ROOTS", "").split(os.pathsep) if p]
    roots = []
    for p in given or ["."]:
        path = os.path.normpath(os.path.join(cwd, p))
        if path not in roots:
            roots.append(path)
    _roots[:] = roots
    keep = [p for p in sys.path if os.path.normcase(os.path.abspath(p or ".")) not in {os.path.normcase(r) for r in roots}]
    sys.path[:] = roots + keep


def _module_name(file):
    """The dotted name that imports ``file`` (relative to the tree) from one of the source roots."""
    full = os.path.normpath(os.path.join(os.getcwd(), file))
    best = None
    for root in _roots:
        rel = os.path.relpath(full, root)
        if rel.startswith(".."):
            continue
        if best is None or len(rel) < len(best):
            best = rel
    if best is None:
        return None
    parts = best.replace("\\", "/").split("/")
    if not parts[-1].endswith(".py"):
        return None
    parts[-1] = parts[-1][:-3]
    if parts[-1] == "__init__":
        parts.pop()
    if not parts or not all(p.isidentifier() for p in parts):
        return None
    return ".".join(parts)


def _same_file(a, b):
    try:
        return os.path.normcase(os.path.realpath(a)) == os.path.normcase(os.path.realpath(b))
    except Exception:
        return False


def _import_file(file):
    full = os.path.normpath(os.path.join(os.getcwd(), file))
    cached = _loaded.get(full)
    if cached is not None:
        return cached
    name = _module_name(file)
    if name is not None:
        module = importlib.import_module(name)
        where = getattr(module, "__file__", None)
        if where and not _same_file(where, full):
            raise ImportError(
                "%s was imported from %s instead of %s: an installed copy hides the code in this tree" % (name, where, full)
            )
    else:
        name = "_fa_file_%08x" % (abs(hash(full)) & 0xFFFFFFFF)
        spec = importlib.util.spec_from_file_location(name, full)
        if spec is None or spec.loader is None:
            raise ImportError("cannot load " + file)
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    _loaded[full] = module
    return module


class _Handle:
    def __init__(self, kind, fn, name):
        self.kind = kind
        self.fn = fn
        self.name = name


def _resolve(module, name):
    parts = name.split(".")
    owner = module
    for p in parts[:-1]:
        owner = getattr(owner, p)
    last = parts[-1]
    if isinstance(owner, type):
        raw = inspect.getattr_static(owner, last)
        if isinstance(raw, staticmethod):
            return _Handle("static", getattr(owner, last), name)
        if isinstance(raw, classmethod):
            return _Handle("class", getattr(owner, last), name)
        if isinstance(raw, property):
            return _Handle("method", raw.fget, name)
        return _Handle("method", raw, name)
    return _Handle("function", getattr(owner, last), name)


def _op_hello(req):
    if int(req.get("version", 0)) > PROTOCOL_VERSION:
        return _fail("this harness speaks protocol %d, the request uses %s" % (PROTOCOL_VERSION, req.get("version")))
    pin = req.get("pin")
    if isinstance(pin, dict):
        fast_pin.install(pin.get("clock_ms"), pin.get("seed"))
    elif not fast_pin.is_installed():
        fast_pin.install()  # no pin: the default one; a later hello without a pin leaves the pin as it is
    fast_pin.warm_tempdir()
    fast_pin.begin_call()
    return {"ok": True, "language": "python", "runtime": sys.version.split()[0]}


def _op_load(req):
    target = req.get("target") or {}
    file, name = target.get("file", ""), target.get("name", "")
    if "<locals>" in name or "<lambda>" in name:
        return _fail("%s is defined inside another function and cannot be loaded by name" % name)
    if not os.path.isfile(os.path.join(os.getcwd(), file)):
        return _fail("file %s does not exist in this tree" % file)
    fast_pin.begin_call()  # code that runs as the module is imported sees the world at the start of the pin
    try:
        module = _import_file(file)
    except BaseException as e:
        return _fail("cannot import %s: %s: %s" % (file, type(e).__name__, e))
    try:
        handle = _resolve(module, name)
    except (AttributeError, KeyError) as e:
        return _fail("%s has no %s (%s)" % (file, name, e))
    number = len(_handles) + 1
    _handles[number] = handle
    return {"ok": True, "handle": number}


# -- running calls -----------------------------------------------------------------------------------


def _placeless(text):
    """The text without the place of this copy: the original and the candidate live in different folders."""
    root = os.getcwd()
    for form in (json.dumps(root)[1:-1], root, root.replace("\\", "/")):
        text = text.replace(form, "<project>")
    return text


def _exception_info(e):
    t = type(e)
    name = t.__qualname__ if t.__module__ == "builtins" else t.__module__ + "." + t.__qualname__
    try:
        message = str(e)
    except Exception:
        message = "<unprintable %s>" % t.__name__
    info = {"type": name, "message": _placeless(message)}
    detail = {}
    try:
        # One text argument is the message itself.
        if not (len(e.args) == 1 and isinstance(e.args[0], str)):
            detail["args"] = list(e.args)
        fields = {k: v for k, v in vars(e).items() if not k.startswith("__")}
        if fields:
            detail["fields"] = fields
        if e.__cause__ is not None:
            detail["cause"] = type(e.__cause__).__qualname__
        if isinstance(e, OSError):
            detail["errno"] = e.errno
        if detail:
            (written,), _ = fast_wire.encode_many([detail])
            info["detail"] = json.loads(_placeless(json.dumps(written)))
    except Exception:
        info.pop("detail", None)  # it cannot be written down: the type and the message still count
    return info


# The containers the last calls returned. They are kept alive so an address is never read as another object's.
_answered = []
_ANSWERED_KEPT = 16
_CHANGEABLE = (list, dict, set, bytearray)


def _given(args):
    """The lists, dicts and sets of a call's arguments, and those directly inside them, by identity."""
    given = {}
    for i, arg in enumerate(args, 1):
        if type(arg) in _CHANGEABLE:
            given.setdefault(id(arg), (arg, "argument %d" % i))
        items = arg if type(arg) in (list, tuple) else arg.values() if type(arg) is dict else ()
        for v in list(items)[:4096]:
            if type(v) in _CHANGEABLE:
                given.setdefault(id(v), (v, "part of argument %d" % i))
    return given


def _reused(result, own):
    """Places in a result that hold a container an earlier call already returned, and those that hold an argument.

    Changing one changes the other.
    """
    traits = []
    places, mine = [], []
    earlier = {id(v) for call in _answered for v in call}
    queue, seen, at = [(result, "$")], set(), 0
    while at < len(queue) and at < 64:
        value, where = queue[at]
        at += 1
        if type(value) not in (list, dict, set, bytearray, tuple) or id(value) in seen:
            continue
        seen.add(id(value))
        if id(value) in own:
            traits.append("%s at %s" % (own[id(value)][1], where))
        elif type(value) is not tuple:
            if id(value) in earlier:
                places.append(where)
            mine.append(value)
        if type(value) in (list, tuple):
            queue.extend((v, "%s[%d]" % (where, i)) for i, v in enumerate(value[:8]))
        elif type(value) is dict:
            queue.extend((v, "%s.%s" % (where, k)) for k, v in list(value.items())[:16])
    _answered.append(mine)
    del _answered[:-_ANSWERED_KEPT]
    return places, traits


def _reuse_containers(handle, shared_args, args):
    """Hands the call the containers the previous call got, holding this call's values.

    A caller may fill the same list again and ask once more, so an answer remembered by the identity
    of an argument is wrong here.
    """
    # Arguments are encoded before kwargs and the receiver, so a shared argument carries the tag.
    # Never refill it or save it for the next call: two slots could overwrite the same container.
    if shared_args:
        handle.last_args = None
        return
    last, handle.last_args = getattr(handle, "last_args", None), args
    if last is None:
        return
    for i, (old, now) in enumerate(zip(last, args)):
        if type(old) is not type(now):
            continue
        if type(old) is list:
            old[:] = now
        elif type(old) in (dict, set):
            old.clear()
            old.update(now)
        else:
            continue
        args[i] = old


def _decode_case(case):
    decoder = fast_wire.Decoder()
    args = decoder.dec(case.get("args") or [])
    # Snapshot before kwargs and the receiver, which may have their own internal aliases.
    shared_args = bool(decoder.refs)
    return args, decoder.dec(case.get("kwargs") or {}), decoder.dec(case.get("this")), shared_args


def _encode_inputs(args, kwargs, this, with_this):
    enc = fast_wire.Encoder()
    return enc.encode_many([list(args), dict(kwargs), this if with_this else None])


def _invoke(handle, args, kwargs, this):
    if handle.kind == "method":
        return handle.fn(this, *args, **kwargs)
    return handle.fn(*args, **kwargs)


async def _await(awaitable):
    return await awaitable


async def _await_timed(awaitable):
    t0 = perf()
    value = await awaitable
    return value, perf() - t0


def _run_awaitable(awaitable):
    """Run a coroutine to the end. Returns (value, seconds spent inside it): loop set-up is not counted."""
    import asyncio

    return asyncio.run(_await_timed(awaitable))


def _call_once(handle, case, mode):
    """Run one call on fresh inputs. Returns the reply fields for it."""
    args, kwargs, this, shared_args = _decode_case(case)
    with_this = handle.kind == "method"
    if with_this and case.get("this") is None:
        return _fail("%s is a method but the case has no receiver" % handle.name)
    args = list(args)
    _reuse_containers(handle, shared_args, args)
    given = _given(args)
    traits = []
    room = _room(case, mode)
    before = [fast_wire.dumps(part) for part in _encode_inputs(args, kwargs, this, with_this)]
    raised = None
    result = None
    waited = None
    spent = 0.0
    fast_pin.begin_call(case.get("pin"))
    fast_hooks.world = room
    t0 = perf()
    try:
        result = _invoke(handle, args, kwargs, this)
        if inspect.isawaitable(result):
            t1 = perf()
            waited = "coroutine" if inspect.iscoroutine(result) else "awaitable"
            result, spent = _run_awaitable(result)
            t0 += perf() - t1 - spent
    except BaseException as e:
        raised = e
    dur = perf() - t0
    fast_hooks.world = None
    reply = {"ok": True, "dur_s": dur}
    if raised is not None:
        reply["raised"] = _exception_info(raised)
    else:
        (reply["result"],), _ = fast_wire.encode_many([result])
        places, traits = _reused(result, given)
        if places:
            reply["reused"] = places
    if waited:
        traits.insert(0, waited)
    if traits:
        reply["traits"] = traits
    after = _encode_inputs(args, kwargs, this, with_this)
    if fast_wire.dumps(after[0]) != before[0]:
        reply["args_after"] = after[0]
    if fast_wire.dumps(after[1]) != before[1]:
        reply["kwargs_after"] = after[1]
    if with_this and fast_wire.dumps(after[2]) != before[2]:
        reply["this_after"] = after[2]
    _report_room(reply, room, mode)
    return reply


def _room(case, mode):
    """The closed room of one call: it answers what the case recorded (in mode stubbed) and refuses the rest."""
    return fast_hooks.World(mode == "stubbed", case.get("effects") or [])


def _report_room(reply, room, mode):
    """What the room says about the call: was anything refused, and which recorded answers nobody asked for."""
    reply["effects_ok"] = room.ok
    if room.refused:
        reply["refused"] = list(room.refused)
    if mode == "stubbed":
        unused = room.unused()
        if unused:
            reply["effects_unused"] = unused


def _bench(handle, case, mode, min_time_s, max_iters):
    gc.collect()
    with_this = handle.kind == "method"
    if with_this and case.get("this") is None:
        return _fail("%s is a method but the case has no receiver" % handle.name)
    iters, total, first_raised = 0, 0.0, None
    rooms = []  # the room of the first run, and every refusal of the later ones
    reusable = None
    inputs = None
    loop = None
    wall0 = perf()
    limit = max(min_time_s * 10.0, 5.0)
    try:
        while True:
            if inputs is None or not reusable:
                inputs = _decode_case(case)
            args, kwargs, this, _ = inputs
            before = fast_wire.dumps(_encode_inputs(args, kwargs, this, with_this)) if reusable is None else None
            room = _room(case, mode)
            raised = None
            fast_pin.begin_call(case.get("pin"))  # every run starts at the beginning of the pin, outside the timer
            fast_hooks.world = room
            t0 = perf()
            try:
                result = _invoke(handle, args, kwargs, this)
                if inspect.isawaitable(result):
                    if loop is None:
                        import asyncio

                        loop = asyncio.new_event_loop()
                    result = loop.run_until_complete(_await(result))
            except BaseException as e:
                raised = e
            dt = perf() - t0
            fast_hooks.world = None
            total += dt
            iters += 1
            if raised is not None and first_raised is None:
                first_raised = raised
            if not rooms or not room.ok:
                rooms.append(room)
            if reusable is None:
                after = fast_wire.dumps(_encode_inputs(args, kwargs, this, with_this))
                reusable = before == after
            if total >= min_time_s or iters >= max_iters or perf() - wall0 > limit:
                break
    finally:
        fast_hooks.world = None
        if loop is not None:
            try:
                loop.close()
            except Exception:
                pass
    reply = {"ok": True, "iters": iters, "total_s": total}
    if first_raised is not None:
        reply["raised"] = _exception_info(first_raised)
    summary = fast_hooks.World(mode == "stubbed", [])
    for room in rooms:
        summary.refusals += room.refusals
        for line in room.refused:
            if line not in summary.refused and len(summary.refused) < 5:
                summary.refused.append(line)
    reply["effects_ok"] = summary.ok
    if summary.refused:
        reply["refused"] = summary.refused
    if mode == "stubbed" and rooms:
        unused = rooms[0].unused()
        if unused:
            reply["effects_unused"] = unused
    return reply


def _kill(thread):
    try:
        import ctypes

        ctypes.pythonapi.PyThreadState_SetAsyncExc(ctypes.c_ulong(thread.ident), ctypes.py_object(_Stop))
    except Exception:
        pass


def _in_worker(fn, timeout):
    """Run ``fn`` on a worker thread. Returns (finished, value or exception)."""
    box = {}

    def target():
        try:
            box["value"] = fn()
        except BaseException as e:
            box["error"] = e

    thread = threading.Thread(target=target, name="fast-anything-call", daemon=True)
    thread.start()
    thread.join(timeout if timeout and timeout > 0 else None)
    if thread.is_alive():
        _kill(thread)
        return False, None
    if "error" in box:
        return True, box["error"]
    return True, box["value"]


def _handle_of(req):
    h = _handles.get(req.get("handle"))
    if h is None:
        return None
    return h


def _op_call(req):
    h = _handle_of(req)
    if h is None:
        return _fail("unknown handle %s: load the function first" % req.get("handle"))
    case, mode = req.get("case") or {}, req.get("mode") or "pure"
    try:
        finished, value = _in_worker(lambda: _call_once(h, case, mode), float(req.get("timeout_s") or 0))
    except Exception as e:
        return _fail("%s: %s" % (type(e).__name__, e))
    if not finished:
        return _fail("timeout")
    if isinstance(value, BaseException):
        return _fail("%s: %s" % (type(value).__name__, value))
    return value


def _op_bench(req):
    h = _handle_of(req)
    if h is None:
        return _fail("unknown handle %s: load the function first" % req.get("handle"))
    case, mode = req.get("case") or {}, req.get("mode") or "pure"
    min_time = float(req.get("min_time_s") or 0.0)
    max_iters = max(int(req.get("max_iters") or 1), 1)
    finished, value = _in_worker(lambda: _bench(h, case, mode, min_time, max_iters), None)
    if isinstance(value, BaseException):
        return _fail("%s: %s" % (type(value).__name__, value))
    return value


def _op_bye(req):
    return {"ok": True}


_OPS = {"hello": _op_hello, "load": _op_load, "call": _op_call, "bench": _op_bench, "bye": _op_bye}


def worker_main():
    """The process that runs the code under test: one request per line, one reply per line."""
    try:
        threading.stack_size(64 * 1024 * 1024)
    except (ValueError, RuntimeError):
        pass
    _setup_paths()
    try:
        fast_hooks.set_root(os.getcwd())
        fast_hooks.install_effects()
        import http.client
        import sqlite3

        fast_hooks.patch_sqlite3(sqlite3)
        fast_hooks.patch_http_client(http.client)
        fast_outside.install(closed=True)
    except Exception as e:
        sys.stderr.write("fast-anything harness: replay hooks not installed: %r\n" % (e,))
    while True:
        raw = _IN.readline()
        if not raw:
            break
        line = raw.strip()
        if not line:
            continue
        try:
            req = json.loads(line.decode("utf-8"))
            op = req.get("op")
            handler = _OPS.get(op)
            reply = handler(req) if handler else _fail("unknown request %r" % (op,))
        except Exception as e:
            op = None
            reply = _fail("bad request: %s: %s" % (type(e).__name__, e))
        try:
            _send(reply)
        except Exception as e:
            _send(_fail("the answer could not be written: %s: %s" % (type(e).__name__, e)))
        if op == "bye":
            break
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.flush()
        except Exception:
            pass
    os._exit(0)


# -- the watcher -------------------------------------------------------------------------------------

# Seconds a call may take beyond its own timeout before the watcher stops waiting for the worker.
_SLACK = 0.25
_START_TIMEOUT = 60.0
_LOAD_TIMEOUT = 600.0
_BENCH_GRACE = 5.0


class _Gone(Exception):
    """The worker ended, or did not answer in time."""


class _Worker:
    """The process that runs the code under test, seen from the watcher."""

    def __init__(self):
        import queue
        import subprocess

        self.lines = queue.Queue()
        self.proc = subprocess.Popen(
            [sys.executable, os.path.abspath(__file__), "--worker"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=None,
            close_fds=True,
        )
        threading.Thread(target=self._read, name="fast-anything-reader", daemon=True).start()

    def _read(self):
        try:
            for line in iter(self.proc.stdout.readline, b""):
                self.lines.put(line)
        except Exception:
            pass
        self.lines.put(None)

    def ask(self, line, timeout):
        """Send one request line, return the reply line. Raises _Gone when it ends or is too slow."""
        import queue

        try:
            self.proc.stdin.write(line + b"\n")
            self.proc.stdin.flush()
        except (OSError, ValueError):
            raise _Gone("the Python process that runs the function is not there") from None
        try:
            reply = self.lines.get(timeout=timeout)
        except queue.Empty:
            raise _Gone("timeout") from None
        if reply is None:
            raise _Gone("the Python process that runs the function ended (exit code %s)" % self._code())
        return reply

    def _code(self):
        try:
            return self.proc.wait(5)
        except Exception:
            return "unknown"

    def alive(self):
        return self.proc.poll() is None

    def stop(self):
        try:
            self.proc.kill()
        except Exception:
            pass
        try:
            self.proc.wait(10)
        except Exception:
            pass
        for stream in (self.proc.stdin, self.proc.stdout):
            try:
                stream.close()
            except Exception:
                pass


class _Watcher:
    def __init__(self):
        self.worker = None
        self.pin = None  # the pin of the session (from hello): a new worker is told the same
        self.loads = []  # the load requests that worked, in order: they are sent again after a restart

    def hello_line(self):
        message = {"op": "hello", "version": PROTOCOL_VERSION}
        if self.pin is not None:
            message["pin"] = self.pin
        return json.dumps(message, separators=(",", ":")).encode("utf-8")

    def ensure(self):
        """A worker that is running, has said hello and has the same functions loaded as before."""
        if self.worker is not None and self.worker.alive():
            return
        if self.worker is not None:
            self.worker.stop()
        self.worker = None
        worker = _Worker()
        try:
            worker.ask(self.hello_line(), _START_TIMEOUT)
            for line in self.loads:
                worker.ask(line, _LOAD_TIMEOUT)
        except _Gone as e:
            worker.stop()
            raise _Gone("the Python process that runs the function could not be started again: %s" % e) from None
        self.worker = worker

    def restart(self):
        if self.worker is not None:
            self.worker.stop()
        self.worker = None

    def handle(self, req, line):
        """Answer one request. Returns the reply as a dict, or as the worker's own line (bytes)."""
        op = req.get("op")
        if op == "hello":
            if int(req.get("version", 0)) > PROTOCOL_VERSION:
                return _fail("this harness speaks protocol %d, the request uses %s" % (PROTOCOL_VERSION, req.get("version")))
            pin = req.get("pin")
            if isinstance(pin, dict):
                self.pin = pin
                if self.worker is not None and self.worker.alive():
                    try:
                        self.worker.ask(self.hello_line(), _START_TIMEOUT)
                    except _Gone:
                        self.restart()
            return {"ok": True, "language": "python", "runtime": sys.version.split()[0]}
        if op == "bye":
            return {"ok": True}
        if op == "call":
            limit = float(req.get("timeout_s") or 0)
            wait = limit + _SLACK if limit > 0 else None
        elif op == "bench":
            wait = max(float(req.get("min_time_s") or 0.0) * 10.0, 5.0) + _BENCH_GRACE
        elif op == "load":
            wait = _LOAD_TIMEOUT
        else:
            wait = _START_TIMEOUT
        try:
            self.ensure()
            reply = self.worker.ask(line, wait)
        except _Gone as e:
            self.restart()
            try:
                self.ensure()
            except _Gone:
                pass
            return _fail(str(e))
        if op == "load":
            try:
                if json.loads(reply.decode("utf-8")).get("ok"):
                    self.loads.append(line)
            except Exception:
                pass
        elif op in ("call", "bench"):
            try:
                if json.loads(reply.decode("utf-8")).get("error") == "timeout":
                    # The worker gave up on the call, but the thread that ran it may still be going.
                    self.restart()
                    self.ensure()
            except _Gone:
                pass
            except Exception:
                pass
        return reply

    def close(self):
        if self.worker is not None:
            try:
                self.worker.ask(b'{"op":"bye"}', 5.0)
            except _Gone:
                pass
            self.worker.stop()


def supervisor_main():
    """The process the referee starts: reads requests, hands them to the worker, never runs user code."""
    watcher = _Watcher()
    try:
        while True:
            raw = _IN.readline()
            if not raw:
                break
            line = raw.strip()
            if not line:
                continue
            op = None
            try:
                req = json.loads(line.decode("utf-8"))
                op = req.get("op")
                reply = watcher.handle(req, line)
            except Exception as e:
                reply = _fail("bad request: %s: %s" % (type(e).__name__, e))
            try:
                if isinstance(reply, bytes):
                    _OUT.write(reply if reply.endswith(b"\n") else reply + b"\n")
                    _OUT.flush()
                else:
                    _send(reply)
            except Exception as e:
                try:
                    _send(_fail("the answer could not be written: %s: %s" % (type(e).__name__, e)))
                except Exception:
                    break
            if op == "bye":
                break
    finally:
        watcher.close()
    os._exit(0)


def main():
    if _IS_WORKER:
        worker_main()
    else:
        supervisor_main()


if __name__ == "__main__":
    main()
