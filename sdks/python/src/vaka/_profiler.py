"""Sampling profiler: a daemon thread reads every thread's Python stack ``1 / interval`` times a
second and sends folded samples to ``POST /ingest/v1/profiles`` every ``chunk`` seconds.

Samples are wall-clock time per thread; threads idle in common waits (``threading`` locks,
``selectors``, ``queue.get``) are skipped. A sample is tied to a trace when exactly one root
(or server) OpenTelemetry span is running on that thread (see ``vaka.otel``).
"""

from __future__ import annotations

import os
import sys
import threading
import time
import uuid
from typing import Any, Dict, List, Optional, Tuple

from . import _stack
from ._transport import post_json

MAX_DEPTH = 128

# Leaf frames of threads that are waiting, not working: (file name suffix, function names).
_IDLE = (
    ("threading.py", {"wait", "_wait_for_tstate_lock", "join", "acquire"}),
    ("selectors.py", {"select"}),
    ("queue.py", {"get"}),
    ("socketserver.py", {"serve_forever"}),
    ("asyncio" + os.sep + "base_events.py", {"_run_once", "select"}),
    ("concurrent" + os.sep + "futures" + os.sep + "thread.py", {"_worker"}),
)

_spans_lock = threading.Lock()
# thread ident -> running root spans as (trace_id, span_id)
_thread_spans: Dict[int, List[Tuple[str, str]]] = {}
_active = False


def span_started(trace_id: str, span_id: str) -> None:
    if not _active:
        return
    ident = threading.get_ident()
    with _spans_lock:
        _thread_spans.setdefault(ident, []).append((trace_id, span_id))


def span_ended(span_id: str) -> None:
    if not _active:
        return
    with _spans_lock:
        for ident, spans in list(_thread_spans.items()):
            for i, s in enumerate(spans):
                if s[1] == span_id:
                    del spans[i]
                    if not spans:
                        del _thread_spans[ident]
                    return


def _is_idle(code: Any) -> bool:
    name = code.co_name
    fn = code.co_filename
    for suffix, funcs in _IDLE:
        if name in funcs and fn.endswith(suffix):
            return True
    return False


class Profiler:
    def __init__(self, client: Any, interval: float = 0.01, chunk: float = 30.0) -> None:
        self.client = client
        self.interval = max(0.001, interval)
        self.chunk = max(0.05, chunk)
        self._stop = threading.Event()
        self._thread: Optional[threading.Thread] = None
        self._reset()

    def _reset(self) -> None:
        self.frames: List[Dict[str, Any]] = []
        self.frame_idx: Dict[Tuple[str, str, int], int] = {}
        self.stacks: List[List[int]] = []
        self.stack_idx: Dict[Tuple[int, ...], int] = {}
        self.samples: Dict[Tuple[int, int, str, str], List[float]] = {}  # -> [count, first elapsed ms]
        self.thread_names: Dict[str, Dict[str, str]] = {}
        self.started = time.time()
        self.started_mono = time.monotonic()

    def start(self) -> None:
        global _active
        _active = True
        self._thread = threading.Thread(target=self._run, name="vaka-profiler", daemon=True)
        self._thread.start()

    def stop(self, timeout: float = 2.0) -> None:
        global _active
        self._stop.set()
        if self._thread is not None:
            self._thread.join(timeout)
        _active = False
        with _spans_lock:
            _thread_spans.clear()

    def _frame(self, f: Any) -> int:
        code = f.f_code
        key = (code.co_filename, getattr(code, "co_qualname", code.co_name), f.f_lineno)
        i = self.frame_idx.get(key)
        if i is None:
            i = len(self.frames)
            self.frame_idx[key] = i
            module = f.f_globals.get("__name__") if f.f_globals else None
            abs_path = code.co_filename
            d: Dict[str, Any] = {
                "function": key[1],
                "module": module,
                "filename": _stack._relative(abs_path) if not abs_path.startswith("<") else abs_path,
                "abs_path": abs_path,
                "lineno": f.f_lineno,
                "in_app": self.client.in_app(module, abs_path),
            }
            self.frames.append(d)
        return i

    def sample(self) -> None:
        me = threading.get_ident()
        names = {t.ident: t.name for t in threading.enumerate()}
        with _spans_lock:
            spans = {k: list(v) for k, v in _thread_spans.items()}
        elapsed = (time.monotonic() - self.started_mono) * 1000.0
        for ident, frame in sys._current_frames().items():
            if ident == me or frame is None:
                continue
            name = names.get(ident, "")
            if name.startswith("vaka"):
                continue
            if _is_idle(frame.f_code):
                continue
            ids: List[int] = []
            f = frame
            while f is not None and len(ids) < MAX_DEPTH:
                ids.append(self._frame(f))
                f = f.f_back
            key = tuple(ids)
            sid = self.stack_idx.get(key)
            if sid is None:
                sid = len(self.stacks)
                self.stack_idx[key] = sid
                self.stacks.append(ids)
            running = spans.get(ident, [])
            trace_id, span_id = running[0] if len(running) == 1 else ("", "")
            k = (sid, ident, trace_id, span_id)
            s = self.samples.get(k)
            if s is None:
                self.samples[k] = [1, elapsed]
            else:
                s[0] += 1
            self.thread_names[str(ident)] = {"name": name or str(ident)}

    def item(self) -> Optional[Dict[str, Any]]:
        if not self.samples:
            return None
        o = self.client.options
        samples = []
        for (sid, ident, trace_id, span_id), (count, first) in self.samples.items():
            s: Dict[str, Any] = {"stack_id": sid, "thread_id": str(ident), "count": int(count), "elapsed_ms": round(first, 1)}
            if trace_id:
                s["trace_id"] = trace_id
                s["span_id"] = span_id
            samples.append(s)
        item: Dict[str, Any] = {
            "type": "profile",
            "profile_id": uuid.uuid4().hex,
            "timestamp": self.started,
            "interval_ms": self.interval * 1000.0,
            "platform": "python",
            "environment": o.environment,
            "frames": self.frames,
            "stacks": self.stacks,
            "samples": samples,
            "threads": self.thread_names,
        }
        if o.release:
            item["release"] = o.release
        if o.service:
            item["service"] = o.service
        return item

    def send(self) -> None:
        item = self.item()
        self._reset()
        if item is None or self.client.closed:
            return
        o = self.client.options
        try:
            status, text = post_json(o.endpoint + "/ingest/v1/profiles", o.key, item, timeout=15.0)
            if status >= 300:
                self.client.log(f"profile dropped ({status}): {text[:200]}")
            else:
                self.client.log(f"sent profile ({len(item['samples'])} samples)")
        except Exception as e:  # network errors: drop this chunk
            self.client.log(f"profile send failed: {e!r}")

    def _run(self) -> None:
        next_send = time.monotonic() + self.chunk
        while not self._stop.is_set():
            t0 = time.monotonic()
            try:
                self.sample()
            except Exception as e:  # pragma: no cover - never break the app
                self.client.log(f"profiler sample failed: {e!r}")
            if t0 >= next_send:
                self.send()
                next_send = time.monotonic() + self.chunk
            self._stop.wait(max(0.0, self.interval - (time.monotonic() - t0)))
        self.send()
