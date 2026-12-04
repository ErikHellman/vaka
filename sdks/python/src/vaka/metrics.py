"""Custom metrics: counters, gauges, distributions and sets.

    import vaka
    vaka.metrics.count("checkout.completed", tags={"region": "eu"})
    vaka.metrics.gauge("queue.depth", 42)
    vaka.metrics.distribution("db.query", 12.5, unit="millisecond")
    vaka.metrics.set("active.accounts", account_id)
    with vaka.metrics.timing("report.render"):
        render()

Values are aggregated in memory, one series per (kind, name, unit, tags), and sent as ``metric``
items every ``metrics_flush_interval`` seconds (default 10) and on ``vaka.flush()`` /
``vaka.shutdown()``. Counters add up, gauges keep count/sum/min/max/last, distributions keep
count/sum/min/max plus up to 1000 samples (reservoir sampled) for percentiles, sets keep up to
1000 unique members. Without ``vaka.init`` every call is a no-op. Wire format:
https://vaka.hellsoft.se/docs/metrics
"""

from __future__ import annotations

import builtins
import functools
import inspect
import json
import math
import random
import re
import threading
import time
from datetime import datetime, timezone
from typing import Any, Callable, Dict, List, Mapping, Optional, Tuple, TypeVar, Union

MAX_SAMPLES = 1000
MAX_KEYS = 2000
_NAME = re.compile(r"^[A-Za-z0-9_.\-/:]{1,200}$")

Tags = Mapping[str, Any]
F = TypeVar("F", bound=Callable[..., Any])


class _Entry:
    __slots__ = ("kind", "name", "unit", "tags", "count", "sum", "min", "max", "last", "values", "offered", "members", "trace_id")

    def __init__(self, kind: str, name: str, unit: Optional[str], tags: Optional[Dict[str, str]]) -> None:
        self.kind = kind
        self.name = name
        self.unit = unit
        self.tags = tags
        self.count = 0
        self.sum = 0.0
        self.min = math.inf
        self.max = -math.inf
        self.last = 0.0
        self.values: List[float] = []
        self.offered = 0
        self.members: Dict[str, None] = {}  # insertion-ordered set
        self.trace_id: Optional[str] = None


class Aggregator:
    """Thread-safe in-memory buffer of metric series. Used by the client; not public API."""

    def __init__(self, log: Callable[[str], None]) -> None:
        self._log = log
        self._lock = threading.Lock()
        self._entries: Dict[Tuple[Any, ...], _Entry] = {}
        self._warned = False

    def add(
        self,
        kind: str,
        name: str,
        value: Union[int, float, str],
        tags: Optional[Tags] = None,
        unit: Optional[str] = None,
        trace_id: Optional[str] = None,
    ) -> None:
        if not isinstance(name, str) or not _NAME.match(name):
            self._warn(f"metric name {json.dumps(name, default=str)} is invalid (1-200 of letters, digits, _ . - / :); dropped")
            return
        n = 0.0
        if kind != "set":
            try:
                n = float(value)
            except (TypeError, ValueError):
                return
            if isinstance(value, bool) or not math.isfinite(n):
                return
        norm = _norm_tags(tags)
        key = (kind, name, unit or "", tuple(norm.items()) if norm else ())
        with self._lock:
            e = self._entries.get(key)
            if e is None:
                if len(self._entries) >= MAX_KEYS:
                    self._warn_locked(f"more than {MAX_KEYS} metric series buffered; dropping new ones until the next flush")
                    return
                e = _Entry(kind, name, unit or None, norm)
                self._entries[key] = e
            if trace_id:
                e.trace_id = trace_id
            e.count += 1
            if kind == "set":
                if len(e.members) < MAX_SAMPLES:
                    e.members[_member_str(value)] = None
                return
            e.sum += n
            e.min = min(e.min, n)
            e.max = max(e.max, n)
            e.last = n
            if kind == "distribution":
                e.offered += 1
                if len(e.values) < MAX_SAMPLES:
                    e.values.append(n)
                else:
                    j = random.randrange(e.offered)
                    if j < MAX_SAMPLES:
                        e.values[j] = n

    def __len__(self) -> int:
        return len(self._entries)

    def drain(self, release: Optional[str], environment: Optional[str]) -> List[Dict[str, Any]]:
        """Take everything buffered as ingest items (timestamp = now)."""
        with self._lock:
            entries, self._entries = self._entries, {}
        ts = datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")
        out: List[Dict[str, Any]] = []
        for e in entries.values():
            item: Dict[str, Any] = {"type": "metric", "name": e.name, "kind": e.kind, "timestamp": ts}
            if release:
                item["release"] = release
            if environment:
                item["environment"] = environment
            if e.unit:
                item["unit"] = e.unit
            if e.tags:
                item["tags"] = e.tags
            if e.trace_id:
                item["trace_id"] = e.trace_id
            if e.kind == "counter":
                item["value"] = _num(e.sum)
            elif e.kind == "gauge":
                item.update(value=_num(e.last), count=e.count, sum=_num(e.sum), min=_num(e.min), max=_num(e.max))
            elif e.kind == "distribution":
                item.update(values=[_num(v) for v in e.values], count=e.count, sum=_num(e.sum), min=_num(e.min), max=_num(e.max))
            else:
                item["values"] = list(e.members)
            out.append(item)
        return out

    def _warn(self, msg: str) -> None:
        with self._lock:
            self._warn_locked(msg)

    def _warn_locked(self, msg: str) -> None:
        if self._warned:
            return
        self._warned = True
        self._log(msg)


def _num(v: float) -> Union[int, float]:
    """Send whole numbers as ints (3, not 3.0)."""
    return int(v) if v.is_integer() and abs(v) < 2**53 else v


def _member_str(v: Any) -> str:
    if isinstance(v, float) and v.is_integer():
        return str(int(v))
    return str(v)


def _norm_tags(tags: Optional[Tags]) -> Optional[Dict[str, str]]:
    if not tags:
        return None
    keys = sorted(builtins.str(k) for k, v in tags.items() if v is not None)[:20]
    if not keys:
        return None
    src = {builtins.str(k): v for k, v in tags.items()}
    out: Dict[str, str] = {}
    for k in keys:
        v = src[k]
        if isinstance(v, bool):
            v = "true" if v else "false"
        out[k] = builtins.str(v)[:200]
    return out


# ----- public API --------------------------------------------------------------------------


def _record(kind: str, name: str, value: Union[int, float, str], tags: Optional[Tags], unit: Optional[str]) -> None:
    from . import _api
    from ._client import _otel_trace_id, current_scope

    c = _api.get_client()
    if c is None or c.metrics is None:
        return
    trace_id = current_scope().trace_id or _otel_trace_id()
    c.metrics.add(kind, name, value, tags, unit, trace_id)


def count(name: str, value: float = 1, *, tags: Optional[Tags] = None, unit: Optional[str] = None) -> None:
    """Add ``value`` (default 1) to a counter.

    ``tags``: up to 20, low-cardinality values only (no user ids or raw URLs).
    """
    _record("counter", name, value, tags, unit)


def gauge(name: str, value: float, *, tags: Optional[Tags] = None, unit: Optional[str] = None) -> None:
    """Record the current value of something (queue depth, memory, connections)."""
    _record("gauge", name, value, tags, unit)


def distribution(name: str, value: float, *, tags: Optional[Tags] = None, unit: Optional[str] = None) -> None:
    """Record one sample of a distribution (latency, size); percentiles are computed server-side.

    ``unit``: e.g. ``millisecond``, ``second``, ``byte``, ``percent``.
    """
    _record("distribution", name, value, tags, unit)


def set(name: str, value: Union[str, int], *, tags: Optional[Tags] = None, unit: Optional[str] = None) -> None:
    """Count unique members (account ids, tenants). Members are hashed by Vaka, never stored."""
    _record("set", name, value, tags, unit)


class timing:
    """Record how long a block or function takes, in milliseconds, as a distribution.

        with vaka.metrics.timing("report.render", tags={"format": "pdf"}):
            render()

        @vaka.metrics.timing("job.run")
        def run(): ...

    Works on ``async def`` functions too. The duration is recorded even when the block raises.
    """

    def __init__(self, name: str, *, tags: Optional[Tags] = None) -> None:
        self.name = name
        self.tags = tags
        self._t0 = 0.0

    def _record(self, t0: float) -> None:
        distribution(self.name, (time.perf_counter() - t0) * 1000.0, tags=self.tags, unit="millisecond")

    def __enter__(self) -> "timing":
        self._t0 = time.perf_counter()
        return self

    def __exit__(self, *exc: Any) -> None:
        self._record(self._t0)

    def __call__(self, fn: F) -> F:
        if inspect.iscoroutinefunction(fn):

            @functools.wraps(fn)
            async def async_wrapper(*args: Any, **kwargs: Any) -> Any:
                t0 = time.perf_counter()
                try:
                    return await fn(*args, **kwargs)
                finally:
                    self._record(t0)

            return async_wrapper  # type: ignore[return-value]

        @functools.wraps(fn)
        def wrapper(*args: Any, **kwargs: Any) -> Any:
            t0 = time.perf_counter()
            try:
                return fn(*args, **kwargs)
            finally:
                self._record(t0)

        return wrapper  # type: ignore[return-value]


__all__ = ["count", "gauge", "distribution", "set", "timing"]
