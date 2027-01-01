"""fast-anything probe for Python (fa_core::protocol::ProbeSpec, ProbeReport, Case).

Started by sitecustomize.py when FAST_PROBE_SPEC is set. Three modes:
  profile  sample every thread's stack, time outside calls (SQL, HTTP, files, subprocesses, sleeps),
           time imports, optionally allocations;
  census   count calls to the target functions and how many different argument sets they see;
  capture  record calls to the target functions as cases (and, at exit, boundary-input cases).

One report per process: probe-<pid>.json (and cases-<pid>.jsonl in capture mode), written atomically
at exit, and rewritten every second or so while the process runs (and on SIGTERM / SIGBREAK), so a process
that is killed still leaves what it had. Standard library only. The probe never raises into the program it
watches and never prints.
"""

import atexit
import builtins
import functools
import io
from itertools import islice
import json
import os
import re
import sys
import threading
import time
import types

import fast_hooks
import fast_outside
import fast_pin
import fast_wire

PROTOCOL_VERSION = 1
MAX_WRITES = 20000  # fa_core::protocol::MAX_WRITES: the most outside writes one process lists

# The real clocks: the probe measures with them even when the pinned world is in place (boundary inputs).
perf = fast_pin.REAL.perf_counter
_sleep = fast_pin.REAL.sleep
_process_time = fast_pin.REAL.process_time
_thread_time = getattr(time, "thread_time", None)
_real_time = fast_pin.REAL.time
_NO_KWARGS = {}
_Lock = threading.Lock
_realpath = os.path.realpath
_current_frames = sys._current_frames
_getframe = sys._getframe
_orig_open = io.open
_orig_exit = os._exit
_PROBE_NAME = "(probe)"
_PROBE_FILE = "<fast-anything>"
_os_replace = os.replace
_normcase = os.path.normcase
_dirname = os.path.dirname
_basename = os.path.basename

PROBE = None
_OWN_DIR = _normcase(_dirname(os.path.abspath(__file__)))
# The folders the probe's own files are loaded from, in the spellings code objects may carry.
_OWN_DIRS = {_OWN_DIR, _normcase(_dirname(__file__))}
_PASSTHROUGH_CODE = fast_hooks.passthrough.__code__
# The standard library folder: only code there is a runtime wait (a project file named queue.py is not).
_STDLIB_DIR = _normcase(_dirname(threading.__file__)) + os.sep
SWITCH_INTERVAL = 0.0005
FLUSH_EVERY = 1.0
FLUSH_DEBOUNCE = 0.2
STOP_EVERY = 0.1  # how often the stop file is looked for, in seconds

_DEF = re.compile(rb"(?:async[ \t]+def|def|class)[ \t]+([A-Za-z_][A-Za-z0-9_]*)[ \t]*[(\[:]")
_FOLDED = frozenset(["<listcomp>", "<dictcomp>", "<setcomp>", "<genexpr>"])
_MAX_CODES = 300000
_MAX_STACKS_KEPT = 200000
_DISTINCT_CAP = 10000
# Distinct inputs beyond that, for all the functions of a census together: about 70 bytes each.
_DISTINCT_SPARE = 400000
# Calls after which a function that is given objects must have shown that some of them come back, and the
# values read by then: small objects get more calls to show it.
_FP_TRIALS = {200: 10_000, 1000: 10_000, 2000: 1}
_MAX_IO_GROUPS = 5000
_IO_DISTINCT_OVERFLOW = object()

_IDLE = frozenset(
    [
        ("threading.py", "wait"),
        ("threading.py", "_wait_for_tstate_lock"),
        ("threading.py", "join"),
        ("queue.py", "get"),
        ("selectors.py", "select"),
        ("selectors.py", "_select"),
        ("thread.py", "_worker"),
        ("process.py", "_worker"),
        ("windows_events.py", "_poll"),
        ("connection.py", "wait"),
    ]
)


# --------------------------------------------------------------------------------------- paths


def _glob_regexes(glob):
    g = glob.replace("\\", "/")
    if g.startswith("./"):
        g = g[2:]
    out = []
    i = 0
    while i < len(g):
        if g.startswith("**/", i):
            out.append("(?:.*/)?")
            i += 3
        elif g.startswith("**", i):
            out.append(".*")
            i += 2
        elif g[i] == "*":
            out.append("[^/]*")
            i += 1
        elif g[i] == "?":
            out.append("[^/]")
            i += 1
        else:
            out.append(re.escape(g[i]))
            i += 1
    body = "".join(out)
    return [re.compile("^" + body + "$"), re.compile("^" + body.rstrip("/") + "/.*$")]


class Classifier:
    """Tells project code from library code and gives files the form the reports use."""

    def __init__(self, root, excludes):
        self.root = _realpath(root) if root else ""
        self.root_cmp = os.path.normcase(self.root)
        self.rx = []
        for g in excludes or []:
            try:
                self.rx.extend(_glob_regexes(g))
            except re.error:
                pass
        self.cache = {}
        self._venv = {}
        self.dists = None
        self.named = {}  # top-level package -> its distribution, for those found without ``dists``

    def info(self, filename):
        """(is project code, file as reported, top-level package name for library code or None)."""
        r = self.cache.get(filename)
        if r is None:
            r = self.cache[filename] = self._classify(filename)
        return r

    def _classify(self, filename):
        if not filename or filename[0] == "<" or filename.startswith("frozen "):
            return (False, filename or "<unknown>", None)
        try:
            real = _realpath(filename)
        except Exception:
            real = filename
        cmp = os.path.normcase(real)
        if self.root and (cmp == self.root_cmp or cmp.startswith(self.root_cmp + os.sep)):
            rel = real[len(self.root) :].lstrip("\\/").replace("\\", "/")
            if not self._excluded(rel) and not self._in_venv(real):
                return (True, rel, None)
        return (False, real.replace("\\", "/"), self._package(real))

    def _excluded(self, rel):
        for rx in self.rx:
            if rx.match(rel):
                return True
        return False

    def _in_venv(self, real):
        d = os.path.dirname(real)
        low = len(self.root)
        while len(d) > low:
            flag = self._venv.get(d)
            if flag is None:
                base = os.path.basename(d)
                flag = base in ("site-packages", "dist-packages", "__pypackages__") or os.path.isfile(
                    os.path.join(d, "pyvenv.cfg")
                )
                self._venv[d] = flag
            if flag:
                return True
            parent = os.path.dirname(d)
            if parent == d:
                break
            d = parent
        return False

    def _package(self, real):
        parts = real.replace("\\", "/").split("/")
        for marker in ("site-packages", "dist-packages"):
            if marker in parts:
                i = parts.index(marker)
                if i + 1 < len(parts):
                    top = parts[i + 1]
                    if top.endswith(".py"):
                        top = top[:-3]
                    return top
        return None

    def dist_name(self, top):
        """The installed distribution that provides the top-level package ``top`` (or ``top``)."""
        if top is None:
            return None
        if top in self.named:
            return self.named[top]
        if self.dists is None:
            try:
                from importlib.metadata import distribution, packages_distributions

                # Most packages carry the name of their distribution. That is one folder to read, not
                # the file list of everything installed.
                try:
                    dist = distribution(top)
                    listed = "\n" + (dist.read_text("RECORD") or "").replace("\\", "/")
                    if "\n%s/" % top in listed or "\n%s.py," % top in listed:
                        return self.named.setdefault(top, dist.metadata["Name"] or top)
                except Exception:
                    pass
                self.dists = packages_distributions()
            except Exception:
                self.dists = {}
        found = self.dists.get(top)
        return found[0] if found else top


# ------------------------------------------------------------------------------------ functions


class Funcs:
    """Gives every code object a stable small number and the name the reports use.

    The sampler only calls ``slot``: a dictionary lookup, no file or syscall (every syscall would hand the
    GIL back and cost the sampler another wait). The names, lines and packages are worked out later by
    ``resolve``, from the hooks on the program's own threads, from the flusher and at exit."""

    def __init__(self, classifier):
        self.cls = classifier
        # id(code) -> slot. Negative: code that is never reported. -1 is a comprehension (or too many codes),
        # -2 is the probe's own code, -3 is ``fast_hooks.passthrough``: a sample whose innermost frames are
        # the probe's own is the probe's time, unless one of them is ``passthrough`` (the program's time).
        # -4 is bookkeeping, including any library calls the probe makes to attribute an import or I/O.
        self.by_code = {}
        # Slot 0 is the probe itself: the one pseudo function every sample of its own work goes to.
        self.refs = [Funcs.__init__.__code__]  # slot -> code object, kept alive so ids are not reused
        self.skipped = []  # code that is never reported, kept alive for the same reason
        self.items = [{"file": _PROBE_FILE, "line": 0, "name": _PROBE_NAME, "project": False, "package": None}]
        self.self_t = [0.0]
        self.total_t = [0.0]
        self.at = {}  # (slot, instruction) -> seconds
        self.ast_maps = {}
        self.texts = {}  # file -> its lines, as bytes
        self.ranges = {}
        self.new_lock = _Lock()  # held for a few instructions only
        self.resolve_lock = threading.RLock()  # held while files are read

    # -- the sampler's side: no I/O ------------------------------------------------------------

    def slot(self, code):
        i = self.by_code.get(id(code))
        if i is None:
            i = self._new_slot(code)
        return i

    def _new_slot(self, code):
        with self.new_lock:
            i = self.by_code.get(id(code))
            if i is not None:
                return i
            if len(self.refs) > _MAX_CODES:
                return -1
            fn = code.co_filename
            if _normcase(_dirname(fn)) in _OWN_DIRS:
                own = -3 if code is _PASSTHROUGH_CODE else -2
                if code is IoTable.hit.__code__ or code is ImportWatch._record.__code__:
                    own = -4
                self.by_code[id(code)] = own
                self.skipped.append(code)  # the id must not be reused by another code object
                return own
            if code.co_name in _FOLDED:
                self.by_code[id(code)] = -1
                self.skipped.append(code)
                return -1
            i = len(self.refs)
            self.refs.append(code)
            self.items.append(None)
            self.self_t.append(0.0)
            self.total_t.append(0.0)
            self.by_code[id(code)] = i
            return i

    # -- everyone else's side ------------------------------------------------------------------

    def idx(self, code):
        """The slot of ``code``, with its name and file worked out. -1 for code that is never reported."""
        i = self.slot(code)
        if i >= 0 and self.items[i] is None:
            self.resolve(i)
        return i

    def resolve(self, i):
        """Work out the report entry of slot ``i`` (may read the source file)."""
        with self.resolve_lock:
            if self.items[i] is not None:
                return self.items[i]
            code = self.refs[i]
            name = code.co_name
            item = False
            try:
                own = _normcase(_dirname(os.path.abspath(code.co_filename))) in _OWN_DIRS
            except Exception:
                own = False
            if not own:
                project, file, pkg = self.cls.info(code.co_filename)
                line = code.co_firstlineno
                qual = getattr(code, "co_qualname", None) or name
                if project:
                    entry = self.lookup(code.co_filename, line, name, getattr(code, "co_qualname", None))
                    if entry is not None:
                        line, qual = entry
                item = {"file": file, "line": line, "name": qual, "project": project, "package": pkg}
            self.items[i] = item
            return item

    def resolve_all(self):
        """Resolve every slot known so far. Returns how many slots there are."""
        n = min(len(self.items), len(self.refs))
        for i in range(n):
            if self.items[i] is None:
                self.resolve(i)
        self.texts.clear()
        return n

    def lines(self):
        """Seconds at each line of the project's functions: slot -> {line: seconds}."""
        spent = {}
        for (i, lasti), t in list(self.at.items()):
            if self.items[i] and self.items[i]["project"]:
                spent.setdefault(i, []).append((lasti, t))
        found = {}
        for i, places in spent.items():
            # Nothing is imported for this: it would count as something the program loads.
            co_lines = getattr(self.refs[i], "co_lines", None)
            if co_lines is None:  # Python 3.9 and older
                continue
            rows = {}
            places.sort()
            at = 0
            for _, end, line in co_lines():
                while at < len(places) and places[at][0] < end:
                    if line:
                        rows[line] = rows.get(line, 0.0) + places[at][1]
                    at += 1
            if rows:
                found[i] = rows
        return found

    def _def_line(self, filename, first_line, name):
        """The line of ``def name`` or ``class name`` for the code that starts at ``first_line``, which is
        that of the first decorator. None when the text does not say it plainly: then the file is parsed."""
        text = self.texts.get(filename)
        if text is None:
            try:
                with _orig_open(filename, "rb") as fh:
                    text = fh.read().splitlines()
            except Exception:
                text = []
            self.texts[filename] = text
        if not 0 < first_line <= len(text) or not name.isascii():
            return None
        start = text[first_line - 1]
        indent = start[: len(start) - len(start.lstrip())]
        m = _DEF.match(start[len(indent) :])
        if m is not None:
            return first_line if m.group(1) == name.encode() else None
        if start[len(indent) : len(indent) + 1] != b"@":
            return None
        for n in range(first_line, len(text)):
            line = text[n]
            if line[: len(indent)] == indent:
                m = _DEF.match(line[len(indent) :])
                if m is not None:
                    return n + 1 if m.group(1) == name.encode() else None
        return None

    def lookup(self, filename, first_line, name, qual=None):
        """(def line, qualified name) of the def or class that starts at ``first_line`` and is called ``name``."""
        if name[:1] == "<":  # a module, a lambda: nothing with a def line
            return None
        if qual is not None:
            found = self._def_line(filename, first_line, name)
            if found:
                return found, qual
        for entry in self._ast_map(filename).get(first_line, ()):
            if entry[1].rsplit(".", 1)[-1] == name:
                return entry
        return None

    def _ast_map(self, filename):
        m = self.ast_maps.get(filename)
        if m is None:
            m = {}
            ranges = []
            try:
                import ast

                with _orig_open(filename, "rb") as fh:
                    tree = ast.parse(fh.read(), filename)
                self._walk(tree, "", m, ranges)
            except Exception:
                pass
            self.ast_maps[filename] = m
            self.ranges[filename] = sorted(ranges)
        return m

    def _walk(self, node, prefix, m, ranges):
        import ast

        for child in ast.iter_child_nodes(node):
            if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                qual = prefix + child.name
                first = min([d.lineno for d in child.decorator_list] + [child.lineno])
                m.setdefault(first, []).append((child.lineno, qual))
                if not isinstance(child, ast.ClassDef):
                    ranges.append((child.lineno, getattr(child, "end_lineno", child.lineno), qual))
                sep = "." if isinstance(child, ast.ClassDef) else ".<locals>."
                self._walk(child, qual + sep, m, ranges)
            elif isinstance(child, (ast.stmt, ast.excepthandler)) or type(child).__name__ == "match_case":
                self._walk(child, prefix, m, ranges)

    def function_at(self, filename, lineno):
        """(def line, qualified name) of the innermost function of a project file that holds ``lineno``."""
        self._ast_map(filename)
        best = None
        for start, end, qual in self.ranges.get(filename, ()):
            if start <= lineno <= end and (best is None or start >= best[0]):
                best = (start, qual)
        return best

    def site_of(self, frame):
        """The innermost project frame at or above ``frame``: (file, name, def line, line) or None.
        Every code object is looked at once (its slot and its report entry are remembered)."""
        by_code, items = self.by_code, self.items
        f = frame
        while f is not None:
            code = f.f_code
            i = by_code.get(id(code))
            if i is None:
                i = self.slot(code)
            if i >= 0:
                item = items[i]
                if item is None:
                    item = self.resolve(i)
                if item and item["project"]:
                    return (item["file"], item["name"], item["line"], f.f_lineno)
            f = f.f_back
        return None


# --------------------------------------------------------------------------------------- imports


def _import_path(filename):
    """Keep a relative loader origin tied to the directory at import time, even after a chdir."""
    if not isinstance(filename, str):
        return None
    # A custom loader may use a str subclass that is not even hashable. Keep plain cache keys.
    filename = str.__str__(filename)
    if not filename:
        return None
    if filename.startswith(("<", "frozen ")) or os.path.isabs(filename):
        return filename
    return os.path.abspath(filename)


class ImportWatch:
    """Times module execution and runs callbacks after a module has been imported."""

    def __init__(self, probe, timed):
        self.probe = probe
        self.timed = timed
        self.callbacks = {}
        self.any = []
        self.records = {}
        self.local = threading.local()
        self.patched = False

    def watch(self, name, fn):
        """Run ``fn(module)`` once ``name`` has been imported (now, when it already is)."""
        mod = sys.modules.get(name)
        if mod is not None and getattr(getattr(mod, "__spec__", None), "_initializing", False) is False:
            self._run(fn, mod)
        self.callbacks.setdefault(name, []).append(fn)

    def watch_all(self, fn):
        """Run ``fn(module)`` for every module imported from now on, and for those already imported."""
        for mod in list(sys.modules.values()):
            if mod is not None:
                self._run(fn, mod)
        self.any.append(fn)

    def _run(self, fn, mod):
        try:
            fn(mod)
        except Exception:
            pass

    def install(self):
        if self.patched:
            return
        self.patched = True
        try:
            from importlib import machinery
        except Exception:
            return
        for cls in (machinery.SourceFileLoader, machinery.SourcelessFileLoader, machinery.ExtensionFileLoader):
            self._patch_class(cls)
        # Loaders of other kinds (a zip file, pytest's assertion rewriter, a custom importer) are met
        # through a finder at the front of sys.meta_path that only looks: it asks the other finders, and
        # wraps the loader class of whatever they answer.
        try:
            sys.meta_path.insert(0, _LoaderWatcher(self))
        except Exception:
            pass

    def _patch_class(self, cls):
        """Time the modules a loader class runs. Does nothing twice, and nothing to classes that cannot be patched."""
        current = getattr(cls, "exec_module", None)
        if current is None or getattr(current, "_fa_watch", False):
            return
        try:
            cls.exec_module = self._wrap(current)
        except Exception:
            pass

    def _wrap(self, orig):
        watch = self

        def exec_module(self, module):
            stack = getattr(watch.local, "stack", None)
            if stack is None:
                stack = watch.local.stack = []
            parent = stack[-1] if stack else None
            entry = [getattr(module, "__name__", "?"), 0.0]
            stack.append(entry)
            t0 = perf()
            ok = False
            try:
                result = orig(self, module)
                ok = True
                return result
            finally:
                dt = perf() - t0
                stack.pop()
                if parent is not None:
                    parent[1] += dt
                try:
                    if watch.timed:
                        watch._record(module, dt - entry[1], dt, stack)
                    if ok:
                        watch._after(module)
                except Exception:
                    pass

        exec_module.__wrapped__ = orig
        exec_module._fa_watch = True
        return exec_module

    def _record(self, module, self_s, total_s, stack):
        name = getattr(module, "__name__", None)
        if not isinstance(name, str) or not name or name in self.records:
            return
        # What the probe loads for itself is not something the program loads.
        if self.probe.starting or self.probe.finalized or threading.get_ident() in self.probe.skip_threads:
            return
        spec = getattr(module, "__spec__", None)
        filename = getattr(spec, "origin", None) or getattr(module, "__file__", None)
        # realpath and virtual environment checks can be slower than loading the module. Doing them
        # here puts them in the parent's import time and on the program's sampled stack. Keep just
        # names and paths until the flusher or exit, never the frames or modules themselves.
        candidates = {}
        for parent in reversed(stack):
            pm = sys.modules.get(parent[0])
            pf = getattr(getattr(pm, "__spec__", None), "origin", None) or getattr(pm, "__file__", None)
            if pf:
                candidates.setdefault(_import_path(pf), parent[0])
        site = None
        f = _getframe(2)
        while f is not None and f.f_code.co_filename.startswith("<frozen importlib"):
            f = f.f_back
        if f is not None and f.f_code.co_name == "<module>":
            site = (_import_path(f.f_code.co_filename), f.f_lineno)
        # If none of the importing modules are project code, fall back to the nearest project frame.
        while f is not None:
            path = f.f_code.co_filename
            if not path.startswith("<") and path not in candidates:
                mod = f.f_globals.get("__name__")
                candidates.setdefault(_import_path(path), mod if isinstance(mod, str) else None)
            f = f.f_back
        self.records[name] = (_import_path(filename), max(self_s, 0.0), total_s, candidates, site)

    def _after(self, module):
        name = getattr(module, "__name__", None)
        for fn in self.callbacks.get(name, ()):
            self._run(fn, module)
        for fn in self.any:
            self._run(fn, module)


class _LoaderWatcher:
    """A meta path finder that finds nothing itself: it passes the question on and watches the answer."""

    def __init__(self, watch):
        self.watch = watch
        self.local = threading.local()

    def find_spec(self, name, path=None, target=None):
        if getattr(self.local, "busy", False):
            return None
        self.local.busy = True
        try:
            for finder in list(sys.meta_path):
                if finder is self:
                    continue
                find = getattr(finder, "find_spec", None)
                if find is None:
                    continue
                spec = find(name, path, target)
                if spec is not None:
                    loader = getattr(spec, "loader", None)
                    if loader is not None:
                        self.watch._patch_class(type(loader))
                    return spec
        finally:
            self.local.busy = False
        return None


# ------------------------------------------------------------------------------------ outside calls


class IoTable:
    """Groups outside calls by (kind, key, the project line that made them)."""

    def __init__(self, probe):
        self.probe = probe
        self.groups = {}
        self.lock = _Lock()

    def hit(self, kind, key, dt, frame, token, sample_args, child_pid=None):
        """Note one call that took ``dt`` seconds. ``frame`` is where to start looking for the project line
        that made it. ``token`` (hashable, or None) stands for the call's arguments: the number of different
        ones is counted. ``sample_args`` is ``(text, params or None)``: the first call of a group keeps it as
        the example, and it is only turned into text then. Returns the group, so that later time (fetching
        rows, reading a body) can be added with ``add_time``."""
        site = self.probe.funcs.site_of(frame) if frame is not None else None
        if site is None and (kind == "file-read" or kind == "file-write"):
            return None
        gk = (kind, key, site)
        with self.lock:
            g = self.groups.get(gk)
            if g is None:
                if len(self.groups) >= _MAX_IO_GROUPS:
                    return None
                g = self.groups[gk] = [0, 0.0, _sample_text(sample_args), None, None]
            g[0] += 1
            g[1] += dt
            if token is not None and g[3] is not _IO_DISTINCT_OVERFLOW:
                seen = g[3]
                if seen is None:
                    seen = g[3] = set()
                try:
                    value = hash(token)
                except TypeError:
                    value = hash(repr(token))
                if len(seen) < _DISTINCT_CAP:
                    seen.add(value)
                elif value not in seen:
                    # At capacity duplicates still count exactly. Release the full set
                    # only when another distinct value makes that count incomplete.
                    g[3] = _IO_DISTINCT_OVERFLOW
            if child_pid is not None:
                children = g[4]
                if children is None:
                    children = g[4] = set()
                if len(children) < 32:
                    children.add(child_pid)
        return g

    def add_time(self, group, dt):
        if group is not None:
            group[1] += dt

    def report(self):
        out = []
        with self.lock:
            # Snapshot count and cardinality together while the group is locked.
            groups = [
                (key, (count, total, sample, len(seen) if isinstance(seen, set) else None, sorted(children) if children else ()))
                for key, (count, total, sample, seen, children) in self.groups.items()
            ]
        for (kind, key, site), g in groups:
            out.append(
                {
                    "kind": kind,
                    "key": key,
                    "count": g[0],
                    "total_s": g[1],
                    "site_file": site[0] if site else None,
                    "site_name": site[1] if site else None,
                    "site_def_line": site[2] if site else None,
                    "site_line": site[3] if site else None,
                    "sample": g[2],
                    "distinct": g[3],
                }
            )
            if g[4]:
                out[-1]["child_pids"] = g[4]
        out.sort(key=lambda x: -x["total_s"])
        return out


def _sample_text(sample_args):
    """The example shown for a group: the statement (or request) and its parameters, cut short."""
    if isinstance(sample_args, str):
        return sample_args
    if callable(sample_args):
        return sample_args()
    text, params = sample_args
    out = str(text)[:300]
    if params is not None:
        out += " " + repr(params)[:200]
    return out


def _timed_hook(kind, orig, describe, record=None):
    """A wrapper around ``orig`` that times the call and reports it, once for nested hooks.

    ``describe(a, k)`` gives ``(key, sample, token)`` for the table of outside calls, ``record(log, a, k)``
    lists the write the call made (only when the call worked). The wrapper calls ``orig`` through
    ``passthrough``, so that the sampler knows the time inside it is the program's."""
    passthrough = fast_hooks.passthrough

    @functools.wraps(orig)
    def hook(*a, **k):
        sink = fast_hooks.io_sink
        log = fast_hooks.wlog if record is not None else None
        tls = fast_hooks.tls
        if (sink is None and log is None) or getattr(tls, "busy", False):
            return passthrough(orig, a, k)
        tls.busy = True
        worked = False
        t0 = perf()
        try:
            out = passthrough(orig, a, k)
            worked = True
            return out
        finally:
            dt = perf() - t0
            tls.busy = False
            try:
                if sink is not None:
                    d = describe(a, k)
                    if d is not None:
                        sink.hit(kind, d[0], dt, _getframe(1), d[2], d[1])
                if worked and log is not None:
                    record(log, a, k)
            except Exception:
                pass

    hook._fa_hook = True
    return hook


def _sql_args(a, k, skip):
    sql = a[skip] if len(a) > skip else k.get("query", k.get("sql", ""))
    params = a[skip + 1] if len(a) > skip + 1 else k.get("args", k.get("params", k.get("vars")))
    return sql, params


def _sql_describe(a, k, skip=1):
    sql, params = _sql_args(a, k, skip)
    return fast_hooks.normalize_sql(sql), (sql, params), (sql, params)


def _sql_writer(skip, many):
    """The write list's view of a driver's ``execute`` (or ``executemany``)."""

    def record(log, a, k):
        sql, params = _sql_args(a, k, skip)
        fast_hooks.log_sql_writes(log, "executemany" if many else "execute", sql if isinstance(sql, str) else str(sql), params)

    return record


def _patch_methods(cls, names, describe_skip=1):
    for name in names:
        orig = cls.__dict__.get(name)
        if orig is None or getattr(orig, "_fa_hook", False) or not callable(orig):
            continue
        many = name == "executemany"

        def describe(a, k, many=many):
            key, sample, token = _sql_describe(a, k, describe_skip)
            return key, sample, (None if many else token)

        record = _sql_writer(describe_skip, many) if name in ("execute", "executemany") else None
        setattr(cls, name, _timed_hook("sql", orig, describe, record))


def _patch_psycopg2(module):
    ext = getattr(module, "extensions", None)
    base = getattr(ext, "cursor", None)
    connect = getattr(module, "connect", None)
    if base is None or connect is None or getattr(connect, "_fa_hook", False):
        return
    made = {}

    def cursor_class(user):
        cls = made.get(user)
        if cls is None:
            parent = user or base
            cls = type("Cursor", (parent,), {})
            for name in ("execute", "executemany", "callproc"):
                orig = getattr(parent, name, None)
                if orig is not None and name not in cls.__dict__:
                    record = _sql_writer(1, name == "executemany") if name != "callproc" else None
                    setattr(cls, name, _timed_hook("sql", orig, lambda a, k: _sql_describe(a, k), record))
            made[user] = cls
        return cls

    @functools.wraps(connect)
    def wrapped(*a, **k):
        k["cursor_factory"] = cursor_class(k.get("cursor_factory"))
        return fast_hooks.passthrough(connect, a, k)

    wrapped._fa_hook = True
    module.connect = wrapped


def _patch_psycopg(module):
    for owner in (getattr(module, "Cursor", None), getattr(module, "ClientCursor", None), getattr(module, "ServerCursor", None)):
        if owner is not None:
            _patch_methods(owner, ("execute", "executemany"))


def _patch_pymysql(module):
    cursors = getattr(module, "cursors", None)
    if cursors is not None:
        _patch_methods(cursors.Cursor, ("execute", "executemany"))


def _patch_mysqldb(module):
    cursors = getattr(module, "cursors", None)
    if cursors is not None:
        _patch_methods(cursors.BaseCursor, ("execute", "executemany"))


def _patch_sqlalchemy(module):
    from sqlalchemy import event
    from sqlalchemy.engine import Engine

    started = {}

    def before(conn, cursor, statement, parameters, context, executemany):
        if getattr(fast_hooks.tls, "busy", False) or (fast_hooks.io_sink is None and fast_hooks.wlog is None):
            return
        fast_hooks.tls.busy = True
        started[id(context)] = perf()

    def after(conn, cursor, statement, parameters, context, executemany):
        t0 = started.pop(id(context), None)
        if t0 is None:
            return
        dt = perf() - t0
        fast_hooks.tls.busy = False
        sink = fast_hooks.io_sink
        if sink is not None:
            sink.hit(
                "sql",
                fast_hooks.normalize_sql(statement),
                dt,
                _getframe(1),
                None if executemany else (statement, parameters),
                (statement, parameters),
            )
        log = fast_hooks.wlog
        if log is not None:
            try:
                fast_hooks.log_sql_writes(log, "executemany" if executemany else "execute", str(statement), parameters)
            except Exception:
                pass

    def failed(exception_context):
        fast_hooks.tls.busy = False

    event.listen(Engine, "before_cursor_execute", before)
    event.listen(Engine, "after_cursor_execute", after)
    event.listen(Engine, "handle_error", failed)


def _url_parts(url):
    from urllib.parse import urlsplit

    parts = urlsplit(str(url))
    return parts.scheme or "http", parts.hostname or "", parts.path or "/"


_NO_BODY = ("GET", "HEAD", "OPTIONS")


def _patch_httpx(module):
    def key_of(request):
        url = request.url
        return fast_hooks.normalize_url(request.method, str(url.scheme), str(url.host), str(url.path))

    def written(log, request):
        """A request that is not a plain read is a write: listed with a digest of its body, when it has one."""
        if str(request.method).upper() in _NO_BODY:
            return
        body = getattr(request, "_content", None)
        log.add("http", key_of(request), fast_wire.digest(bytes(body) if body is not None else None))

    client = getattr(module, "Client", None)
    if client is not None and not getattr(client.send, "_fa_hook", False):
        client.send = _timed_hook(
            "http",
            client.send,
            lambda a, k: (key_of(a[1]), ("%s %s" % (a[1].method, a[1].url), None), str(a[1].url)),
            lambda log, a, k: written(log, a[1]),
        )
    aclient = getattr(module, "AsyncClient", None)
    if aclient is not None and not getattr(aclient.send, "_fa_hook", False):
        orig = aclient.send

        @functools.wraps(orig)
        async def send(self, request, *a, **k):
            sink = fast_hooks.io_sink
            log = fast_hooks.wlog
            if sink is None and log is None:
                return await orig(self, request, *a, **k)
            t0 = perf()
            worked = False
            try:
                out = await orig(self, request, *a, **k)
                worked = True
                return out
            finally:
                dt = perf() - t0
                try:
                    if sink is not None:
                        sink.hit("http", key_of(request), dt, _getframe(1), str(request.url), ("%s %s" % (request.method, request.url), None))
                    if worked and log is not None:
                        written(log, request)
                except Exception:
                    pass

        send._fa_hook = True
        aclient.send = send


def _patch_aiohttp(module):
    session = getattr(module, "ClientSession", None)
    if session is None or getattr(session._request, "_fa_hook", False):
        return
    orig = session._request

    @functools.wraps(orig)
    async def _request(self, method, str_or_url, *a, **k):
        sink = fast_hooks.io_sink
        log = fast_hooks.wlog
        if sink is None and log is None:
            return await orig(self, method, str_or_url, *a, **k)
        t0 = perf()
        worked = False
        try:
            out = await orig(self, method, str_or_url, *a, **k)
            worked = True
            return out
        finally:
            dt = perf() - t0
            try:
                scheme, host, path = _url_parts(str_or_url)
                key = fast_hooks.normalize_url(method, scheme, host, path)
                if sink is not None:
                    sink.hit("http", key, dt, _getframe(1), str(str_or_url), ("%s %s" % (method, str_or_url), None))
                if worked and log is not None and str(method).upper() not in _NO_BODY:
                    body = k.get("data") if k.get("data") is not None else k.get("json")
                    try:
                        digest = fast_wire.digest(body)
                    except Exception:
                        digest = fast_wire.digest(repr(type(body)))
                    log.add("http", key, digest)
            except Exception:
                pass

    _request._fa_hook = True
    session._request = _request


def _patch_subprocess(module):
    popen = module.Popen
    if getattr(popen.__init__, "_fa_hook", False):
        return
    orig_init = popen.__init__
    orig_wait = popen.wait
    orig_comm = popen.communicate
    passthrough = fast_hooks.passthrough

    def command_of(args):
        if isinstance(args, (list, tuple)):
            parts = []
            left = 300
            for value in args:
                word = os.fsdecode(value) if isinstance(value, (str, bytes, os.PathLike)) else str(value)
                if not parts and '"' not in word and any(ch.isspace() for ch in word):
                    word = '"' + word[:left] + '"'
                parts.append(word[:left])
                left -= len(parts[-1]) + 1
                if left <= 0:
                    break
            return " ".join(parts)
        return str(args)[:300]

    @functools.wraps(orig_init)
    def init(self, *a, **k):
        sink = fast_hooks.io_sink
        tls = fast_hooks.tls
        if sink is None or getattr(tls, "busy", False):
            return passthrough(orig_init, (self,) + a, k)
        tls.busy = True
        t0 = perf()
        started = False
        try:
            result = passthrough(orig_init, (self,) + a, k)
            started = True
            return result
        finally:
            dt = perf() - t0
            tls.busy = False
            try:
                if started:
                    cmd = command_of(a[0] if a else k.get("args", ""))
                    self._fa_grp = sink.hit("subprocess", cmd, dt, _getframe(1), cmd, (cmd, None), self.pid)
            except Exception:
                pass

    def waiter(orig):
        @functools.wraps(orig)
        def timed(self, *a, **k):
            sink = fast_hooks.io_sink
            tls = fast_hooks.tls
            if sink is None or getattr(tls, "busy", False):
                return passthrough(orig, (self,) + a, k)
            tls.busy = True
            t0 = perf()
            try:
                return passthrough(orig, (self,) + a, k)
            finally:
                tls.busy = False
                try:
                    sink.add_time(getattr(self, "_fa_grp", None), perf() - t0)
                except Exception:
                    pass

        timed._fa_hook = True
        return timed

    init._fa_hook = True
    popen.__init__ = init
    popen.wait = waiter(orig_wait)
    popen.communicate = waiter(orig_comm)


def _patch_pathlib(module):
    path = module.Path
    for name, kind in (("read_text", "file-read"), ("read_bytes", "file-read"), ("write_text", "file-write"), ("write_bytes", "file-write")):
        orig = path.__dict__.get(name)
        if orig is None or getattr(orig, "_fa_hook", False):
            continue
        setattr(path, name, _timed_hook(kind, orig, lambda a, k: (fast_hooks.path_key(a[0]), ("%s" % (a[0],), None), None)))


def _install_sleep():
    orig = time.sleep
    passthrough = fast_hooks.passthrough

    @functools.wraps(orig)
    def sleep(seconds):
        sink = fast_hooks.io_sink
        tls = fast_hooks.tls
        if sink is None or getattr(tls, "busy", False):
            return passthrough(orig, (seconds,), _NO_KWARGS)
        tls.busy = True
        t0 = perf()
        try:
            return passthrough(orig, (seconds,), _NO_KWARGS)
        finally:
            dt = perf() - t0
            tls.busy = False
            try:
                sink.hit("sleep", "time.sleep", dt, _getframe(1), seconds, ("time.sleep(%r)" % (seconds,), None))
            except Exception:
                pass

    sleep._fa_hook = True
    time.sleep = sleep
    system = os.system

    @functools.wraps(system)
    def os_system(command):
        sink = fast_hooks.io_sink
        tls = fast_hooks.tls
        if sink is None or getattr(tls, "busy", False):
            return passthrough(system, (command,), _NO_KWARGS)
        tls.busy = True
        t0 = perf()
        try:
            return passthrough(system, (command,), _NO_KWARGS)
        finally:
            dt = perf() - t0
            tls.busy = False
            try:
                text = str(command)[:300]
                sink.hit("subprocess", text, dt, _getframe(1), str(command), (text, None))
            except Exception:
                pass

    os_system._fa_hook = True
    os.system = os_system


def _patch_asyncio(module):
    """Time explicit coroutine waits. Never hold the per-thread guard across an await."""
    orig = getattr(module, "sleep", None)
    if orig is None or getattr(orig, "_fa_hook", False):
        return

    @functools.wraps(orig)
    async def sleep(*args, **kwargs):
        sink = fast_hooks.io_sink
        if sink is None:
            return await orig(*args, **kwargs)
        t0 = perf()
        try:
            return await orig(*args, **kwargs)
        finally:
            dt = perf() - t0
            try:
                delay = args[0] if args else kwargs.get("delay")
                sink.hit("sleep", "asyncio.sleep", dt, _getframe(1), delay, (None, None))
            except Exception:
                pass

    sleep._fa_hook = True
    module.sleep = sleep


def _install_outside_patches(watch):
    """Hook the libraries whose calls are timed (table of outside calls) and listed (outside writes)."""
    watch("sqlite3", fast_hooks.patch_sqlite3)
    watch("http.client", fast_hooks.patch_http_client)
    watch("pathlib", _patch_pathlib)
    watch("subprocess", _patch_subprocess)
    watch("psycopg2", _patch_psycopg2)
    watch("psycopg", _patch_psycopg)
    watch("pymysql", _patch_pymysql)
    watch("MySQLdb", _patch_mysqldb)
    watch("sqlalchemy", _patch_sqlalchemy)
    watch("httpx", _patch_httpx)
    watch("aiohttp", _patch_aiohttp)
    if fast_hooks.io_sink is not None:
        watch("asyncio", _patch_asyncio)


# ------------------------------------------------------------- calls that change the world (capture)


def _touching(orig, what, when=None):
    """``orig`` with a ``fast_hooks.touch(what)`` before it (only when ``when(args, kwargs)`` says so)."""
    touch = fast_hooks.touch
    passthrough = fast_hooks.passthrough

    @functools.wraps(orig)
    def hook(*a, **k):
        if when is None or when(a, k):
            touch(what)
        return passthrough(orig, a, k)

    hook._fa_touch = True
    return hook


def _touch_methods(cls, names, what):
    for name in names:
        orig = cls.__dict__.get(name)
        if orig is not None and callable(orig) and not getattr(orig, "_fa_touch", False):
            try:
                setattr(cls, name, _touching(orig, what))
            except (TypeError, AttributeError):
                pass


def _install_touch_hooks(watch):
    """Capture mode: note, for every recorded call, that it wrote a file, started a process, used the
    network or ran a statement on a database server, and refuse all of that during boundary inputs.

    Reading is not touching: a function that only reads files stays eligible for boundary inputs."""
    writes = frozenset("wax+")
    wflags = 0
    for name in ("O_WRONLY", "O_RDWR", "O_CREAT", "O_APPEND", "O_TRUNC"):
        wflags |= getattr(os, name, 0)

    def open_writes(a, k):
        file = a[0] if a else k.get("file")
        mode = a[1] if len(a) > 1 else k.get("mode", "r")
        return not isinstance(file, int) and isinstance(mode, str) and bool(writes.intersection(mode))

    before = fast_outside.pathlib_ops()
    opener = _touching(builtins.open, "file-write", open_writes)
    builtins.open = opener
    io.open = opener
    os.open = _touching(os.open, "file-write", lambda a, k: bool((a[1] if len(a) > 1 else k.get("flags", 0)) & wflags))
    for name in ("remove", "unlink", "rename", "replace", "rmdir", "mkdir", "symlink", "link", "truncate", "system",
                 "startfile", "spawnl", "spawnle", "spawnlp", "spawnlpe", "spawnv", "spawnve", "spawnvp", "spawnvpe"):
        orig = getattr(os, name, None)
        if orig is not None and not getattr(orig, "_fa_touch", False):
            setattr(os, name, _touching(orig, "process" if name.startswith(("sys", "spawn", "start")) else "file-write"))
    fast_outside.refresh_pathlib(before)

    def patch_subprocess(module):
        _touch_methods(module.Popen, ("__init__",), "process")

    def patch_multiprocessing(module):
        _touch_methods(module.BaseProcess, ("start",), "process")

    def patch_socket(module):
        def not_socketpair(a, k):
            f = sys._getframe(2)  # this function, the hook, the caller of connect
            return not (f.f_code.co_name in ("socketpair", "_fallback_socketpair") and f.f_globals.get("__name__") == "socket")

        cls = module.socket
        for name in ("connect", "connect_ex"):
            orig = getattr(cls, name, None)
            if orig is not None and not getattr(orig, "_fa_touch", False):
                setattr(cls, name, _touching(orig, "network", not_socketpair))
        module.getaddrinfo = _touching(module.getaddrinfo, "network")

    def patch_psycopg2(module):
        ext = getattr(module, "extensions", None)
        base, connect = getattr(ext, "cursor", None), getattr(module, "connect", None)
        if base is None or connect is None or getattr(connect, "_fa_touch", False):
            return
        made = {}

        def cursor_class(user):
            cls = made.get(user)
            if cls is None:
                parent = user or base
                cls = type("Cursor", (parent,), {})
                for name in ("execute", "executemany", "callproc", "copy_expert"):
                    orig = getattr(parent, name, None)
                    if orig is not None:
                        setattr(cls, name, _touching(orig, "sql"))
                made[user] = cls
            return cls

        @functools.wraps(connect)
        def wrapped(*a, **k):
            fast_hooks.touch("sql")
            k["cursor_factory"] = cursor_class(k.get("cursor_factory"))
            return fast_hooks.passthrough(connect, a, k)

        wrapped._fa_touch = True
        module.connect = wrapped

    def patch_psycopg(module):
        for name in ("Cursor", "ClientCursor", "ServerCursor"):
            owner = getattr(module, name, None)
            if owner is not None:
                _touch_methods(owner, ("execute", "executemany", "copy"), "sql")

    def patch_pymysql(module):
        cursors = getattr(module, "cursors", None)
        if cursors is not None:
            _touch_methods(cursors.Cursor, ("execute", "executemany", "callproc"), "sql")

    def patch_mysqldb(module):
        cursors = getattr(module, "cursors", None)
        if cursors is not None:
            _touch_methods(cursors.BaseCursor, ("execute", "executemany", "callproc"), "sql")

    def patch_sqlalchemy(module):
        from sqlalchemy import event
        from sqlalchemy.engine import Engine

        def before(*a, **k):
            fast_hooks.touch("sql")

        event.listen(Engine, "before_cursor_execute", before)

    def patch_httpx(module):
        _touch_methods(module.Client, ("send",), "http")
        aclient = getattr(module, "AsyncClient", None)
        orig = getattr(aclient, "send", None)
        if orig is not None and not getattr(orig, "_fa_touch", False):

            @functools.wraps(orig)
            async def send(self, *a, **k):
                fast_hooks.touch("http")
                return await orig(self, *a, **k)

            send._fa_touch = True
            aclient.send = send

    def patch_aiohttp(module):
        session = getattr(module, "ClientSession", None)
        orig = getattr(session, "_request", None)
        if orig is not None and not getattr(orig, "_fa_touch", False):

            @functools.wraps(orig)
            async def _request(self, *a, **k):
                fast_hooks.touch("http")
                return await orig(self, *a, **k)

            _request._fa_touch = True
            session._request = _request

    for name, fn in (
        ("subprocess", patch_subprocess),
        ("multiprocessing.process", patch_multiprocessing),
        ("socket", patch_socket),
        ("psycopg2", patch_psycopg2),
        ("psycopg", patch_psycopg),
        ("pymysql", patch_pymysql),
        ("MySQLdb", patch_mysqldb),
        ("sqlalchemy", patch_sqlalchemy),
        ("httpx", patch_httpx),
        ("aiohttp", patch_aiohttp),
    ):
        watch(name, fn)


# ------------------------------------------------------------------------------------- the probe


def _read_rss():
    try:
        if os.name == "nt":
            import ctypes
            from ctypes import wintypes

            class Counters(ctypes.Structure):
                _fields_ = [
                    ("cb", wintypes.DWORD),
                    ("PageFaultCount", wintypes.DWORD),
                    ("PeakWorkingSetSize", ctypes.c_size_t),
                    ("WorkingSetSize", ctypes.c_size_t),
                    ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
                    ("PagefileUsage", ctypes.c_size_t),
                    ("PeakPagefileUsage", ctypes.c_size_t),
                ]

            kernel = ctypes.WinDLL("kernel32", use_last_error=True)
            kernel.GetCurrentProcess.restype = wintypes.HANDLE
            info = kernel.K32GetProcessMemoryInfo
            info.argtypes = [wintypes.HANDLE, ctypes.POINTER(Counters), wintypes.DWORD]
            info.restype = wintypes.BOOL
            c = Counters()
            c.cb = ctypes.sizeof(c)
            if info(kernel.GetCurrentProcess(), ctypes.byref(c), c.cb):
                return int(c.PeakWorkingSetSize)
            return None
        import resource

        peak = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
        return int(peak) if sys.platform == "darwin" else int(peak) * 1024
    except Exception:
        return None


def _main_module_name(root):
    main = sys.modules.get("__main__")
    spec = getattr(main, "__spec__", None)
    name = getattr(spec, "name", None)
    if name and name != "__main__":
        return name
    path = getattr(main, "__file__", None)
    if not path:
        return None
    real = _realpath(path)
    base = _realpath(root)
    if not os.path.normcase(real).startswith(os.path.normcase(base) + os.sep):
        return None
    rel = real[len(base) :].lstrip("\\/")
    parts = rel[:-3].replace("\\", "/").split("/") if rel.endswith(".py") else None
    if not parts:
        return None
    if parts[0] == "src" and len(parts) > 1 and not os.path.isfile(os.path.join(base, "src", "__init__.py")):
        parts = parts[1:]
    if parts[-1] == "__init__":
        parts = parts[:-1]
    return ".".join(parts) or None


def _legacy_sample_timer():
    """On Windows before Python 3.11, sleep(0.002) can take a full 16 ms tick.
    Use a private, one-shot waitable timer. Never change system timer resolution.
    """
    import ctypes
    from ctypes import wintypes as w

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    create = kernel.CreateWaitableTimerExW
    create.argtypes = [w.LPVOID, w.LPCWSTR, w.DWORD, w.DWORD]
    create.restype = w.HANDLE
    arm = kernel.SetWaitableTimer
    arm.argtypes = [w.HANDLE, ctypes.POINTER(ctypes.c_longlong), w.LONG, w.LPVOID, w.LPVOID, w.BOOL]
    arm.restype = w.BOOL
    wait = kernel.WaitForSingleObject
    wait.argtypes = [w.HANDLE, w.DWORD]
    wait.restype = w.DWORD
    close = kernel.CloseHandle
    close.argtypes = [w.HANDLE]
    close.restype = w.BOOL

    def pause(seconds):
        due = ctypes.c_longlong(-max(1, round(seconds * 10000000)))
        if not arm(handle, ctypes.byref(due), 0, None, None, False):
            return _sleep(seconds)
        if wait(handle, min(0xfffffffe, int(seconds * 1000) + 100)) != 0:
            return _sleep(seconds)

    # CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, SYNCHRONIZE | TIMER_MODIFY_STATE
    handle = create(None, None, 2, 0x100002)
    if not handle:
        return None
    return pause, lambda: close(handle)


class Probe:
    """One probe per process."""

    def __init__(self, spec):
        self.spec = spec
        self.mode = spec.get("mode", "profile")
        self.root = spec.get("root") or ""
        self.out_dir = spec.get("out_dir") or ""
        self.interval = max(float(spec.get("interval_s") or 0.002), 0.0005)
        self.classifier = Classifier(self.root, spec.get("exclude") or [])
        self.funcs = Funcs(self.classifier)
        self.notes = []
        self.tests = []
        self.edges = {}
        self.stacks = {}
        self._stack_plans = {}
        self.samples = 0
        self.sampled_s = 0.0
        self.io = None
        self.imports = None
        self.census = None
        self.capture = None
        self.thread = None
        self.flusher = None
        self.skip_threads = set()  # the probe's own threads: never sampled
        self.stop = False
        self.finalized = False
        self.report_path = None
        self.start_wall = perf()
        # From the start of the command to here, for the process fast-anything started itself.
        self.boot = None
        try:
            if self.spec.get("started_us") and self.spec.get("starter") == os.getppid():
                began = getattr(sys.modules.get("sitecustomize"), "FAST_PROBE_BEGAN", None) or _real_time()
                self.boot = max(0.0, began - self.spec["started_us"] / 1e6)
        except Exception:
            pass
        self.watch_start = None  # when the sampler started
        self.watch_end = None  # when the program was over
        self.lock = _Lock()
        self.write_lock = threading.RLock()  # the flusher and the exit path write the same files
        self.wake = threading.Event()
        self.main_id = threading.main_thread().ident
        self.tracemalloc = False
        self.old_switch = None
        self.suffix = ""  # makes case ids unique across the processes of one run
        self.idle_cache = {}
        self.wlog = None  # the list of outside writes, when the spec asks for it
        self.starting = True  # until the program has its turn
        self.stop_path = spec.get("stop_file") or None
        self.stop_thread = None

    # -- lifecycle -----------------------------------------------------------------------------

    def start(self):
        self._seed_randomness()
        self.suffix = self._id_suffix()
        fast_wire.set_main_alias(lambda: _main_module_name(self.root))
        fast_hooks.set_root(self.root)
        self.imports = ImportWatch(self, timed=self.mode == "profile")
        self.imports.install()
        if self.spec.get("writes"):
            self.wlog = fast_outside.WriteLog(MAX_WRITES)
            fast_hooks.wlog = self.wlog
            if self.mode != "profile" or not self.spec.get("io", True):
                _install_outside_patches(self.imports.watch)
        if self.mode == "profile":
            self._start_profile()
        elif self.mode == "census":
            self.census = Census(self)
            self.census.start()
        elif self.mode == "capture":
            self.capture = Capture(self)
            self.capture.start()
        atexit.register(self.finalize)
        self._wrap_exits()
        # After the exit hooks: a program that execs another one is listed as having started it before
        # the report is written.
        if self.wlog is not None or fast_hooks.io_sink is not None or (self.capture is not None and self.capture.reads):
            fast_outside.install(closed=False, write_list=self.wlog)
        self._install_signals()
        self._start_flusher()
        self._start_stop_watch()
        if hasattr(os, "register_at_fork"):
            os.register_at_fork(after_in_child=self._after_fork)
        self.starting = False

    def _seed_randomness(self):
        """A seeded run: every source of random numbers of this process is one stream from the seed (and
        only that: the clock is left alone). A child process derives its own seed from the seed and its
        command line, so that two children that do different things do not draw the same numbers."""
        seed = self.spec.get("seed")
        if seed is None:
            return
        seed = int(seed)
        root = os.environ.get("FAST_PROBE_ROOT_PID")
        if root and root != str(os.getpid()):
            argv = list(getattr(sys, "orig_argv", None) or [sys.executable] + list(sys.argv))
            line = re.sub(r"\b(parent_pid|pipe_handle|tracker_fd)=\d+", r"\1=N", " ".join(argv))
            seed = fast_pin._derive(seed, "child|" + line) & (2**64 - 1)
        fast_pin.install_random(seed)

    def _id_suffix(self):
        """"" for the first probed process of a run, ``p<pid>`` for every other one (children, workers)."""
        pid = os.getpid()
        root = os.environ.get("FAST_PROBE_ROOT_PID")
        if not root:
            root = os.environ["FAST_PROBE_ROOT_PID"] = str(pid)
        suffix = "" if root == str(pid) else "p%d" % pid
        # The same pid again (an os.exec* chain) must not reuse the ids of the earlier program.
        n = 0
        while os.path.exists(os.path.join(self.out_dir, "probe-%d%s.json" % (pid, "" if n == 0 else "-%d" % n))):
            n += 1
        if n:
            suffix = "p%dx%d" % (pid, n)
        return suffix

    def _start_profile(self):
        spec = self.spec
        if spec.get("io", True):
            self.io = IoTable(self)
            fast_hooks.io_sink = self.io
            _install_outside_patches(self.imports.watch)
            _install_sleep()
        if spec.get("alloc"):
            try:
                import tracemalloc

                tracemalloc.start(8)
                self.tracemalloc = True
            except Exception as e:
                self.notes.append("could not start allocation tracking: %r" % (e,))
        self._start_sampler()

    def _start_sampler(self):
        self.stop = False
        try:
            # The sampler is a thread like any other: it only runs when it holds the GIL, and the GIL is
            # only handed over every switch interval (5 ms by default). A shorter one keeps the samples
            # close to the interval that was asked for, and gives them to every part of a short run.
            current = sys.getswitchinterval()
            if current > SWITCH_INTERVAL:
                if self.old_switch is None:
                    self.old_switch = current
                sys.setswitchinterval(SWITCH_INTERVAL)
        except Exception:
            pass
        self.watch_start = perf()
        self.watch_end = None
        t = threading.Thread(target=self._sample_loop, name="fast-anything-sampler", daemon=True)
        self.thread = t
        t.start()

    def _start_stop_watch(self):
        """With a stop file: end the process (and report) when the file appears. The sampler looks for it
        while it runs; every other mode gets a small thread that does nothing else."""
        if not self.stop_path or (self.mode == "profile" and self.thread is not None):
            return
        t = threading.Thread(target=self._stop_loop, name="fast-anything-stop", daemon=True)
        self.stop_thread = t
        t.start()

    def _stop_loop(self):
        self.skip_threads.add(threading.get_ident())
        path = self.stop_path
        while not self.finalized:
            _sleep(STOP_EVERY)
            if os.path.exists(path):
                self._stop_now()
                return

    def _stop_now(self):
        """The stop file is there: write the report and the cases as at exit, then end with code 0."""
        try:
            self.finalize()
        finally:
            _orig_exit(0)

    def _start_flusher(self):
        t = threading.Thread(target=self._flush_loop, name="fast-anything-flusher", daemon=True)
        self.flusher = t
        t.start()

    def _after_fork(self):
        """A forked child has its own report: start from nothing and sample again."""
        self.lock = _Lock()
        self.write_lock = threading.RLock()
        self.wake = threading.Event()
        self.edges = {}
        self.stacks = {}
        self._stack_plans = {}
        self.samples = 0
        self.sampled_s = 0.0
        funcs = self.funcs
        funcs.new_lock = _Lock()
        funcs.resolve_lock = threading.RLock()
        funcs.self_t = [0.0] * len(funcs.items)
        funcs.total_t = [0.0] * len(funcs.items)
        self.tests = []
        self.report_path = None
        self.finalized = False
        self.start_wall = perf()
        self.boot = None
        self.main_id = threading.get_ident()
        self.skip_threads = set()
        self.suffix = "p%d" % os.getpid()
        if self.io is not None:
            self.io.groups = {}
            self.io.lock = _Lock()
        if self.wlog is not None:
            self.wlog.reset()
        self.stop_thread = None
        self.thread = None
        if self.imports is not None:
            self.imports.records = {}
        if self.census is not None:
            self.census.reset()
        if self.capture is not None:
            self.capture.reset()
        if self.mode == "profile":
            self._start_sampler()
        self._start_flusher()
        self._start_stop_watch()

    def _wrap_exits(self):
        probe = self

        def _exit(code):
            probe._refuse_in_edges("os._exit")
            probe.finalize()
            return _orig_exit(code)

        os._exit = _exit
        for name in ("execv", "execve", "execvp", "execvpe", "execl", "execle", "execlp", "execlpe"):
            orig = getattr(os, name, None)
            if orig is None:
                continue

            def make(orig, name):
                @functools.wraps(orig)
                def replaced(*a, **k):
                    probe._refuse_in_edges("os." + name)
                    try:
                        if probe.capture is not None:
                            probe.finalize()
                        else:
                            probe.write_report()
                    except Exception:
                        pass
                    return orig(*a, **k)

                return replaced

            setattr(os, name, make(orig, name))

    @staticmethod
    def _refuse_in_edges(what):
        """A boundary-input call must not end the process: it is dropped instead."""
        g = fast_hooks.guard
        if g is not None and g.tid == threading.get_ident():
            g.hit = what
            raise fast_hooks.EdgeBlocked(what)

    def _install_signals(self):
        """Write the report when the process is asked to stop (SIGTERM, SIGHUP, Ctrl+Break), unless the
        program has a handler of its own."""
        try:
            import signal

            if threading.current_thread() is not threading.main_thread():
                return
            for name in ("SIGTERM", "SIGHUP", "SIGBREAK"):
                sig = getattr(signal, name, None)
                if sig is None:
                    continue
                try:
                    if signal.getsignal(sig) not in (signal.SIG_DFL, None):
                        continue
                    signal.signal(sig, self._on_signal)
                except (ValueError, OSError, RuntimeError):
                    continue
        except Exception:
            pass

    def _on_signal(self, signum, frame):
        try:
            self.finalize()
        except BaseException:
            pass
        try:
            import signal

            signal.signal(signum, signal.SIG_DFL)
            if os.name == "nt":
                _orig_exit(-1073741510 if signum == getattr(signal, "SIGBREAK", None) else 1)
            os.kill(os.getpid(), signum)
        except BaseException:
            pass
        _orig_exit(128 + int(signum))

    # -- the flusher ---------------------------------------------------------------------------
    # A process that is killed (TerminateProcess, SIGKILL, a Pool that terminates its workers) runs none
    # of the exit code. So the report is also rewritten while the process runs: every second for what
    # the sampler sees, and shortly after a recorded call for capture. A hard kill loses one interval.

    def _flush_loop(self):
        self.skip_threads.add(threading.get_ident())
        delay = FLUSH_EVERY
        while not self.finalized:
            woke = self.wake.wait(delay)
            if self.finalized:
                break
            if woke:
                self.wake.clear()
                _sleep(FLUSH_DEBOUNCE)  # let a burst of calls finish before writing
            t0 = perf()
            try:
                self.flush()
            except BaseException:
                pass
            delay = max(FLUSH_EVERY, (perf() - t0) * 20)

    def flush(self):
        """Write what is known now (the exit path writes the rest)."""
        with self.write_lock:
            if self.finalized:
                return
            self.write_report(final=False)
            if self.capture is not None:
                self.capture.write_cases(final=False)

    # -- sampling ------------------------------------------------------------------------------

    @staticmethod
    def _budgeted_interval(cpu_seconds, samples):
        # Windows accounts thread CPU in coarse ticks. Average across the
        # entire run, target 3% of one core and never sleep beyond 6 ms.
        return min(0.006, max(0.002, cpu_seconds / (0.03 * samples)))

    def _sample_loop(self):
        self.skip_threads.add(threading.get_ident())
        timer = None
        if sys.platform == "win32" and sys.version_info < (3, 11):
            try:
                timer = _legacy_sample_timer()
            except Exception:
                pass  # Older Windows, or an interpreter without ctypes.
        try:
            self._sample_until_stopped(timer[0] if timer else _sleep)
        finally:
            if timer:
                timer[1]()

    def _sample_until_stopped(self, pause):
        interval = self.interval
        # Leave dense scans, custom periods and short workloads alone. Only
        # charge this observer thread, never the application's own CPU.
        clock = _thread_time if sys.platform == "win32" and interval == 0.002 else None
        try:
            started = clock() if clock else None
        except Exception:
            started = None
        ticks = 0
        last = perf()
        stop_path = self.stop_path
        next_look = last + STOP_EVERY
        while not self.stop:
            pause(interval)
            now = perf()
            dt = now - last
            last = now
            if self.stop:
                break
            try:
                self._sample(dt)
            except Exception:
                pass
            ticks += 1
            if started is not None and ticks % 64 == 0:
                try:
                    interval = self._budgeted_interval(clock() - started, ticks)
                except Exception:
                    started = None
                    interval = self.interval
            if stop_path is not None and now >= next_look:
                next_look = now + STOP_EVERY
                try:
                    if os.path.exists(stop_path):
                        self._stop_now()
                        return
                except Exception:
                    pass

    def _idle(self, code):
        """True for a wait that belongs to the runtime itself (a worker with nothing to do), not to the program."""
        entry = self.idle_cache.get(id(code))
        if entry is None:
            fn = code.co_filename
            r = (_basename(fn), code.co_name) in _IDLE and (_normcase(fn).startswith(_STDLIB_DIR))
            # The code object is kept with the answer so that its id cannot be handed to another one.
            entry = self.idle_cache[id(code)] = (code, r)
        return entry[1]

    def _entry(self, chain):
        """The function a thread was started to run: its outermost one that is not the library's."""
        refs = self.funcs.refs
        for i in reversed(chain):
            name = refs[i].co_filename if i else "<"
            if name[:1] != "<" and not _normcase(name).startswith(_STDLIB_DIR):
                return i
        return chain[-1]

    def _sample(self, dt):
        funcs = self.funcs
        by_code = funcs.by_code
        main_id = self.main_id
        skip = self.skip_threads
        frames = _current_frames()
        # This very frame owns the snapshot. Keeping it in the dict makes
        # a cycle that pins every sampled thread's locals until a cyclic GC.
        frames.pop(threading.get_ident(), None)
        seen = []  # (entry function, chain, places) of each thread that is doing something
        for tid, frame in frames.items():
            if tid in skip:
                continue
            if tid != main_id and self._idle(frame.f_code):
                continue
            chain = []
            places = {}  # slot -> the instruction it is at, for its innermost frame
            lead = True  # still in the innermost frames, where the probe's own code may be
            ours = False  # the thread is in the probe's own code...
            theirs = False  # ... but called by it for the program (``passthrough``): the program's time
            f = frame
            while f is not None:
                code = f.f_code
                i = by_code.get(id(code))
                if i is None:
                    i = funcs.slot(code)
                if i >= 0:
                    chain.append(i)
                    if i not in places:
                        places[i] = f.f_lasti
                    lead = False
                elif i == -4:
                    # The innermost frame can be a library function such as os.path.realpath.
                    ours, theirs = True, False
                    break
                elif lead:
                    if i == -1:
                        lead = False
                    else:
                        ours = True
                        if i == -3:
                            theirs = True
                f = f.f_back
            if ours and not theirs:
                # The observer's samples count towards its own time only. Leaving the callers on
                # the stack would still charge their inclusive times, lines and edges.
                chain = [0]
                places.clear()
            elif not chain:
                continue
            seen.append((None if tid == main_id else self._entry(chain), chain, places))
        # Threads that run the same function side by side (a pool) share the tick, so that their times add
        # up to the time that passed and not to one run each.
        entries = [entry for entry, _, _ in seen]
        each = dt
        for entry, chain, places in seen:
            dt = each if entry is None else each / entries.count(entry)
            # Hot loops often have the same callers for thousands of samples.
            # Keep bounded plans of integer slots, never frames or instruction
            # positions. Recursion charges each inclusive slot and edge once.
            key = tuple(reversed(chain[:500]))
            # A truncated stack can have different callers beyond the cutoff.
            cache = self._stack_plans if len(chain) <= 500 else None
            plan = cache.get(key) if cache is not None else None
            if plan is not None:
                slots, pairs = plan
            else:
                slots = set(chain)
                pairs = set(zip(chain[1:], chain))
                if cache is not None:
                    if len(cache) >= 32:
                        cache.clear()
                    cache[key] = (slots, pairs)
            self_t, total_t = funcs.self_t, funcs.total_t
            self_t[chain[0]] += dt
            for i in slots:
                total_t[i] += dt
            at = funcs.at
            for place in places.items():
                at[place] = at.get(place, 0.0) + dt
            edges = self.edges
            for pair in pairs:
                edges[pair] = edges.get(pair, 0.0) + dt
            stacks = self.stacks
            stacks[key] = stacks.get(key, 0.0) + dt
            if len(stacks) > _MAX_STACKS_KEPT:
                keep = sorted(stacks.items(), key=lambda kv: -kv[1])[: _MAX_STACKS_KEPT // 2]
                self.stacks = dict(keep)
        self.samples += 1
        self.sampled_s += each

    # -- tests ---------------------------------------------------------------------------------

    def record_test(self, test_id, duration_s, outcome, file=None):
        test = {"id": test_id, "duration_s": duration_s, "outcome": outcome}
        if file:
            test["file"] = fast_hooks.path_key(file)  # relative to the project root, forward slashes
        self.tests.append(test)
        self.wake.set()

    # -- finishing -----------------------------------------------------------------------------

    def finalize(self):
        """Stop watching, do the end-of-run work, write the report. Safe to call more than once, never raises."""
        try:
            with self.write_lock:
                if self.finalized:
                    return
                self.finalized = True
                self.stop = True
                self.watch_end = perf()
            self.wake.set()
            t = self.thread
            if t is not None and t is not threading.current_thread():
                t.join(1.0)
            if self.old_switch is not None:
                try:
                    sys.setswitchinterval(self.old_switch)
                except Exception:
                    pass
            with self.write_lock:
                if self.capture is not None:
                    # What was recorded is written first: nothing a boundary input does can take it away.
                    self.capture.write_cases(final=False)
                    self.write_report(final=True)
                    try:
                        self.capture.finish()
                    except BaseException as e:
                        self.notes.append("capture finish failed: %r" % (e,))
                self.write_report(final=True)
        except BaseException:
            pass

    def _pick(self, stem, ext):
        path = os.path.join(self.out_dir, "%s-%d%s" % (stem, os.getpid(), ext))
        n = 0
        while os.path.exists(path):
            n += 1
            path = os.path.join(self.out_dir, "%s-%d-%d%s" % (stem, os.getpid(), n, ext))
        return path

    def write_report(self, final=True):
        """Write (or rewrite) this process's report atomically."""
        if not self.out_dir:
            return
        with self.write_lock:
            report = self.build_report(final)
            if self.report_path is None:
                self.report_path = self._pick("probe", ".json")
            tmp = self.report_path + ".tmp"
            with _orig_open(tmp, "w", encoding="utf-8") as fh:
                # In one piece: writing to a file as it goes, the encoder runs in Python and takes ten times as long.
                fh.write(json.dumps(report, ensure_ascii=True, allow_nan=False, separators=(",", ":")))
            _os_replace(tmp, self.report_path)

    def build_report(self, final=True):
        funcs = self.funcs
        n = funcs.resolve_all()
        self_t, total_t = list(funcs.self_t), list(funcs.total_t)
        n = min(n, len(self_t), len(total_t))
        try:
            lines = funcs.lines()
        except Exception:
            lines = {}
        # Slots that turn out to be the same function (same file, line and name) become one entry.
        entry = {}  # slot -> index into functions
        by_key = {}
        functions = []
        for i in range(n):
            item = funcs.items[i]
            if not item or not (self_t[i] > 0 or total_t[i] > 0):
                continue
            key = (item["file"], item["line"], item["name"])
            j = by_key.get(key)
            if j is None:
                j = by_key[key] = len(functions)
                pkg = item["package"]
                functions.append(
                    {
                        "file": item["file"],
                        "line": item["line"],
                        "name": item["name"],
                        "project": item["project"],
                        "package": None if item["project"] else (self.classifier.dist_name(pkg) if final else pkg),
                        "self_s": 0.0,
                        "total_s": 0.0,
                        "calls": None,
                        "distinct_args": None,
                    }
                )
            entry[i] = j
            functions[j]["self_s"] += self_t[i]
            functions[j]["total_s"] += total_t[i]
            if i in lines:
                rows = functions[j].setdefault("lines", {})
                for line, t in lines[i].items():
                    rows[line] = rows.get(line, 0.0) + t
        for f in functions:
            if "lines" in f:
                f["lines"] = sorted(f["lines"].items(), key=lambda row: -row[1])[:40]
        edge_sum = {}
        for (a, b), t in list(self.edges.items()):
            if a in entry and b in entry:
                k = (entry[a], entry[b])
                edge_sum[k] = edge_sum.get(k, 0.0) + t
        edges = [{"caller": a, "callee": b, "total_s": t, "calls": None} for (a, b), t in edge_sum.items()]
        edges.sort(key=lambda e: -e["total_s"])
        stack_sum = {}
        for key, t in list(self.stacks.items()):
            frames = tuple(entry[i] for i in key if i in entry)
            if frames:
                stack_sum[frames] = stack_sum.get(frames, 0.0) + t
        top = sorted(stack_sum.items(), key=lambda kv: -kv[1])[: int(self.spec.get("max_stacks") or 2000)]
        stacks = [{"frames": list(frames), "self_s": t} for frames, t in top]
        interval = self.sampled_s / self.samples if self.samples else self.interval
        report = {
            "version": PROTOCOL_VERSION,
            "language": "python",
            "runtime": sys.version.split()[0],
            "pid": os.getpid(),
            "argv": list(getattr(sys, "orig_argv", None) or [sys.executable] + list(sys.argv)),
            "wall_s": perf() - self.start_wall,
            "watched_s": 0.0 if self.watch_start is None else (self.watch_end or perf()) - self.watch_start,
            "ran_s": None
            if self.boot is None or self.watch_start is None
            else self.boot + (self.watch_end or perf()) - self.watch_start,
            "cpu_s": _process_time(),
            "peak_rss_bytes": _read_rss(),
            "interval_s": interval,
            "functions": functions,
            "edges": edges,
            "stacks": stacks,
            "io": self.io.report() if self.io is not None else [],
            "imports": self._imports_report(final),
            "allocs": self._allocs_report() if final else [],
            "tests": list(self.tests),
            "calls_seen": {},
            "writes": [],
            "writes_dropped": 0,
            "notes": list(self.notes),
        }
        if self.wlog is not None:
            report["writes"], report["writes_dropped"] = self.wlog.snapshot(final)
        if self.census is not None:
            self.census.fill(report)
        if self.capture is not None:
            report["calls_seen"] = self.capture.calls_seen()
        return report

    def _imports_report(self, final=True):
        if self.imports is None or not self.imports.timed:
            return []
        out = []
        info = self.classifier.info
        for name, (filename, self_s, total_s, candidates, site) in list(self.imports.records.items()):
            project, file, pkg = info(filename) if filename else (False, None, None)
            importer = next((mod for path, mod in candidates.items() if path and info(path)[0]), None)
            if site:
                ours, path, _ = info(site[0])
                site = (path, site[1]) if ours else None
            out.append(
                {
                    "module": name,
                    "file": file,
                    "project": project,
                    "package": None if project else (self.classifier.dist_name(pkg) if final else pkg),
                    "self_s": self_s,
                    "total_s": total_s,
                    "imported_by": importer,
                    "site_file": site and site[0],
                    "site_line": site and site[1],
                }
            )
        out.sort(key=lambda r: -r["total_s"])
        return out

    def _allocs_report(self):
        if not self.tracemalloc:
            return []
        try:
            import tracemalloc

            snap = tracemalloc.take_snapshot()
            totals = {}
            for stat in snap.statistics("traceback")[:3000]:
                for frame in reversed(stat.traceback):
                    project, file, _ = self.classifier.info(frame.filename)
                    if not project:
                        continue
                    where = self.funcs.function_at(frame.filename, frame.lineno)
                    if where is None:
                        continue
                    key = (file, where[0], where[1])
                    t = totals.setdefault(key, [0, 0])
                    t[0] += stat.size
                    t[1] += stat.count
                    break
            rows = [
                {"file": k[0], "line": k[1], "name": k[2], "bytes": v[0], "count": v[1]}
                for k, v in totals.items()
            ]
            rows.sort(key=lambda r: -r["bytes"])
            return rows[:200]
        except Exception:
            return []


# ----------------------------------------------------------------------------------------- census


_FP_WIDTH = 64
# Values read to tell the inputs of one function apart. Telling them apart costs about a microsecond
# a value, and an object graph has millions: the count is worth a moment of a scan, not minutes.
_FP_BUDGET = 200_000
_MIN_INPUT_PREFIX = 64


def _type_reader(name):
    # Even type.__getattribute__(cls, name) can run a property of the metaclass.
    # Use type's own descriptors on runtimes that expose them.
    get = getattr(type.__dict__.get(name), "__get__", None)
    if get is None:
        return lambda cls: type.__getattribute__(cls, name)
    return get


_type_name = _type_reader("__name__")
_type_mro = _type_reader("__mro__")
_type_namespace = _type_reader("__dict__")


class _InputsTooLarge(Exception):
    """The values left to read for one function ran out."""


def _fingerprint(v, depth, left):
    """Bounded structural estimate. Never call custom len, repr, hash or iteration.

    `left` is a list of one number, the values that may still be read. A plain argument is not counted:
    reading it costs no more than counting the call."""
    t = type(v)
    # Membership tests on types can call a user-defined metaclass's __eq__ or __hash__.
    primitive = t is str or t is int or t is float or t is bool or t is bytes or v is None
    if depth or not primitive:
        left[0] -= 1
        if left[0] < 0:
            raise _InputsTooLarge
    if primitive:
        # Python gives -1 and -2 the same hash and folds both signed zeros.
        if t is float:
            return ("float", v.hex())
        if t is int and v == -1:
            return ("int", "-1")
        return (t.__name__, hash(v))
    d = depth + 1
    name = _type_name(t)
    if type(name) is not str:
        # A dynamically created class can have a str subclass with a custom hash.
        name = str.__str__(name)
    if issubclass(t, (list, tuple, dict, set, frozenset)):
        # Take a prefix from the built-in storage. Do not copy the full container
        # or run overridden methods when inspecting a subclass.
        base = t
        if t is not list and t is not tuple and t is not dict and t is not set and t is not frozenset:
            base = next(c for c in (list, tuple, dict, set, frozenset) if issubclass(t, c))
        n = base.__len__(v)
        if depth >= 3 and not (base is tuple and n <= 4 and depth < 8):
            return (name, n)
        if base is dict:
            items = islice(dict.items(v), _FP_WIDTH)
            return (name, n, tuple((_fingerprint(k, d, left), _fingerprint(x, d, left)) for k, x in items))
        items = islice(base.__iter__(v), _FP_WIDTH)
        if base is set or base is frozenset:
            return (name, n, tuple(sorted(hash(_fingerprint(x, d, left)) for x in items)))
        return (name, n, tuple(_fingerprint(x, d, left) for x in items))
    if depth >= 3:
        return (name,)
    np = sys.modules.get("numpy")
    if np is not None and t is vars(np).get("ndarray"):
        if v.dtype.hasobject:
            raise ValueError("object array")
        stride = max((v.size + 4095) // 4096, 1)
        return (name, str(v.dtype), v.shape, hash(v.flat[::stride].tobytes()))
    if t is types.FunctionType or t is types.BuiltinFunctionType or t is type:
        return (name, id(v))
    dt = sys.modules.get("datetime")
    if dt is not None and (t is dt.date or t is dt.datetime or t is dt.time or t is dt.timedelta):
        # datetime.__hash__ can call a user-defined tzinfo method.
        if (t is dt.datetime or t is dt.time) and v.tzinfo is not None:
            raise ValueError("custom time zone")
        return (name, hash(v))
    # Read only actual instance storage, including dataclass slots. Descriptors
    # such as @property and custom __getattribute__ are application code.
    fields = []
    count = 0
    known = False
    for cls in _type_mro(t)[:-1]:
        info = _type_namespace(cls)
        data = info.get("__dict__")
        if type(data) is types.GetSetDescriptorType:
            values = data.__get__(v, t)
            if type(values) is dict:
                known = True
                count += len(values)
                for k, x in islice(values.items(), _FP_WIDTH - len(fields)):
                    if type(k) is not str:
                        raise ValueError("non-string field")
                    fields.append((k, _fingerprint(x, d, left)))
        if "__slots__" in info:
            for k, field in info.items():
                if type(field) is not types.MemberDescriptorType:
                    continue
                try:
                    x = field.__get__(v, t)
                except AttributeError:
                    continue
                known = True
                count += 1
                if len(fields) < _FP_WIDTH:
                    fields.append((k, _fingerprint(x, d, left)))
    if not known:
        raise ValueError("opaque argument")
    return (name, count, tuple(fields))


class Census:
    """Counts calls to the target functions and the number of different argument sets."""

    def __init__(self, probe):
        self.probe = probe
        self.targets = probe.spec.get("targets") or []
        self.by_key = {}
        for i, t in enumerate(self.targets):
            self.by_key[(t.get("file", ""), t.get("name", ""))] = i
        self.reset()
        self.codes = {}
        self.refs = []
        self.tool = None

    def reset(self):
        self.calls = [0] * len(self.targets)
        self.seen = [set() for _ in self.targets]
        self.incomplete = [None] * len(self.targets)
        self.left = [[_FP_BUDGET] for _ in self.targets]
        self.spare = _DISTINCT_SPARE
        self.partial = set()
        self.input_prefix = {}

    def start(self):
        mon = getattr(sys, "monitoring", None)
        if mon is not None:
            for tool in (3, 4, mon.PROFILER_ID):
                try:
                    mon.use_tool_id(tool, "fast-anything")
                    self.tool = tool
                    break
                except Exception:
                    continue
        if mon is not None and self.tool is not None:
            mon.register_callback(self.tool, mon.events.PY_START, self._on_start)
            mon.set_events(self.tool, mon.events.PY_START)
        else:
            sys.setprofile(self._on_profile)
            threading.setprofile(self._on_profile)

    def _target_of(self, code):
        key = id(code)
        entry = self.codes.get(key)
        if entry is None:
            entry = (-1, ())
            try:
                project, file, _ = self.probe.classifier.info(code.co_filename)
                if project:
                    qual = getattr(code, "co_qualname", None)
                    if qual is None:
                        entry = self.probe.funcs.lookup(code.co_filename, code.co_firstlineno, code.co_name)
                        qual = entry[1] if entry else code.co_name
                    i = self.by_key.get((file, qual), -1)
                    if i >= 0:
                        # The same qualified name can have several definitions. Only the code
                        # object fixes the parameter names, including *args and **kwargs.
                        flags = code.co_flags
                        n = code.co_argcount + code.co_kwonlyargcount + bool(flags & 0x04) + bool(flags & 0x08)
                        entry = (i, code.co_varnames[:n])
            except Exception:
                pass
            self.codes[key] = entry
            self.refs.append(code)
        return entry

    def _limit(self, i, reason):
        if self.incomplete[i]:
            return
        calls, distinct = self.calls[i], len(self.seen[i])
        self.incomplete[i] = reason
        if calls >= _MIN_INPUT_PREFIX and 0 < distinct <= calls and i not in self.partial:
            self.input_prefix[i] = {"calls": calls, "distinct": distinct}

    def _count(self, i, frame, names):
        seen = self.seen[i]
        if self.incomplete[i]:
            self.calls[i] += 1
            return
        if len(seen) >= _DISTINCT_CAP and self.spare <= 0:
            self._limit(i, "the sample reached its limit")
        else:
            try:
                left = self.left[i]
                before = len(seen)
                loc = frame.f_locals
                parts = []
                for name in names:
                    try:
                        value = loc[name]
                    except KeyError:
                        # The profile hook can see a resumed generator after it deleted a parameter.
                        # Keep the existing estimate but never present a partial argument set as a prefix.
                        self.partial.add(i)
                        continue
                    parts.append(_fingerprint(value, 0, left))
                seen.add(hash(tuple(parts)))
            except _InputsTooLarge:
                self._limit(i, "its inputs are too large to compare")
            except Exception:
                self.incomplete[i] = "an input could not be inspected"
                self.input_prefix.pop(i, None)
            else:
                # The trial that stops sampling contributed a complete hash.
                self.calls[i] += 1
                if before >= _DISTINCT_CAP:
                    self.spare -= len(seen) - before
                elif (
                    self.calls[i] in _FP_TRIALS
                    and _FP_BUDGET - left[0] >= _FP_TRIALS[self.calls[i]]
                    and len(seen) > self.calls[i] * 0.75
                ):
                    # Reading objects costs far more than counting, and these hardly ever come back.
                    self._limit(i, "nearly every one of the first was new")
                if self.incomplete[i]:
                    seen.clear()
                return
        # A failed or skipped fingerprint counts as a call only after saving the prefix.
        self.calls[i] += 1
        seen.clear()

    def _on_start(self, code, offset):
        entry = self.codes.get(id(code))
        if entry is None:
            entry = self._target_of(code)
        i, names = entry
        if i < 0:
            return sys.monitoring.DISABLE
        if self.incomplete[i]:
            self.calls[i] += 1
        else:
            self._count(i, _getframe(1), names)
        return None

    def _on_profile(self, frame, event, arg):
        if event == "call":
            i, names = self._target_of(frame.f_code)
            if i >= 0:
                self._count(i, frame, names)

    def fill(self, report):
        for i, t in enumerate(self.targets):
            report["functions"].append(
                {
                    "file": t.get("file", ""),
                    "line": t.get("line", 0),
                    "name": t.get("name", ""),
                    "project": True,
                    "package": None,
                    "self_s": 0.0,
                    "total_s": 0.0,
                    "calls": self.calls[i],
                    "distinct_args": None if self.incomplete[i] else len(self.seen[i]),
                }
            )
            if i in self.input_prefix:
                report["functions"][-1]["input_prefix"] = self.input_prefix[i]
        # One line for each reason, not one for each function.
        for why in sorted(set(filter(None, self.incomplete))):
            names = [t.get("name", "") for t, reason in zip(self.targets, self.incomplete) if reason == why]
            more = " and %d more" % (len(names) - 3) if len(names) > 3 else ""
            report["notes"].append(
                "distinct inputs not counted for %s%s because %s" % (", ".join(names[:3]), more, why)
            )


# ---------------------------------------------------------------------------------------- capture

EDGE_SAMPLE = 20
EDGE_LIMIT = 100
EDGE_CALL_LIMIT = 2.0
EDGE_TARGET_BUDGET = 4.0
EDGE_TOTAL_BUDGET = 20.0
EDGE_BIG = 4096
EDGE_GROW = (4, 16, 64, 256, 512)
TARGET_BUDGET = 64 * 1024 * 1024  # bytes of recorded calls kept in memory for one target
PROCESS_BUDGET = 256 * 1024 * 1024  # ... for the whole process
SYNC_FLUSHES = 50  # the first recorded calls are written at once
_NON_ASCII = ("é", "日本", "\U0001f44d\U0001f3fd", "é")


class EdgeTimeout(BaseException):
    """Raised inside a boundary-input call that runs too long."""


class TargetState:
    """What is known about one target function during capture."""

    def __init__(self, capture, symbol):
        import random

        self.symbol = symbol
        self.id = "%s::%s" % (symbol.get("file", ""), symbol.get("name", ""))
        self.limit = int(capture.limit)
        self.half = self.limit // 2
        self.rng = random.Random(0xFA57)
        self.lock = _Lock()
        self.reset()
        self.original = None
        self.kind = None

    def reset(self):
        self.seen = 0
        self.first = []
        self.slots = [None] * max(self.limit - self.half, 0)
        self.touched = False
        self.mutates = False
        self.bytes = 0

    def admit(self):
        """Decide before the call whether it is kept: ('first', n) or ('slot', n, index) or None."""
        with self.lock:
            self.seen += 1
            n = self.seen
            if n <= self.half:
                return ("first", n, 0)
            i = n - self.half
            k = len(self.slots)
            if k == 0:
                return None
            if i <= k:
                return ("slot", n, i - 1)
            r = self.rng.randrange(i)
            if r < k:
                return ("slot", n, r)
            return None

    def store(self, admitted, case):
        """Keep ``case``; returns the change in bytes held (a replaced case gives its bytes back)."""
        size = case.get("_size", 0)
        with self.lock:
            if admitted[0] == "first":
                self.first.append(case)
                gone = 0
            else:
                old = self.slots[admitted[2]]
                gone = old.get("_size", 0) if old is not None else 0
                self.slots[admitted[2]] = case
            self.bytes += size - gone
            return size - gone

    def cases(self):
        kept = list(self.first) + [c for c in self.slots if c is not None]
        kept.sort(key=lambda c: c.get("_n", 0))
        return kept


def _exception_name(e):
    t = type(e)
    if t.__module__ == "builtins":
        return t.__qualname__
    return t.__module__ + "." + t.__qualname__


def _text_of(e):
    try:
        return str(e)
    except Exception:
        return "<unprintable %s>" % type(e).__name__


class Call:
    """One call to a target that is being recorded."""

    __slots__ = ("state", "admitted", "kind", "args", "this", "kwargs", "pre", "pre_json", "pre_opaque", "token", "rec", "reason", "at_ms")

    def __init__(self):
        self.pre = None
        self.rec = None
        self.token = None
        self.reason = None


class Capture:
    """Replaces target functions with recording wrappers and writes cases at exit."""

    def __init__(self, probe):
        self.probe = probe
        spec = probe.spec
        self.limit = int(spec.get("limit") or 300)
        self.effects = bool(spec.get("effects", True))
        self.edge_cases = bool(spec.get("edge_cases", True))
        self.max_bytes = int(spec.get("max_case_bytes") or 4 * 1024 * 1024)
        self.reads = self.effects  # files the program reads are recorded with what is in them
        self._read_classes = {}
        self.states = []
        self.by_file = {}
        for t in spec.get("targets") or []:
            st = TargetState(self, t)
            self.states.append(st)
            self.by_file.setdefault(t.get("file", ""), []).append(st)
        self.paused = False
        self.edge_cases_out = []
        self._ticks = 0
        self.dirty = False
        self.sync_flushes = 0
        self.total_bytes = 0
        self.cases_path = None
        self.budget_noted = False

    def reset(self):
        for st in self.states:
            st.reset()
        self.edge_cases_out = []
        self.dirty = False
        self.sync_flushes = 0
        self.total_bytes = 0
        self.cases_path = None

    def start(self):
        if self.effects or self.edge_cases:
            fast_hooks.install_effects()
            watch = self.probe.imports.watch
            watch("sqlite3", fast_hooks.patch_sqlite3)
            watch("http.client", fast_hooks.patch_http_client)
            # Anything else that changes the world must be seen too: a target that writes a file or
            # talks to a server is not pure, so boundary inputs are not tried on it.
            _install_touch_hooks(watch)
        if self.reads:
            fast_hooks.read_filter = self._asked_by_project
        self.probe.imports.watch_all(self._module_loaded)
        self._install_main_trigger()

    def calls_seen(self):
        return {st.id: st.seen for st in self.states}

    # Modules of the standard library that read files for somebody else (source lines for a traceback,
    # the files an import finds): what they read is not what the program asked for.
    _READERS = frozenset(["linecache", "tokenize", "importlib", "zipimport", "pkgutil", "site", "traceback", "inspect", "warnings", "runpy"])

    def _frame_class(self, code, module):
        """0: skip it (the probe's own code, the standard library), 1: stop here, not the project's, 2: stop
        here, the project's own code, 3: a reader of files for others. Remembered per code object."""
        entry = self._read_classes.get(id(code))
        if entry is None:
            fn = code.co_filename
            low = _normcase(fn)
            if _normcase(_dirname(fn)) in _OWN_DIRS:
                kind = 0
            elif low.startswith(_STDLIB_DIR) and "site-packages" not in low and "dist-packages" not in low:
                kind = 3 if str(module).split(".", 1)[0] in self._READERS else 0
            elif self.probe.classifier.info(fn)[0]:
                kind = 2
            else:
                kind = 1
            entry = self._read_classes[id(code)] = (code, kind)  # the code object is kept: its id stays ours
        return entry[1]

    def _asked_by_project(self, frame):
        """Whether the nearest frame that is not the standard library's or the probe's is project code."""
        f = frame
        while f is not None:
            kind = self._frame_class(f.f_code, f.f_globals.get("__name__", ""))
            if kind == 2:
                return True
            if kind:
                return False
            f = f.f_back
        return False

    # -- the entry script ----------------------------------------------------------------------
    # The script that runs as __main__ is not imported, so no import hook sees it finish. Its functions
    # are wrapped while its top-level code runs: before each top-level line, whatever has been defined
    # by then is wrapped, so even the first call to a target is recorded.

    def _install_main_trigger(self):
        mon = getattr(sys, "monitoring", None)
        self.mon = None
        if mon is not None:
            for tool in (3, 4, 2):
                try:
                    mon.use_tool_id(tool, "fast-anything-capture")
                except Exception:
                    continue
                self.mon, self.tool = mon, tool
                mon.register_callback(tool, mon.events.PY_START, self._mon_start)
                mon.register_callback(tool, mon.events.LINE, self._mon_line)
                mon.set_events(tool, mon.events.PY_START)
                return
        sys.settrace(self._global_trace)

    def _wrap_main(self, name):
        """Wrap the targets of the entry script that are defined by now. True when none is left to find."""
        module = sys.modules.get(name)
        path = getattr(module, "__file__", None)
        if not path:
            return True
        project, rel, _ = self.probe.classifier.info(path)
        states = self.by_file.get(rel, ()) if project else ()
        for st in states:
            if st.original is None:
                try:
                    self._install(module, st)
                except (AttributeError, KeyError):
                    pass
                except Exception as e:
                    self.probe.notes.append("could not wrap %s: %r" % (st.id, e))
                    st.original = False
        return all(st.original is not None for st in states)

    def _mon_start(self, code, offset):
        mon = self.mon
        if (
            code.co_name == "<module>"
            and not code.co_filename.startswith("<")  # python -c "..." (multiprocessing's spawn) is not the program
            and _getframe(1).f_globals.get("__name__") in ("__main__", "__mp_main__")
        ):
            mon.set_local_events(self.tool, code, mon.events.LINE)
            mon.set_events(self.tool, 0)
        return mon.DISABLE

    def _mon_line(self, code, line):
        mon = self.mon
        if self._wrap_main(_getframe(1).f_globals.get("__name__")):
            mon.set_local_events(self.tool, code, 0)
        return None

    def _global_trace(self, frame, event, arg):
        if event != "call":
            return None
        self._ticks += 1
        if self._ticks > 20000:
            sys.settrace(None)
            return None
        name = frame.f_globals.get("__name__")
        if (
            frame.f_code.co_name == "<module>"
            and not frame.f_code.co_filename.startswith("<")
            and name in ("__main__", "__mp_main__")
        ):
            if self._wrap_main(name):
                sys.settrace(None)
                return None
            return self._local_trace
        return None

    def _local_trace(self, frame, event, arg):
        if event == "line":
            if self._wrap_main(frame.f_globals.get("__name__")):
                sys.settrace(None)
                frame.f_trace = None
                return None
        elif event == "return":
            sys.settrace(None)
            return None
        return self._local_trace

    # -- finding and wrapping targets ----------------------------------------------------------

    def _module_loaded(self, module):
        path = getattr(module, "__file__", None)
        if not path or not self.by_file:
            return
        project, rel, _ = self.probe.classifier.info(path)
        if not project:
            return
        for st in self.by_file.get(rel, ()):
            if st.original is None:
                try:
                    self._install(module, st)
                except Exception as e:
                    self.probe.notes.append("could not wrap %s: %r" % (st.id, e))

    def _install(self, module, st):
        parts = st.symbol.get("name", "").split(".")
        if not parts or "<locals>" in parts or "<lambda>" in parts:
            self.probe.notes.append("%s cannot be recorded: it is defined inside another function" % st.id)
            st.original = False
            return
        owner = module
        for p in parts[:-1]:
            owner = getattr(owner, p)
        attr = parts[-1]
        in_class = isinstance(owner, type)
        raw = owner.__dict__[attr] if in_class else vars(owner)[attr]
        if getattr(raw, "_fa_target", None) is not None or getattr(getattr(raw, "__func__", None), "_fa_target", None) is not None:
            return
        if isinstance(raw, staticmethod):
            inner, kind = raw.__func__, "static"
        elif isinstance(raw, classmethod):
            inner, kind = raw.__func__, "class"
        elif isinstance(raw, property):
            inner, kind = raw.fget, "method"
        else:
            inner, kind = raw, ("method" if in_class else "function")
        if inner is None or not callable(inner):
            return
        st.original = inner
        st.kind = kind
        wrapper = self._make_wrapper(st, inner, kind)
        if not isinstance(inner, types.FunctionType):
            # lru_cache, a click command, a numba function: an object, not a function. The program may
            # use its methods (cache_info, cache_clear), so the stand-in forwards every other attribute.
            wrapper = _Proxy(wrapper, inner)
        if isinstance(raw, staticmethod):
            new = staticmethod(wrapper)
        elif isinstance(raw, classmethod):
            new = classmethod(wrapper)
        elif isinstance(raw, property):
            new = property(wrapper, raw.fset, raw.fdel, raw.__doc__)
        else:
            new = wrapper
        setattr(owner, attr, new)
        if not in_class:
            self._rebind(inner, wrapper, module)

    def _rebind(self, original, wrapper, home):
        """Other modules may already hold the original (``from pkg.core import f`` in a cycle)."""
        for mod in list(sys.modules.values()):
            if mod is None or mod is home:
                continue
            try:
                ns = vars(mod)
            except TypeError:
                continue
            for name, value in list(ns.items()):
                if value is original:
                    try:
                        setattr(mod, name, wrapper)
                    except Exception:
                        pass

    # -- the wrapper ---------------------------------------------------------------------------

    def _make_wrapper(self, st, orig, kind):
        import inspect

        capture = self
        begin, end = self._begin, self._end
        if inspect.isgeneratorfunction(orig) or inspect.isasyncgenfunction(orig):

            @functools.wraps(orig)
            def wrapper(*args, **kwargs):
                if capture.paused:
                    return orig(*args, **kwargs)
                admitted = st.admit()
                if admitted is not None:
                    try:
                        capture._store_unusable(st, admitted, args, kwargs, kind, "generator")
                    except Exception:
                        pass
                return orig(*args, **kwargs)

        elif inspect.iscoroutinefunction(orig):

            @functools.wraps(orig)
            async def wrapper(*args, **kwargs):
                if capture.paused:
                    return await orig(*args, **kwargs)
                call = begin(st, args, kwargs, kind)
                t0 = perf()
                try:
                    result = await orig(*args, **kwargs)
                except BaseException as e:
                    dur = perf() - t0
                    if call is not None:
                        end(call, dur, None, e)
                    raise
                dur = perf() - t0
                if call is not None:
                    end(call, dur, result, None)
                return result

        else:

            @functools.wraps(orig)
            def wrapper(*args, **kwargs):
                if capture.paused:
                    return orig(*args, **kwargs)
                call = begin(st, args, kwargs, kind)
                t0 = perf()
                try:
                    result = orig(*args, **kwargs)
                except BaseException as e:
                    dur = perf() - t0
                    if call is not None:
                        end(call, dur, None, e)
                    raise
                dur = perf() - t0
                if call is not None:
                    end(call, dur, result, None)
                return result

        wrapper._fa_target = st.id
        wrapper._fa_original = orig
        return wrapper

    def _split(self, args, kind):
        if kind == "method":
            return (args[1:], args[0]) if args else ((), None)
        if kind == "class":  # the class is not data: the harness calls the bound method
            return args[1:], None
        return args, None

    def _encode_inputs(self, args, kwargs, this, with_this):
        enc = fast_wire.Encoder(max_bytes=self.max_bytes * 2)
        out = enc.encode_many([list(args), dict(kwargs), this if with_this else None])
        return out, enc.opaque

    def _begin(self, st, args, kwargs, kind):
        """Before the call: decide whether to keep it and encode its inputs. Never raises."""
        try:
            call = Call()
            call.state = st
            call.kind = kind
            call.at_ms = int(_real_time() * 1000)
            call.admitted = st.admit()
            keep = call.admitted is not None
            if keep:
                call.args, call.this = self._split(args, kind)
                call.kwargs = kwargs
                try:
                    call.pre, call.pre_opaque = self._encode_inputs(call.args, kwargs, call.this, kind == "method")
                    call.pre_json = fast_wire.dumps(call.pre)
                except Exception as e:
                    call.reason = "the arguments could not be written as data (%s)" % (_text_of(e),)
            if self.effects or self.edge_cases:
                call.rec, call.token = fast_hooks.enter_recording(keep and self.effects)
            return call
        except Exception:
            return None

    def _end(self, call, dur, result, raised):
        """After the call: build and store the case. Never raises."""
        try:
            if call.token is not None:
                fast_hooks.leave(call.token)
            st = call.state
            rec = call.rec
            if rec is not None and rec.touched:
                st.touched = True
            if call.admitted is None:
                return
            self._finish_case(call, dur, result, raised)
        except Exception:
            pass

    def _case_base(self, st, admitted):
        return {"id": "r%d%s" % (admitted[1], self.probe.suffix), "target": st.id, "_n": admitted[1]}

    def _finish_case(self, call, dur, result, raised):
        st = call.state
        case = self._case_base(st, call.admitted)
        unusable = None
        if call.pre is None:
            case["args"] = []
            unusable = call.reason or "the arguments could not be recorded"
        else:
            case["args"] = call.pre[0]
            if call.pre[1]:
                case["kwargs"] = call.pre[1]
            if call.kind == "method":
                case["this"] = call.pre[2]
            if call.pre_opaque:
                unusable = "an argument of type %s is not data" % call.pre_opaque[0]
            else:
                try:
                    after, _ = self._encode_inputs(call.args, call.kwargs, call.this, call.kind == "method")
                    if fast_wire.dumps(after) != call.pre_json:
                        st.mutates = True
                        if fast_wire.dumps(after[0]) != fast_wire.dumps(call.pre[0]):
                            case["args_after"] = after[0]
                        if fast_wire.dumps(after[1]) != fast_wire.dumps(call.pre[1]):
                            case["kwargs_after"] = after[1]
                        if call.kind == "method" and fast_wire.dumps(after[2]) != fast_wire.dumps(call.pre[2]):
                            case["this_after"] = after[2]
                except Exception:
                    pass
        if raised is not None:
            case["raised"] = {"type": _exception_name(raised), "message": _text_of(raised)}
        else:
            try:
                enc = fast_wire.Encoder(max_bytes=self.max_bytes * 2)
                (value,) = enc.encode_many([result])
                case["result"] = value
                if enc.opaque and unusable is None:
                    unusable = "the result of type %s is not data" % enc.opaque[0]
            except Exception as e:
                case["result"] = None
                unusable = unusable or "the result could not be written as data (%s)" % (_text_of(e),)
        rec = call.rec
        if rec is not None:
            effects = list(rec.effects) if self.effects else []
            if self.effects:
                if rec.overflow:
                    unusable = unusable or "the call asked the outside world more than %d times" % fast_hooks.MAX_EFFECTS
                if rec.unusable and unusable is None:
                    unusable = rec.unusable
            if effects:
                case["effects"] = effects
        case["dur_s"] = dur
        case["at_ms"] = call.at_ms
        case["origin"] = "recorded"
        if unusable:
            case["unusable"] = unusable
        self._store(st, call.admitted, case)

    def _store(self, st, admitted, case):
        try:
            size = len(json.dumps(case, ensure_ascii=True, allow_nan=False, separators=(",", ":")))
        except Exception as e:
            size = 0
            case = self._minimal(case, "the case could not be written (%s)" % (_text_of(e),))
        if size > self.max_bytes:
            case = self._minimal(case, "the call is bigger than %d bytes" % self.max_bytes)
            size = 0
        elif st.bytes + size > TARGET_BUDGET or self.total_bytes + size > PROCESS_BUDGET:
            case = self._minimal(case, "too many bytes of calls were already kept in memory")
            size = 0
            if not self.budget_noted:
                self.budget_noted = True
                self.probe.notes.append(
                    "recorded calls are limited to %d MiB per function and %d MiB per process: later calls were counted, not kept"
                    % (TARGET_BUDGET >> 20, PROCESS_BUDGET >> 20)
                )
        case["_size"] = size
        self.total_bytes += st.store(admitted, case)
        self._changed()

    def _changed(self):
        """Something new was recorded: have it written (the first calls at once, later ones soon)."""
        self.dirty = True
        probe = self.probe
        if self.sync_flushes < SYNC_FLUSHES:
            self.sync_flushes += 1
            try:
                probe.flush()
            except BaseException:
                pass
        else:
            probe.wake.set()

    @staticmethod
    def _minimal(case, why):
        return {
            "id": case["id"],
            "target": case["target"],
            "_n": case.get("_n", 0),
            "args": [],
            "dur_s": case.get("dur_s", 0.0),
            "origin": "recorded",
            "unusable": why,
        }

    def _store_unusable(self, st, admitted, args, kwargs, kind, why):
        case = self._case_base(st, admitted)
        case.update({"args": [], "dur_s": 0.0, "origin": "recorded", "unusable": why, "_size": 0})
        st.store(admitted, case)
        self._changed()

    # -- boundary inputs -----------------------------------------------------------------------

    def finish(self):
        """At exit: boundary-input cases for targets that touched nothing, then the cases file again.

        The recorded cases are already on disk when this runs, so nothing a boundary input does (an
        exception, a ``sys.exit``, a refused write) can take them away."""
        self.paused = True
        for st in self.states:
            if st.original is None:
                self.probe.notes.append("%s was never found: its module did not load, or the function is not defined at the top level" % st.id)
        if self.edge_cases:
            start = perf()
            saved = sys.stdout, sys.stderr
            sys.stdout = sys.stderr = _Discard()  # a boundary input may print: that is not the program's output
            try:
                for st in self.states:
                    if perf() - start > EDGE_TOTAL_BUDGET:
                        self.probe.notes.append("boundary inputs stopped early: out of time")
                        break
                    try:
                        self._edges_for(st)
                    except BaseException as e:
                        self.probe.notes.append("boundary inputs for %s failed: %r" % (st.id, e))
            finally:
                sys.stdout, sys.stderr = saved
                fast_hooks.guard = None
            self.dirty = True
        self.write_cases()

    def write_cases(self, final=False):
        """Write every case kept so far (recorded and boundary) to this process's cases file, atomically."""
        out_dir = self.probe.out_dir
        if not out_dir or (self.cases_path is not None and not self.dirty):
            return
        self.dirty = False  # before reading: a call stored from now on makes it dirty again
        lines = []
        for st in self.states:
            for case in st.cases():
                case = {k: v for k, v in case.items() if not k.startswith("_")}
                lines.append(json.dumps(case, ensure_ascii=True, allow_nan=False, separators=(",", ":")))
        for case in list(self.edge_cases_out):
            lines.append(json.dumps(case, ensure_ascii=True, allow_nan=False, separators=(",", ":")))
        if self.cases_path is None:
            self.cases_path = self.probe._pick("cases", ".jsonl")
        tmp = self.cases_path + ".tmp"
        with _orig_open(tmp, "w", encoding="utf-8", newline="\n") as fh:
            fh.write("".join(line + "\n" for line in lines))
        _os_replace(tmp, self.cases_path)

    def _call_limited(self, fn, args, kwargs, left):
        """fn(*args, **kwargs), interrupted after EDGE_CALL_LIMIT seconds (Python code only)."""
        import ctypes
        import inspect

        tid = threading.get_ident()
        fired = []

        def fire():
            fired.append(True)
            ctypes.pythonapi.PyThreadState_SetAsyncExc(ctypes.c_ulong(tid), ctypes.py_object(EdgeTimeout))

        def run(*a, **k):
            result = fn(*a, **k)
            if inspect.isawaitable(result):
                import asyncio

                async def wait(aw):
                    return await aw

                result = asyncio.run(wait(result))
            return result

        timer = threading.Timer(min(EDGE_CALL_LIMIT, max(left, 0.25)), fire)
        timer.daemon = True
        timer.start()
        try:
            try:
                return run(*args, **kwargs)
            finally:
                timer.cancel()
                timer.join()
                if fired:
                    try:
                        _sleep(0.02)
                    except EdgeTimeout:
                        pass
        except EdgeTimeout:
            raise TimeoutError("took too long") from None
        finally:
            if fired:
                ctypes.pythonapi.PyThreadState_SetAsyncExc(ctypes.c_ulong(tid), None)

    def _edges_for(self, st):
        import copy

        if not st.original or st.kind == "class" or st.seen == 0 or st.touched or st.mutates:
            return
        recorded = st.cases()
        cases = [c for c in recorded if not c.get("unusable") and "raised" not in c][:EDGE_SAMPLE]
        if not cases:
            return
        start = perf()
        derived = []
        orig = st.original
        with_this = st.kind == "method"
        # A boundary input equal to a recorded call is not asked again: it would repeat that call's side effects.
        seen = set()
        for c in recorded:
            try:
                seen.add(fast_wire.dumps([c.get("args") or [], c.get("kwargs") or {}, c.get("this") if with_this else None]))
            except Exception:
                pass

        def left():
            return EDGE_TARGET_BUDGET - (perf() - start)

        def attempt(base_args, base_kwargs, this):
            """Run the original on one input. Returns the call's duration, or None when skipped."""
            try:
                a, kw, th = copy.deepcopy((base_args, base_kwargs, this))
                (pre, opaque) = self._encode_inputs(a, kw, th, with_this)
                if opaque:
                    return None
                key = fast_wire.dumps(pre)
                if key in seen:
                    return None
                seen.add(key)
            except Exception:
                return None
            case = {"id": "e%d%s" % (len(derived) + 1, self.probe.suffix), "target": st.id, "args": pre[0]}
            if pre[1]:
                case["kwargs"] = pre[1]
            if with_this:
                case["this"] = pre[2]
            call_args = ([th] if with_this else []) + list(a)
            guard = fast_hooks.Guard(threading.get_ident())
            fast_hooks.guard = guard
            # The program has ended: from here the original runs in the pinned world, and the clock and every
            # random stream start again at the default pin before each call, so that its answers to boundary
            # inputs do not depend on when and where they are asked.
            fast_pin.install()
            t0 = perf()
            try:
                try:
                    result = self._call_limited(orig, call_args, kw, left())
                    case["dur_s"] = perf() - t0
                    enc = fast_wire.Encoder(max_bytes=self.max_bytes * 2)
                    (case["result"],) = enc.encode_many([result])
                    opaque_result = bool(enc.opaque)
                except TimeoutError:
                    return None
                except KeyboardInterrupt:
                    raise
                except BaseException as e:  # SystemExit and the like are answers too: the original raised
                    case["dur_s"] = perf() - t0
                    case["raised"] = {"type": _exception_name(e), "message": _text_of(e)}
                    opaque_result = False
            finally:
                fast_hooks.guard = None
            if guard.hit is not None:
                # It tried to change the world: this target is not pure after all, and the answer is not an answer.
                st.touched = True
                raise _EdgeStop()
            if opaque_result:
                return None
            try:
                after, _ = self._encode_inputs(a, kw, th, with_this)
                if fast_wire.dumps(after) != key:
                    return None
            except Exception:
                return None
            case["origin"] = "edge"
            derived.append(case)
            return case["dur_s"]

        try:
            grown = set()
            for case in cases:
                try:
                    dec = fast_wire.Decoder()
                    args = [dec.dec(v) for v in case["args"]]
                    kwargs = {k: dec.dec(v) for k, v in (case.get("kwargs") or {}).items()}
                    this = dec.dec(case["this"]) if with_this and "this" in case else None
                except Exception:
                    continue
                base = [_small(a) for a in args]
                for i in range(len(args)):
                    for e in _edges(base[i]):
                        if len(derived) >= EDGE_LIMIT or left() <= 0:
                            break
                        attempt(base[:i] + [e] + base[i + 1 :], kwargs, this)
                    if i in grown or _bigger(base[i], 4) is None or left() <= 0:
                        continue
                    grown.add(i)
                    took = attempt(base, kwargs, this)
                    if took is None:
                        continue
                    for factor in EDGE_GROW:
                        big = _bigger(base[i], factor)
                        if big is None or len(derived) >= EDGE_LIMIT or took * 16 > left() / 2:
                            break
                        took = attempt(base[:i] + [big] + base[i + 1 :], kwargs, this)
                        if took is None:
                            break
                for k in list(kwargs):
                    small = _small(kwargs[k])
                    for e in _edges(small):
                        if len(derived) >= EDGE_LIMIT or left() <= 0:
                            break
                        attempt(base, dict(kwargs, **{k: e}), this)
                if len(derived) >= EDGE_LIMIT or left() <= 0:
                    break
        except _EdgeStop:
            self.probe.notes.append("%s changed something outside while it was asked about boundary inputs: no more were tried" % st.id)
        finally:
            self.edge_cases_out.extend(derived)


class _EdgeStop(Exception):
    """A boundary-input call tried to change the world: stop asking this target."""


class _Discard(io.TextIOBase):
    """What the program's own prints go to while boundary inputs run: nowhere."""

    def writable(self):
        return True

    def write(self, text):
        return len(text)

    def flush(self):
        return None


class _Proxy:
    """Stands in for a target that is an object (``functools.lru_cache``, a click command): calling it
    records the call, every other attribute and method is the original's."""

    def __init__(self, call, original):
        d = self.__dict__
        d["_fa_call"] = call
        d["_fa_original"] = original
        d["_fa_target"] = getattr(call, "_fa_target", None)
        for name in ("__module__", "__name__", "__qualname__", "__doc__"):
            try:
                d[name] = getattr(original, name)
            except AttributeError:
                pass

    def __call__(self, *args, **kwargs):
        return self.__dict__["_fa_call"](*args, **kwargs)

    def __get__(self, obj, owner=None):
        if obj is None:
            return self
        return types.MethodType(self, obj)

    def __getattr__(self, name):
        return getattr(self.__dict__["_fa_original"], name)

    def __setattr__(self, name, value):
        setattr(self.__dict__["_fa_original"], name, value)

    def __delattr__(self, name):
        delattr(self.__dict__["_fa_original"], name)

    def __repr__(self):
        return repr(self.__dict__["_fa_original"])


def _is_array(v):
    np = sys.modules.get("numpy")
    return np is not None and isinstance(v, np.ndarray) and v.ndim >= 1


def _is_record(v):
    t = type(v)
    if isinstance(v, tuple) and isinstance(getattr(t, "_fields", None), tuple):
        return True
    return hasattr(t, "__dataclass_fields__") and not isinstance(v, type)


def _edges(v):
    """Inputs where a port and the original tend to part ways, of the same type as ``v``."""
    import math

    if isinstance(v, bool) or _is_record(v):
        return []
    if isinstance(v, int):
        return [x for x in dict.fromkeys((0, 1, -1, -v)) if x != v and not isinstance(x, bool)]
    if isinstance(v, float):
        return [x for x in (math.nan, math.inf, -math.inf, -0.0, 0.0, 1e308, 5e-324, -v) if not (x == v and math.copysign(1, x) == math.copysign(1, v))]
    if isinstance(v, str):
        mid = len(v) // 2
        out = [v[:mid] + _NON_ASCII[0] + v[mid:], v + _NON_ASCII[1], _NON_ASCII[2] + v, v + _NON_ASCII[3], "", v[:1], v + v]
        return [x for x in dict.fromkeys(out) if x != v]
    if isinstance(v, (bytes, bytearray)):
        kind = type(v)
        return [kind(), v + kind(b"\x00"), kind(b"\xff") + v, v[:1]]
    if _is_array(v):
        if v.ndim != 1 or v.dtype.kind not in "iuf" or not len(v):
            return []
        np = sys.modules["numpy"]
        out = [v[:0].copy()]
        for x in {"f": (math.nan, math.inf, -math.inf, -0.0), "i": (0, -1), "u": (0,)}[v.dtype.kind]:
            changed = v.copy()
            changed[0] = x
            out.append(changed)
        out.append(np.concatenate([v[:1], v]))
        return out
    if isinstance(v, (list, tuple)) and v:
        mk = (lambda items: tuple(items)) if isinstance(v, tuple) else (lambda items: list(items))
        out = [type(v)(), mk(v[:1]), mk(list(v) + [v[0]])]
        for e in _edges(v[0])[:4]:
            out.append(mk([e] + list(v[1:])))
        return out
    if isinstance(v, (set, frozenset)) and v:
        return [type(v)(), type(v)([next(iter(v))])]
    if isinstance(v, dict) and v:
        first = next(iter(v))
        return [{}, {first: v[first]}]
    return []


def _small(v):
    if _is_record(v):
        return v
    if isinstance(v, (list, tuple)) or _is_array(v):
        return v[:8]
    if isinstance(v, (str, bytes, bytearray)):
        return v[:64]
    return v


def _bigger(v, factor):
    """``v`` repeated ``factor`` times (None past EDGE_BIG items or characters)."""
    if _is_array(v):
        if not len(v) or len(v) * factor > EDGE_BIG:
            return None
        return sys.modules["numpy"].concatenate([v] * factor)
    if not isinstance(v, (list, tuple, str, bytes, bytearray)) or not v or len(v) * factor > EDGE_BIG or _is_record(v):
        return None
    return v * factor


# ----------------------------------------------------------------------------------------- start


def start(spec_path):
    """Read the spec file and start the probe. Returns the probe, or None when there is nothing to do."""
    global PROBE
    if PROBE is not None:
        return PROBE
    with _orig_open(spec_path, "r", encoding="utf-8") as fh:
        spec = json.load(fh)
    if not isinstance(spec, dict) or int(spec.get("version", 1)) > PROTOCOL_VERSION:
        return None
    if not spec.get("out_dir"):
        return None
    probe = Probe(spec)
    PROBE = probe
    probe.start()
    return probe


def record_test(test_id, duration_s, outcome, file=None):
    """Used by the pytest plugin: note one test's duration and outcome, and the file it is in."""
    probe = PROBE
    if probe is not None:
        probe.record_test(test_id, duration_s, outcome, file)
