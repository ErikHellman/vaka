"""AI agent and MCP server monitoring with OpenTelemetry GenAI spans.

Needs the ``otel`` extra (``pip install "vaka-sdk[otel]"``) and ``vaka.otel.setup()``, or any
OpenTelemetry tracer provider that exports to Vaka.

    import vaka.ai
    client = vaka.ai.instrument_anthropic(anthropic.Anthropic())   # messages.create
    client = vaka.ai.instrument_openai(openai.OpenAI())            # chat.completions / responses

    with vaka.ai.agent("support-triage", conversation_id=ticket.id):
        client.messages.create(model="claude-sonnet-4-5", max_tokens=1024, messages=msgs)
        with vaka.ai.tool("fetch_url"):
            page = fetch(url)      # an exception marks the tool call failed

Vaka turns these spans into agent runs, tool failures, token usage and cost. Prompt and
completion text is never recorded unless you pass ``capture_content=True``.
"""

from __future__ import annotations

import contextlib
import functools
import inspect
import json
from typing import Any, Callable, Dict, Iterator, List, Optional

CONTENT_MAX = 4000


def _trace() -> Any:
    try:
        from opentelemetry import trace
    except ImportError as e:  # pragma: no cover - depends on the environment
        raise ImportError('vaka.ai needs OpenTelemetry: pip install "vaka-sdk[otel]"') from e
    return trace


def _tracer() -> Any:
    from ._version import __version__

    return _trace().get_tracer("vaka-ai", __version__)


def _content(v: Any) -> str:
    if isinstance(v, str):
        s = v
    else:
        try:
            s = json.dumps(v, default=lambda o: getattr(o, "model_dump", lambda: str(o))())
        except Exception:
            s = str(v)
    return s[:CONTENT_MAX]


def _fail(span: Any, e: BaseException, error_type: Optional[str] = None) -> None:
    from opentelemetry.trace import Status, StatusCode

    span.set_attribute("error.type", error_type or type(e).__name__)
    span.record_exception(e)
    span.set_status(Status(StatusCode.ERROR, str(e)))


@contextlib.contextmanager
def _span(name: str, kind: str, attrs: Dict[str, Any]) -> Iterator[Any]:
    trace = _trace()
    k = getattr(trace.SpanKind, kind)
    with _tracer().start_as_current_span(name, kind=k, attributes={a: v for a, v in attrs.items() if v is not None}, record_exception=False, set_status_on_exception=False) as span:
        try:
            yield span
        except BaseException as e:
            _fail(span, e)
            raise


def record_usage(input_tokens: Optional[int] = None, output_tokens: Optional[int] = None, cached_tokens: Optional[int] = None, span: Any = None) -> None:
    """Set token usage on a span (the current one by default)."""
    span = span or _trace().get_current_span()
    if input_tokens is not None:
        span.set_attribute("gen_ai.usage.input_tokens", int(input_tokens))
    if output_tokens is not None:
        span.set_attribute("gen_ai.usage.output_tokens", int(output_tokens))
    if cached_tokens:
        span.set_attribute("gen_ai.usage.cache_read.input_tokens", int(cached_tokens))


@contextlib.contextmanager
def agent(name: str, *, id: Optional[str] = None, conversation_id: Optional[str] = None, attributes: Optional[Dict[str, Any]] = None) -> Iterator[Any]:
    """An agent run: one ``invoke_agent`` span; model and tool calls inside are its children."""
    attrs = {"gen_ai.operation.name": "invoke_agent", "gen_ai.agent.name": name, "gen_ai.agent.id": id, "gen_ai.conversation.id": conversation_id, **(attributes or {})}
    with _span(f"invoke_agent {name}", "INTERNAL", attrs) as s:
        yield s


@contextlib.contextmanager
def tool(name: str, *, call_id: Optional[str] = None, args: Any = None, capture_content: bool = False) -> Iterator[Any]:
    """A tool call: an ``execute_tool`` span. An exception marks it failed (``error.type``)."""
    attrs = {"gen_ai.operation.name": "execute_tool", "gen_ai.tool.name": name, "gen_ai.tool.call.id": call_id}
    if capture_content and args is not None:
        attrs["gen_ai.tool.call.arguments"] = _content(args)
    with _span(f"execute_tool {name}", "INTERNAL", attrs) as s:
        yield s


@contextlib.contextmanager
def llm(model: str, *, provider: Optional[str] = None, operation: str = "chat", input: Any = None, capture_content: bool = False) -> Iterator[Any]:
    """One model call. Set usage with ``record_usage`` or ``record_response(resp)`` inside."""
    attrs = {"gen_ai.operation.name": operation, "gen_ai.request.model": model, "gen_ai.provider.name": provider}
    if capture_content and input is not None:
        attrs["gen_ai.input.messages"] = _content(input)
    with _span(f"{operation} {model}", "CLIENT", attrs) as s:
        yield s


def _get(o: Any, k: str, default: Any = None) -> Any:
    if o is None:
        return default
    if isinstance(o, dict):
        return o.get(k, default)
    return getattr(o, k, default)


def read_response(r: Any) -> Dict[str, Any]:
    """Usage, model and finish reasons from an OpenAI (chat or responses) or Anthropic response."""
    out: Dict[str, Any] = {}
    model = _get(r, "model")
    if isinstance(model, str):
        out["model"] = model
    u = _get(r, "usage")
    if u is not None:
        if _get(u, "cache_read_input_tokens") is not None or _get(u, "cache_creation_input_tokens") is not None or (_get(r, "type") == "message" and _get(u, "input_tokens") is not None):
            cached = int(_get(u, "cache_read_input_tokens") or 0)
            out["usage"] = (int(_get(u, "input_tokens") or 0) + cached + int(_get(u, "cache_creation_input_tokens") or 0), int(_get(u, "output_tokens") or 0), cached)
        elif _get(u, "prompt_tokens") is not None or _get(u, "completion_tokens") is not None:
            out["usage"] = (int(_get(u, "prompt_tokens") or 0), int(_get(u, "completion_tokens") or 0), int(_get(_get(u, "prompt_tokens_details"), "cached_tokens") or 0))
        elif _get(u, "input_tokens") is not None or _get(u, "output_tokens") is not None:
            out["usage"] = (int(_get(u, "input_tokens") or 0), int(_get(u, "output_tokens") or 0), int(_get(_get(u, "input_tokens_details"), "cached_tokens") or 0))
    choices = _get(r, "choices")
    if isinstance(choices, list):
        out["finish_reasons"] = [f for f in (_get(c, "finish_reason") for c in choices) if f]
        out["output"] = [_get(c, "message") for c in choices]
    elif _get(r, "stop_reason"):
        out["finish_reasons"] = [_get(r, "stop_reason")]
        out["output"] = _get(r, "content")
    elif _get(r, "object") == "response" and _get(r, "status"):
        out["finish_reasons"] = [_get(r, "status")]
        out["output"] = _get(r, "output")
    return out


def record_response(r: Any, span: Any = None, capture_content: bool = False) -> None:
    """Record usage, response model and finish reasons of a provider response on a span."""
    span = span or _trace().get_current_span()
    x = read_response(r)
    if "model" in x:
        span.set_attribute("gen_ai.response.model", x["model"])
    if "usage" in x:
        record_usage(*x["usage"], span=span)
    if x.get("finish_reasons"):
        span.set_attribute("gen_ai.response.finish_reasons", [str(f) for f in x["finish_reasons"]])
    if capture_content and x.get("output") is not None:
        span.set_attribute("gen_ai.output.messages", _content(x["output"]))


class _Stream:
    """Wraps a provider stream: usage is collected from chunks and the span ends when it does."""

    def __init__(self, inner: Any, span: Any, capture_content: bool) -> None:
        self._inner = inner
        self._span = span
        self._done = False
        self._acc: Dict[str, Any] = {"model": None, "usage": None, "finish": []}

    def __getattr__(self, k: str) -> Any:
        return getattr(self._inner, k)

    def _observe(self, c: Any) -> None:
        a = self._acc
        t = _get(c, "type")
        if t == "message_start":
            m = _get(c, "message")
            a["model"] = _get(m, "model") or a["model"]
            x = read_response({"type": "message", "usage": _get(m, "usage")})
            a["usage"] = list(x.get("usage") or (0, 0, 0))
        elif t == "message_delta":
            out = _get(_get(c, "usage"), "output_tokens")
            if out is not None:
                a["usage"] = a["usage"] or [0, 0, 0]
                a["usage"][1] = int(out)
            sr = _get(_get(c, "delta"), "stop_reason")
            if sr:
                a["finish"] = [sr]
        elif t == "response.completed":
            x = read_response(_get(c, "response"))
            a["model"] = x.get("model") or a["model"]
            if "usage" in x:
                a["usage"] = list(x["usage"])
            a["finish"] = x.get("finish_reasons") or a["finish"]
        else:
            if isinstance(_get(c, "model"), str):
                a["model"] = _get(c, "model")
            for ch in _get(c, "choices") or []:
                if _get(ch, "finish_reason"):
                    a["finish"] = [_get(ch, "finish_reason")]
            if _get(c, "usage") is not None:
                x = read_response({"usage": _get(c, "usage")})
                if "usage" in x:
                    a["usage"] = list(x["usage"])

    def _end(self, e: Optional[BaseException] = None) -> None:
        if self._done:
            return
        self._done = True
        if e is not None:
            _fail(self._span, e)
        a = self._acc
        if a["model"]:
            self._span.set_attribute("gen_ai.response.model", a["model"])
        if a["usage"]:
            record_usage(*a["usage"], span=self._span)
        if a["finish"]:
            self._span.set_attribute("gen_ai.response.finish_reasons", a["finish"])
        self._span.end()

    def __iter__(self) -> Iterator[Any]:
        try:
            for c in self._inner:
                self._observe(c)
                yield c
        except BaseException as e:
            self._end(e)
            raise
        self._end()

    async def __aiter__(self) -> Any:
        try:
            async for c in self._inner:
                self._observe(c)
                yield c
        except BaseException as e:
            self._end(e)
            raise
        self._end()

    def __enter__(self) -> "_Stream":
        if hasattr(self._inner, "__enter__"):
            self._inner.__enter__()
        return self

    def __exit__(self, *exc: Any) -> Any:
        self._end()
        return self._inner.__exit__(*exc) if hasattr(self._inner, "__exit__") else None

    async def __aenter__(self) -> "_Stream":
        if hasattr(self._inner, "__aenter__"):
            await self._inner.__aenter__()
        return self

    async def __aexit__(self, *exc: Any) -> Any:
        self._end()
        return await self._inner.__aexit__(*exc) if hasattr(self._inner, "__aexit__") else None


def _wrap_create(obj: Any, provider: str, capture_content: bool) -> None:
    orig = getattr(obj, "create", None)
    if orig is None or getattr(orig, "__vaka__", False):
        return
    trace = _trace()

    def start(kwargs: Dict[str, Any]) -> Any:
        model = str(kwargs.get("model", "unknown"))
        attrs: Dict[str, Any] = {"gen_ai.operation.name": "chat", "gen_ai.provider.name": provider, "gen_ai.request.model": model}
        if isinstance(kwargs.get("max_tokens"), int):
            attrs["gen_ai.request.max_tokens"] = kwargs["max_tokens"]
        if isinstance(kwargs.get("temperature"), (int, float)):
            attrs["gen_ai.request.temperature"] = float(kwargs["temperature"])
        if capture_content:
            attrs["gen_ai.input.messages"] = _content(kwargs.get("messages", kwargs.get("input")))
        return _tracer().start_span(f"chat {model}", kind=trace.SpanKind.CLIENT, attributes=attrs)

    def finish(span: Any, kwargs: Dict[str, Any], r: Any) -> Any:
        if kwargs.get("stream"):
            return _Stream(r, span, capture_content)
        record_response(r, span, capture_content)
        span.end()
        return r

    if inspect.iscoroutinefunction(orig):

        @functools.wraps(orig)
        async def acreate(*args: Any, **kwargs: Any) -> Any:
            span = start(kwargs)
            try:
                with trace.use_span(span, end_on_exit=False):
                    r = await orig(*args, **kwargs)
            except BaseException as e:
                _fail(span, e)
                span.end()
                raise
            return finish(span, kwargs, r)

        wrapped: Callable[..., Any] = acreate
    else:

        @functools.wraps(orig)
        def create(*args: Any, **kwargs: Any) -> Any:
            span = start(kwargs)
            try:
                with trace.use_span(span, end_on_exit=False):
                    r = orig(*args, **kwargs)
            except BaseException as e:
                _fail(span, e)
                span.end()
                raise
            return finish(span, kwargs, r)

        wrapped = create
    wrapped.__vaka__ = True  # type: ignore[attr-defined]
    setattr(obj, "create", wrapped)


def instrument_openai(client: Any, *, provider: str = "openai", capture_content: bool = False) -> Any:
    """Trace ``chat.completions.create`` and ``responses.create`` of an OpenAI (or compatible,
    sync or async) client. For streamed chat completions pass
    ``stream_options={"include_usage": True}`` to get token counts. Returns the client."""
    chat = getattr(getattr(client, "chat", None), "completions", None)
    if chat is not None:
        _wrap_create(chat, provider, capture_content)
    if getattr(client, "responses", None) is not None:
        _wrap_create(client.responses, provider, capture_content)
    return client


def instrument_anthropic(client: Any, *, capture_content: bool = False) -> Any:
    """Trace ``messages.create`` of an Anthropic client (sync or async, streams too). Returns it."""
    if getattr(client, "messages", None) is not None:
        _wrap_create(client.messages, "anthropic", capture_content)
    beta = getattr(client, "beta", None)
    if beta is not None and getattr(beta, "messages", None) is not None:
        _wrap_create(beta.messages, "anthropic", capture_content)
    return client


def _mcp_attrs(method: str, target: Optional[str], session_id: Optional[str]) -> Dict[str, Any]:
    attrs: Dict[str, Any] = {"mcp.method.name": method, "mcp.session.id": session_id}
    if method == "tools/call" and target:
        attrs["gen_ai.operation.name"] = "execute_tool"
        attrs["gen_ai.tool.name"] = target
    elif method == "resources/read" and target:
        attrs["mcp.resource.uri"] = target
    elif method == "prompts/get" and target:
        attrs["gen_ai.prompt.name"] = target
    return attrs


@contextlib.contextmanager
def mcp_request(method: str, target: Optional[str] = None, *, session_id: Optional[str] = None) -> Iterator[Any]:
    """A server span for one MCP request, for servers without a supported framework. Call
    ``mark_tool_error()`` inside when a tool returns ``isError``."""
    name = f"{method} {target}" if target else method
    with _span(name, "SERVER", _mcp_attrs(method, target, session_id)) as s:
        yield s


def mark_tool_error(span: Any = None, error_type: str = "tool_error") -> None:
    """Mark the current (or given) tool span as failed without an exception."""
    from opentelemetry.trace import Status, StatusCode

    span = span or _trace().get_current_span()
    span.set_attribute("error.type", error_type)
    span.set_status(Status(StatusCode.ERROR))


def mcp_tool(name: Optional[str] = None, *, capture_content: bool = False) -> Callable[[Callable[..., Any]], Callable[..., Any]]:
    """Decorator for an MCP tool function (FastMCP or any framework): each call is a
    ``tools/call`` server span. Put it under the framework's ``@mcp.tool()`` decorator."""

    def deco(fn: Callable[..., Any]) -> Callable[..., Any]:
        tool_name = name or fn.__name__

        def check(r: Any, span: Any) -> Any:
            if _get(r, "isError") is True or _get(r, "is_error") is True:
                mark_tool_error(span)
            if capture_content and r is not None:
                span.set_attribute("gen_ai.tool.call.result", _content(r))
            return r

        if inspect.iscoroutinefunction(fn):

            @functools.wraps(fn)
            async def awrapper(*args: Any, **kwargs: Any) -> Any:
                with mcp_request("tools/call", tool_name) as span:
                    if capture_content and kwargs:
                        span.set_attribute("gen_ai.tool.call.arguments", _content({k: v for k, v in kwargs.items() if k != "ctx"}))
                    return check(await fn(*args, **kwargs), span)

            return awrapper

        @functools.wraps(fn)
        def wrapper(*args: Any, **kwargs: Any) -> Any:
            with mcp_request("tools/call", tool_name) as span:
                if capture_content and kwargs:
                    span.set_attribute("gen_ai.tool.call.arguments", _content({k: v for k, v in kwargs.items() if k != "ctx"}))
                return check(fn(*args, **kwargs), span)

        return wrapper

    return deco


__all__: List[str] = [
    "agent",
    "tool",
    "llm",
    "record_usage",
    "record_response",
    "read_response",
    "instrument_openai",
    "instrument_anthropic",
    "mcp_request",
    "mcp_tool",
    "mark_tool_error",
]
