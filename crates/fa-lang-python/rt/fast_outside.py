"""fast-anything: the doors of the process (files, processes, the network, mail, database servers).

One set of hooks on those doors serves three jobs, each switched on by a module variable of fast_hooks:
  * ``world`` (the harness): a call is in a closed room. Writing a file outside the temp folder, starting a
    process, connecting a socket, connecting to a database server or a mail server is refused: nothing
    happens, the program gets the error a closed door gives, and the refusal is written down. Reading
    files stays open; a read that the case recorded is answered from the recording;
  * ``wlog`` (the probe, ``writes``): every call that changes the outside world is listed;
  * a recorder (the probe, capture): files that the program reads are recorded with their content.

Standard library only. The hooks do nothing while none of the three is on.
"""

import builtins
import errno
import io
import os
import sys
import threading
import weakref

import fast_hooks as hooks
import fast_pin
import fast_wire

passthrough = hooks.passthrough
perf = fast_pin.REAL.perf_counter
_NO_KWARGS = {}
tls = hooks.tls

_real_open = io.open
_MAX_CONTENT = 64 * 1024  # a file this small is kept whole in the recording
_MAX_HASHED = 64 * 1024 * 1024
_BIG_FILE = 16 * 1024 * 1024  # above this the list of writes says "this big", not what is in it
_installed = {}


# ----------------------------------------------------------------------------------- the write list


class WriteLog:
    """The outside writes of the run, in call order (the probe's ``writes``)."""

    def __init__(self, limit):
        self.limit = limit
        self.items = []
        self.dropped = 0
        self.pending = []  # [weakref to a file open for writing, absolute path, key]
        self.lock = threading.RLock()

    def add(self, kind, key, digest):
        """List one write (a file closed earlier comes first)."""
        with self.lock:
            self.settle()
            self._append(kind, key, digest)

    def _append(self, kind, key, digest):
        if len(self.items) >= self.limit:
            self.dropped += 1
        else:
            self.items.append({"kind": kind, "key": key, "digest": digest})

    def track(self, f, path, key):
        """A file was opened for writing: it is listed once it is closed."""
        entry = [None, path, key]
        try:
            entry[0] = weakref.ref(f, lambda _ref, entry=entry: self._gone(entry))
        except TypeError:
            return
        with self.lock:
            self.pending.append(entry)

    def _gone(self, entry):
        """The file object was freed (and so closed) without anybody polling."""
        with self.lock:
            if entry in self.pending:
                self.pending.remove(entry)
                self._append("file-write", entry[2], content_digest(entry[1]))

    def settle(self, final=False):
        """List the tracked files that have been closed since (and at the end, those still open)."""
        with self.lock:
            for entry in list(self.pending):
                f = entry[0]()
                if f is None:
                    continue
                try:
                    closed = f.closed
                    if final and not closed:
                        try:
                            f.flush()
                        except Exception:
                            pass
                        closed = True
                except Exception:
                    closed = True
                if closed:
                    self.pending.remove(entry)
                    self._append("file-write", entry[2], content_digest(entry[1]))

    def snapshot(self, final=True):
        """(the writes, how many did not fit), after settling the files that were closed. At the end of the
        run (``final``) a file that is still open counts as written too."""
        with self.lock:
            self.settle(final=final)
            return list(self.items), self.dropped

    def reset(self):
        """A forked child starts with an empty list (and a lock of its own)."""
        self.lock = threading.RLock()
        self.items = []
        self.dropped = 0
        self.pending = []


def content_digest(path):
    """The digest a file's content has in the write list (the size alone when it is very big)."""
    try:
        size = os.path.getsize(path)
        if size > _BIG_FILE:
            return fast_wire.digest({"size": size})
        with _real_open(path, "rb") as fh:
            return fast_wire.digest(fh.read())
    except OSError:
        return fast_wire.digest({"size": None})


def tree_digest(path):
    """The digest of a folder: every file in it by relative name and content."""
    rows = []
    try:
        for base, dirs, files in os.walk(path):
            dirs.sort()
            for name in sorted(files):
                full = os.path.join(base, name)
                rows.append([os.path.relpath(full, path).replace("\\", "/"), content_digest(full)])
    except OSError:
        pass
    return fast_wire.digest(rows)


def _listed(path):
    """The key of a file in the write list, or None when it is not listed (temp folder, .fast folder)."""
    if hooks.under_temp(path):
        return None
    key = hooks.path_key(path)
    if key.startswith(".fast/") or "/.fast/" in key:
        return None
    return key


# ----------------------------------------------------------------------------------- shared helpers


def _devnull(path):
    try:
        return os.path.normcase(os.fspath(path)) == os.path.normcase(os.devnull)
    except TypeError:
        return False


def _refuse_write(w, path):
    """The closed room: a write outside the temp folder is refused."""
    if path is None or isinstance(path, int) or _devnull(path) or hooks.under_temp(path):
        return  # (a file that is open already, or a call that is wrong anyway, is not a new door)
    w.refuse("file-write", hooks.path_key(path))
    raise PermissionError(errno.EACCES, "Permission denied", os.fspath(path))


def _logging():
    """The write list, when it should be fed from here (not from inside another hook that feeds it)."""
    log = hooks.wlog
    if log is None or getattr(tls, "wbusy", False):
        return None
    return log


def _wrap(orig, gate, after=None):
    """``orig`` with a gate in front (``gate(a, k)`` may raise to refuse) and, for the write list, a
    function that runs after it succeeded (``after(a, k, result)``). Nested hooks list nothing."""

    def hook(*a, **k):
        w = hooks.world
        log = hooks.wlog
        if w is None and log is None:
            return passthrough(orig, a, k)
        if w is not None:
            gate(w, a, k)
        if log is None or getattr(tls, "wbusy", False):
            return passthrough(orig, a, k)
        log.settle()
        tls.wbusy = True
        try:
            out = passthrough(orig, a, k)
        finally:
            tls.wbusy = False
        if after is not None:
            try:
                after(log, a, k, out)
            except Exception:
                pass
        return out

    hook._fa_outside = True
    try:
        hook.__name__ = getattr(orig, "__name__", "hook")
        hook.__doc__ = getattr(orig, "__doc__", None)
    except (AttributeError, TypeError):
        pass
    return hook


def _arg(a, k, index, name):
    if len(a) > index:
        return a[index]
    return k.get(name)


# ----------------------------------------------------------------------------------- files


def _snapshot(path):
    """(size, digest, the bytes when they are few enough to keep) of a file, read on its own."""
    import hashlib

    digest = hashlib.sha256()
    kept = bytearray()
    size = 0
    with _real_open(path, "rb") as fh:
        while size < _MAX_HASHED:
            chunk = fh.read(1 << 20)
            if not chunk:
                break
            size += len(chunk)
            digest.update(chunk)
            if len(kept) <= _MAX_CONTENT:
                kept.extend(chunk)
    if size >= _MAX_HASHED:
        size = max(size, os.path.getsize(path))
    return size, digest.hexdigest()[:16], (bytes(kept) if size <= _MAX_CONTENT else None)


class _Named(io.BytesIO):
    """A file served from a recording: it has the name of the file it stands for."""

    def __init__(self, raw, name):
        super().__init__(raw)
        self.name = name


def _record_read(rec, file, mode, a, k):
    """The program read a file: record what was in it (the content when it is small)."""
    key = hooks.path_key(file)
    size, digest, raw = _snapshot(file)
    response = {"size": size, "digest": digest}
    if raw is not None:
        try:
            response["text"] = raw.decode("utf-8")
        except UnicodeDecodeError:
            import base64

            response["b64"] = base64.b64encode(raw).decode("ascii")
    encoding = k.get("encoding", a[1] if len(a) > 1 else None)
    # (keys in sorted order: such a dict travels as a plain JSON object)
    rec.add("file-read", key, {"encoding": encoding, "mode": mode}, dict(sorted(response.items())))


def _serve_read(e, file, mode, a, k):
    """A file read answered from the recording, or None when the recording holds no content."""
    response = e.get("response") or {}
    if "text" in response:
        raw = response["text"].encode("utf-8")
    elif "b64" in response:
        import base64

        raw = base64.b64decode(response["b64"])
    else:
        return None
    stream = _Named(raw, os.fspath(file))
    if "b" in mode:
        return stream
    encoding = k.get("encoding", a[1] if len(a) > 1 else None)
    errors = k.get("errors", a[2] if len(a) > 2 else None)
    newline = k.get("newline", a[3] if len(a) > 3 else None)
    return io.TextIOWrapper(stream, encoding=encoding, errors=errors, newline=newline)


# Standard-library modules that open files for somebody else (a traceback's source lines, an import): the
# table of outside calls leaves what they read out.
_SKIP_OPEN = frozenset(
    ["linecache", "tokenize", "importlib", "zipimport", "pkgutil", "site", "traceback", "inspect", "warnings"]
    + ["fast_probe", "fast_hooks", "fast_wire", "fast_harness", "fast_outside", "fast_pin"]
)
_skip_codes = {}


def _skipped(frame):
    """Whether this frame's module is one whose opens are not reported (decided once per code object)."""
    code = frame.f_code
    hit = _skip_codes.get(id(code))
    if hit is None:
        name = str(frame.f_globals.get("__name__", ""))
        hit = _skip_codes[id(code)] = (code, name.split(".", 1)[0] in _SKIP_OPEN)
    return hit[1]


def pathlib_ops():
    # Before 3.11 pathlib caches these functions on a class. 3.9 uses os.open as
    # an opener for io.open, while 3.10 puts io.open itself on the accessor.
    if sys.version_info >= (3, 11):
        return {}
    ops = {name: getattr(os, name) for name in ("mkdir", "unlink", "rmdir", "rename", "replace", "symlink")
           if hasattr(os, name)}
    ops["open"] = io.open if sys.version_info >= (3, 10) else os.open
    if hasattr(os, "link"):
        ops["link" if sys.version_info >= (3, 10) else "link_to"] = os.link
    return ops


def refresh_pathlib(before):
    if not before:
        return
    after = pathlib_ops()

    def patch(module):
        cls = getattr(module, "_NormalAccessor", None)
        if cls is None:
            return
        for name, hook in after.items():
            cached = vars(cls).get(name)
            if isinstance(cached, staticmethod):
                cached = cached.__func__
            # An early import cached the previous function, a late one the hook.
            # Leave unrelated user overrides alone.
            if cached is before[name] or cached is hook:
                setattr(cls, name, staticmethod(hook))

    hooks_after_import("pathlib", patch)


def _install_open():
    orig = builtins.open

    def open_hook(file, mode="r", *a, **k):
        if type(mode) is not str or type(file) is int:
            return passthrough(orig, (file, mode) + a, k)
        cur = hooks.current()
        log = hooks.wlog
        sink = hooks.io_sink
        if cur is None and log is None and sink is None:
            return passthrough(orig, (file, mode) + a, k)
        writing = "w" in mode or "a" in mode or "x" in mode or "+" in mode
        if writing:
            w = hooks.world
            if w is not None:
                _refuse_write(w, file)
            if log is not None:
                log.settle()  # a file closed earlier is listed with what it held, before this one can change it
        elif cur is not None and cur.replay:
            try:
                e = cur.claim("file-read", hooks.path_key(file))
                served = _serve_read(e, file, mode, a, k) if e is not None and not k.get("opener") else None
            except Exception:
                served = None
            if served is not None:
                return served
        timed = sink is not None and not getattr(tls, "busy", False)
        t0 = perf() if timed else 0.0
        f = passthrough(orig, (file, mode) + a, k)
        if timed:
            dt = perf() - t0
            try:
                frame = sys._getframe(1)
                if not _skipped(frame):
                    key = hooks.path_key(file)
                    kind = "file-read" if ("r" in mode and "+" not in mode) else "file-write"
                    sink.hit(kind, key, dt, frame, None, lambda: "open(%r, %r)" % (key, mode))
            except Exception:
                pass
        if writing:
            log = _logging()
            if log is not None:
                try:
                    absolute = os.path.abspath(os.fspath(file))
                    key = None if _devnull(absolute) else _listed(absolute)
                    if key is not None:
                        log.track(f, absolute, key)
                except Exception:
                    pass
        elif cur is not None and not cur.replay:
            keep = hooks.read_filter
            if keep is not None and not cur.busy:
                try:
                    if not hooks.under_temp(file) and os.path.isfile(file) and keep(sys._getframe(1)):
                        _record_read(cur, file, mode, a, k)
                except Exception:
                    pass
        return f

    open_hook._fa_outside = True
    builtins.open = open_hook
    io.open = open_hook


def _install_os():
    wflags = 0
    for name in ("O_WRONLY", "O_RDWR", "O_CREAT", "O_APPEND", "O_TRUNC"):
        wflags |= getattr(os, name, 0)

    def one(arg):
        def gate(w, a, k):
            _refuse_write(w, a[0] if a else k.get(arg))

        return gate

    def two(w, a, k):
        for index, name in ((0, "src"), (1, "dst")):
            _refuse_write(w, _arg(a, k, index, name))

    def dest(w, a, k):
        _refuse_write(w, _arg(a, k, 1, "dst"))

    def removed(arg):
        def after(log, a, k, out):
            key = _listed(a[0] if a else k.get(arg))
            if key is not None:
                log.add("file-write", key, fast_wire.digest("removed"))

        return after

    def renamed(log, a, k, out):
        src, dst = _arg(a, k, 0, "src"), _arg(a, k, 1, "dst")
        key = _listed(src)
        if key is not None:
            log.add("file-write", key, fast_wire.digest("removed"))
        key = _listed(dst)
        if key is not None:
            log.add("file-write", key, content_digest(dst))

    table = {
        "remove": (one("path"), removed("path")),
        "unlink": (one("path"), removed("path")),
        "rename": (two, renamed),
        "replace": (two, renamed),
        "mkdir": (one("path"), None),
        "rmdir": (one("path"), None),
        "truncate": (one("path"), None),
        "symlink": (dest, None),
        "link": (dest, None),
    }
    for name, (gate, after) in table.items():
        orig = getattr(os, name, None)
        if orig is not None and not getattr(orig, "_fa_outside", False):
            setattr(os, name, _wrap(orig, gate, after))

    orig_open = os.open

    def open_gate(w, a, k):
        flags = _arg(a, k, 1, "flags") or 0
        if flags & wflags:
            _refuse_write(w, a[0] if a else k.get("path"))

    if not getattr(orig_open, "_fa_outside", False):
        os.open = _wrap(orig_open, open_gate, None)


def _install_shutil():
    import shutil

    def dest(w, a, k):
        _refuse_write(w, _arg(a, k, 1, "dst"))

    def move_gate(w, a, k):
        _refuse_write(w, _arg(a, k, 0, "src"))
        _refuse_write(w, _arg(a, k, 1, "dst"))

    def rmtree_gate(w, a, k):
        _refuse_write(w, a[0] if a else k.get("path"))

    def final_dst(src, dst):
        dst = os.fspath(dst)
        return os.path.join(dst, os.path.basename(os.fspath(src))) if os.path.isdir(dst) else dst

    def copied(log, a, k, out):
        dst = final_dst(_arg(a, k, 0, "src"), _arg(a, k, 1, "dst"))
        key = _listed(dst)
        if key is not None:
            log.add("file-write", key, content_digest(dst))

    def copied_tree(log, a, k, out):
        dst = _arg(a, k, 1, "dst")
        key = _listed(dst)
        if key is not None:
            log.add("file-write", key, tree_digest(dst))

    def moved(log, a, k, out):
        src, dst = _arg(a, k, 0, "src"), _arg(a, k, 1, "dst")
        key = _listed(src)
        if key is not None:
            log.add("file-write", key, fast_wire.digest("removed"))
        where = out if isinstance(out, (str, os.PathLike)) else final_dst(src, dst)
        key = _listed(where)
        if key is not None:
            log.add("file-write", key, tree_digest(where) if os.path.isdir(where) else content_digest(where))

    def tree_removed(log, a, k, out):
        key = _listed(a[0] if a else k.get("path"))
        if key is not None:
            log.add("file-write", key, fast_wire.digest("removed"))

    for name, gate, after in (
        ("copyfile", dest, copied),
        ("copy", dest, copied),
        ("copy2", dest, copied),
        ("copytree", dest, copied_tree),
        ("move", move_gate, moved),
        ("rmtree", rmtree_gate, tree_removed),
    ):
        orig = getattr(shutil, name, None)
        if orig is not None and not getattr(orig, "_fa_outside", False):
            setattr(shutil, name, _wrap(orig, gate, after))


# ----------------------------------------------------------------------------------- processes


def _program_of(args, executable=None):
    """(the program's file name, the argument list as text) of a command."""
    if isinstance(args, (str, bytes, os.PathLike)):
        text = os.fsdecode(os.fspath(args))
        words = text.strip().split(None, 1)
        program = (words[0] if words else "").strip("\"'")
        argv = [text]
    else:
        argv = [os.fsdecode(os.fspath(x)) if isinstance(x, (bytes, os.PathLike)) else str(x) for x in args]
        program = argv[0] if argv else ""
    if executable is not None:
        program = os.fsdecode(os.fspath(executable))
    return os.path.basename(program.replace("\\", "/")), argv


def _process_gate(w, name):
    w.refuse("subprocess", name)
    raise PermissionError(errno.EACCES, "Permission denied", name)


def _process_hook(orig, describe):
    """A hook for a function that starts a process: ``describe(a, k)`` gives (program name, arguments)."""

    def hook(*a, **k):
        w = hooks.world
        log = hooks.wlog
        if w is None and log is None:
            return passthrough(orig, a, k)
        try:
            name, argv = describe(a, k)
        except Exception:
            name, argv = "?", []
        if w is not None:
            _process_gate(w, name)
        if log is not None and not getattr(tls, "wbusy", False):
            try:
                log.add("subprocess", name, fast_wire.digest(argv))
            except Exception:
                pass
            tls.wbusy = True
            try:
                return passthrough(orig, a, k)
            finally:
                tls.wbusy = False
        return passthrough(orig, a, k)

    hook._fa_outside = True
    try:
        hook.__name__ = getattr(orig, "__name__", "hook")
        hook.__doc__ = getattr(orig, "__doc__", None)
    except (AttributeError, TypeError):
        pass
    return hook


def _install_processes():
    def popen_args(a, k):
        # a[0] is self
        args = a[1] if len(a) > 1 else k.get("args", "")
        executable = a[3] if len(a) > 3 else k.get("executable")
        return _program_of(args, executable)

    def patch_subprocess(module):
        init = module.Popen.__init__
        if not getattr(init, "_fa_outside", False):
            module.Popen.__init__ = _process_hook(init, popen_args)

    hooks_after_import("subprocess", patch_subprocess)

    def command(a, k):
        return _program_of(a[0] if a else k.get("command", ""))

    if not getattr(os.system, "_fa_outside", False):
        os.system = _process_hook(os.system, command)
    for name in ("spawnl", "spawnle", "spawnlp", "spawnlpe"):  # (mode, file, arg0, arg1, ...)
        orig = getattr(os, name, None)
        if orig is not None and not getattr(orig, "_fa_outside", False):
            setattr(os, name, _process_hook(orig, lambda a, k: _program_of(list(a[2:]) or [a[1]], a[1] if len(a) > 1 else None)))
    for name in ("spawnv", "spawnve", "spawnvp", "spawnvpe"):  # (mode, file, args[, env])
        orig = getattr(os, name, None)
        if orig is not None and not getattr(orig, "_fa_outside", False):
            setattr(os, name, _process_hook(orig, lambda a, k: _program_of(a[2], a[1])))
    for name in ("execl", "execle", "execlp", "execlpe"):  # (file, arg0, arg1, ...)
        orig = getattr(os, name, None)
        if orig is not None and not getattr(orig, "_fa_outside", False):
            setattr(os, name, _process_hook(orig, lambda a, k: _program_of(list(a[1:]) or [a[0]], a[0])))
    for name in ("execv", "execve", "execvp", "execvpe", "posix_spawn", "posix_spawnp"):  # (file, args[, env])
        orig = getattr(os, name, None)
        if orig is not None and not getattr(orig, "_fa_outside", False):
            setattr(os, name, _process_hook(orig, lambda a, k: _program_of(a[1], a[0])))


# ----------------------------------------------------------------------------------- closed room only


def hooks_after_import(name, fn):
    """Run ``fn(module)`` now when ``name`` is imported already, else right after it is."""
    fast_pin.after_import(name, lambda: fn(sys.modules[name]))


def _is_local_name(host):
    """Whether a name needs no lookup: ``localhost``, an empty name or an address written out."""
    if not host or host.lower() == "localhost":
        return True
    try:
        import ipaddress

        ipaddress.ip_address(host.split("%", 1)[0])
        return True
    except ValueError:
        return False


def _install_closed():
    """The doors that only the closed room closes: sockets, mail, database servers, forks."""
    import socket

    def socketpair_call(frame):
        # (the fallback that Windows uses connects two sockets of its own; asyncio's wake-up pipe is one)
        name = frame.f_code.co_name if frame is not None else ""
        return name in ("socketpair", "_fallback_socketpair") and frame.f_globals.get("__name__") == "socket"

    def shown(address):
        if isinstance(address, tuple) and address:
            return str(address[0]), (address[1] if len(address) > 1 else None)
        return str(address), None

    def refuse_network(w, address):
        host, port = shown(address)
        w.refuse("network", "%s:%s" % (host, port) if port is not None else host)
        raise ConnectionRefusedError(errno.ECONNREFUSED, "Connection refused")

    cls = socket.socket
    o_connect, o_connect_ex, o_sendto = cls.connect, cls.connect_ex, cls.sendto

    def connect(self, address):
        w = hooks.world
        if w is not None and not socketpair_call(sys._getframe(1)):
            host, port = shown(address)
            if w.stubbed and port is not None and w.has_http_for(host, port):
                return None  # the recorded answer will be given when the request is sent
            refuse_network(w, address)
        return passthrough(o_connect, (self, address), _NO_KWARGS)

    def connect_ex(self, address):
        w = hooks.world
        if w is not None and not socketpair_call(sys._getframe(1)):
            host, port = shown(address)
            if not (w.stubbed and port is not None and w.has_http_for(host, port)):
                w.refuse("network", "%s:%s" % (host, port) if port is not None else host)
                return errno.ECONNREFUSED
            return 0
        return passthrough(o_connect_ex, (self, address), _NO_KWARGS)

    def sendto(self, data, *rest):
        w = hooks.world
        if w is not None and rest:
            refuse_network(w, rest[-1])
        return passthrough(o_sendto, (self, data) + rest, _NO_KWARGS)

    o_create = socket.create_connection

    def create_connection(address, *a, **k):
        w = hooks.world
        if w is not None:
            host, port = shown(address)
            if not (w.stubbed and port is not None and w.has_http_for(host, port)):
                refuse_network(w, address)
            # a server that has a recorded answer: a socket that leads nowhere (the answer is given when the
            # request is sent), not a lookup of its name and not a connection
            near, far = socket.socketpair()
            w.stand_ins.append(far)
            return near
        return passthrough(o_create, (address,) + a, k)

    o_getaddrinfo = socket.getaddrinfo

    def getaddrinfo(host, port, *a, **k):
        w = hooks.world
        if w is not None and isinstance(host, str) and not _is_local_name(host):
            if not (w.stubbed and port is not None and w.has_http_for(host, port)):
                refuse_network(w, (host, port))
            try:
                return [(socket.AF_INET, socket.SOCK_STREAM, 6, "", (host, int(port)))]  # (no lookup)
            except (TypeError, ValueError):
                pass
        return passthrough(o_getaddrinfo, (host, port) + a, k)

    for fn in (connect, connect_ex, sendto, create_connection, getaddrinfo):
        fn._fa_outside = True
    cls.connect, cls.connect_ex, cls.sendto = connect, connect_ex, sendto
    socket.create_connection = create_connection
    socket.getaddrinfo = getaddrinfo

    # processes that are not started through a program name
    o_fork = getattr(os, "fork", None)
    if o_fork is not None:

        def fork():
            w = hooks.world
            if w is not None:
                _process_gate(w, "fork")
            return passthrough(o_fork, (), _NO_KWARGS)

        fork._fa_outside = True
        os.fork = fork
    o_startfile = getattr(os, "startfile", None)
    if o_startfile is not None:
        os.startfile = _process_hook(o_startfile, lambda a, k: _program_of(a[0] if a else k.get("filepath", "")))

    def patch_multiprocessing(module):
        start = module.BaseProcess.start

        def start_hook(self, *a, **k):
            w = hooks.world
            if w is not None:
                _process_gate(w, "multiprocessing")
            return passthrough(start, (self,) + a, k)

        start_hook._fa_outside = True
        module.BaseProcess.start = start_hook

    hooks_after_import("multiprocessing.process", patch_multiprocessing)

    def refuse_driver(label, error=ConnectionRefusedError):
        def refuse():
            w = hooks.world
            if w is not None:
                w.refuse("sql", "CONNECT " + label)
                raise error(errno.ECONNREFUSED, "Connection refused")

        return refuse

    def patch_attr(owner, name, label):
        """Replace ``owner.name`` (a function, or a classmethod of a class) with one that refuses in a closed room."""
        raw = owner.__dict__.get(name) if isinstance(owner, type) else getattr(owner, name, None)
        if raw is None or getattr(getattr(raw, "__func__", raw), "_fa_outside", False):
            return
        refuse = refuse_driver(label)
        inner = raw.__func__ if isinstance(raw, (classmethod, staticmethod)) else raw
        import inspect

        if inspect.iscoroutinefunction(inner):

            async def hook(*a, **k):
                refuse()
                return await inner(*a, **k)

        else:

            def hook(*a, **k):
                refuse()
                return passthrough(inner, a, k)

        hook._fa_outside = True
        new = classmethod(hook) if isinstance(raw, classmethod) else (staticmethod(hook) if isinstance(raw, staticmethod) else hook)
        try:
            setattr(owner, name, new)
        except (TypeError, AttributeError):
            pass

    def drivers(module_name, paths):
        def patch(module):
            for dotted in paths:
                owner = module
                parts = dotted.split(".")
                try:
                    for part in parts[:-1]:
                        owner = getattr(owner, part)
                except AttributeError:
                    continue
                patch_attr(owner, parts[-1], module_name)

        hooks_after_import(module_name, patch)

    drivers("psycopg2", ["connect"])
    drivers("psycopg", ["Connection.connect", "AsyncConnection.connect"])
    drivers("pymysql", ["connections.Connection.__init__"])
    drivers("MySQLdb", ["connections.Connection.__init__"])
    drivers("mysql.connector", ["connect"])
    drivers("pyodbc", ["connect"])
    drivers("pymssql", ["connect"])
    drivers("oracledb", ["connect", "connect_async"])
    drivers("cx_Oracle", ["connect"])

    def patch_smtplib(module):
        connect_orig = module.SMTP.connect

        def smtp_connect(self, host="localhost", *a, **k):
            w = hooks.world
            if w is not None:
                w.refuse("mail", host)
                raise ConnectionRefusedError(errno.ECONNREFUSED, "Connection refused")
            return passthrough(connect_orig, (self, host) + a, k)

        smtp_connect._fa_outside = True
        module.SMTP.connect = smtp_connect

    hooks_after_import("smtplib", patch_smtplib)


def _install_mail_log():
    """Mail the program sends: listed with the server it went to and a digest of what was sent."""

    def patch(module):
        send = module.SMTP.sendmail
        if getattr(send, "_fa_outside", False):
            return

        def sendmail(self, from_addr, to_addrs, msg, *a, **k):
            out = passthrough(send, (self, from_addr, to_addrs, msg) + a, k)
            log = hooks.wlog
            if log is not None:
                try:
                    log.add("other", "MAIL " + str(getattr(self, "_host", "")), _mail_digest(from_addr, to_addrs, msg))
                except Exception:
                    pass
            return out

        sendmail._fa_outside = True
        module.SMTP.sendmail = sendmail

    hooks_after_import("smtplib", patch)


def _mail_digest(from_addr, to_addrs, msg):
    """A digest of the envelope and of the message without its Date and Message-ID headers."""
    if isinstance(msg, (bytes, bytearray)):
        text = bytes(msg).decode("utf-8", "replace")
    else:
        text = str(msg)
    head, sep, body = text.replace("\r\n", "\n").partition("\n\n")
    kept = []
    skipping = False
    for line in head.split("\n"):
        if line[:1] in (" ", "\t"):
            if not skipping:
                kept.append(line)
            continue
        name = line.split(":", 1)[0].strip().lower()
        skipping = name in ("date", "message-id")
        if not skipping:
            kept.append(line)
    if isinstance(to_addrs, (str, bytes)):
        to_addrs = [to_addrs]
    return fast_wire.digest({"from": str(from_addr), "to": [str(x) for x in to_addrs], "message": "\n".join(kept) + sep + body})


# ----------------------------------------------------------------------------------- install


def install(closed=False, write_list=None):
    """Put the hooks on the doors. ``closed``: the harness's closed room; ``write_list``: the probe's
    WriteLog. Files that the program reads are recorded when ``hooks.read_filter`` is set and a call is
    being recorded. Safe to call again; the hooks stay, what they do depends on fast_hooks."""
    if write_list is not None:
        hooks.wlog = write_list
    if not _installed.get("base"):
        _installed["base"] = True
        before = pathlib_ops()
        _install_open()
        _install_os()
        refresh_pathlib(before)
        hooks_after_import("shutil", lambda module: _install_shutil())
        _install_processes()
    if write_list is not None and not _installed.get("mail"):
        _installed["mail"] = True
        _install_mail_log()
    if closed and not _installed.get("closed"):
        _installed["closed"] = True
        _install_closed()
