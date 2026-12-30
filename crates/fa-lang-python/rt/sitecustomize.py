"""fast-anything: starts the probe in every Python process that fast-anything watches.

fast-anything puts the folder with this file first on PYTHONPATH and sets FAST_PROBE_SPEC. Without that
variable this file does nothing but run the sitecustomize it hides (a virtual environment may have one).
It never raises into the program: a probe that cannot start leaves the program alone.
"""

import os
import sys
import time

# Loading the probe takes a while that is not the program's.
FAST_PROBE_BEGAN = time.time()


def _fast_anything_start():
    spec = os.environ.get("FAST_PROBE_SPEC")
    if not spec:
        return
    try:
        # For the chain below: loaded before the probe watches, or they would look like the program's.
        import importlib.util  # noqa: F401
        import warnings  # noqa: F401

        import fast_probe

        fast_probe.start(spec)
    except BaseException:  # the program matters more than the measurement
        pass


def _fast_anything_chain():
    """Run the sitecustomize this one hides, if there is one further along sys.path."""
    try:
        from importlib.machinery import PathFinder
        from importlib.util import module_from_spec

        here = os.path.normcase(os.path.dirname(os.path.abspath(__file__)))
        rest = [p for p in sys.path if os.path.normcase(os.path.abspath(p or ".")) != here]
        found = PathFinder.find_spec("sitecustomize", rest)
        if found is not None and found.loader is not None:
            found.loader.exec_module(module_from_spec(found))
    except ImportError:
        pass
    except Exception as e:  # what Python itself does when a sitecustomize fails
        try:
            sys.stderr.write("Error in sitecustomize; set PYTHONVERBOSE for traceback:\n%s: %s\n" % (type(e).__name__, e))
        except Exception:
            pass


_fast_anything_start()
_fast_anything_chain()
