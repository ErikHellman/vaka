import asyncio

import pytest

pytest.importorskip("opentelemetry.sdk")

from opentelemetry.sdk.trace import TracerProvider  # noqa: E402
from opentelemetry.sdk.trace.export import SimpleSpanProcessor  # noqa: E402
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter  # noqa: E402

import vaka.ai as ai  # noqa: E402


@pytest.fixture
def spans(monkeypatch):
    exp = InMemorySpanExporter()
    tp = TracerProvider()
    tp.add_span_processor(SimpleSpanProcessor(exp))
    monkeypatch.setattr(ai, "_tracer", lambda: tp.get_tracer("t"))
    return exp


def by_name(exp, name):
    return next(s for s in exp.get_finished_spans() if s.name == name)


class Obj:
    def __init__(self, **kw):
        self.__dict__.update(kw)


def test_agent_tool_and_anthropic(spans):
    class Messages:
        def create(self, **kw):
            return Obj(type="message", model="claude-x-1", stop_reason="end_turn", content=[],
                       usage=Obj(input_tokens=100, output_tokens=20, cache_read_input_tokens=400, cache_creation_input_tokens=None))

    client = ai.instrument_anthropic(Obj(messages=Messages()))
    with ai.agent("triage", conversation_id="c1"):
        client.messages.create(model="claude-x", max_tokens=100, messages=[{"role": "user", "content": "secret"}])
        with ai.tool("search"):
            pass
        with pytest.raises(TimeoutError):
            with ai.tool("fetch"):
                raise TimeoutError("slow")
    agent = by_name(spans, "invoke_agent triage")
    chat = by_name(spans, "chat claude-x")
    assert chat.parent.span_id == agent.context.span_id
    assert agent.attributes["gen_ai.conversation.id"] == "c1"
    assert chat.attributes["gen_ai.usage.input_tokens"] == 500
    assert chat.attributes["gen_ai.usage.cache_read.input_tokens"] == 400
    assert chat.attributes["gen_ai.response.model"] == "claude-x-1"
    assert tuple(chat.attributes["gen_ai.response.finish_reasons"]) == ("end_turn",)
    assert "gen_ai.input.messages" not in chat.attributes
    assert by_name(spans, "execute_tool fetch").attributes["error.type"] == "TimeoutError"


def test_openai_sync_async_and_stream(spans):
    class Completions:
        def create(self, **kw):
            if kw.get("stream"):
                return iter([{"model": "gpt-x", "choices": [{"finish_reason": "stop"}]},
                             {"model": "gpt-x", "choices": [], "usage": {"prompt_tokens": 7, "completion_tokens": 3, "prompt_tokens_details": {"cached_tokens": 2}}}])
            return {"model": "gpt-x", "choices": [{"finish_reason": "stop", "message": {"content": "x"}}], "usage": {"prompt_tokens": 10, "completion_tokens": 5}}

    class Responses:
        async def create(self, **kw):
            return {"object": "response", "status": "completed", "model": "gpt-r", "usage": {"input_tokens": 4, "output_tokens": 6, "input_tokens_details": {"cached_tokens": 1}}}

    client = ai.instrument_openai(Obj(chat=Obj(completions=Completions()), responses=Responses()), capture_content=True)
    client.chat.completions.create(model="gpt-x", messages=[{"role": "user", "content": "q"}])
    asyncio.run(client.responses.create(model="gpt-r", input="q"))
    for _ in client.chat.completions.create(model="gpt-x", stream=True, messages=[]):
        pass
    a, b, c = spans.get_finished_spans()
    assert a.attributes["gen_ai.usage.input_tokens"] == 10
    assert '"q"' in a.attributes["gen_ai.input.messages"]
    assert b.attributes["gen_ai.usage.cache_read.input_tokens"] == 1
    assert (c.attributes["gen_ai.usage.input_tokens"], c.attributes["gen_ai.usage.output_tokens"], c.attributes["gen_ai.usage.cache_read.input_tokens"]) == (7, 3, 2)


def test_mcp_tool_decorator(spans):
    @ai.mcp_tool()
    def get_weather(city: str):
        return {"content": [], "isError": city == "nowhere"}

    @ai.mcp_tool("lookup")
    async def lookup(q: str):
        return "ok"

    get_weather(city="Malmö")
    get_weather(city="nowhere")
    asyncio.run(lookup(q="x"))
    ok, bad, lk = spans.get_finished_spans()
    assert ok.name == "tools/call get_weather"
    assert ok.attributes["mcp.method.name"] == "tools/call"
    assert ok.attributes["gen_ai.tool.name"] == "get_weather"
    assert "error.type" not in ok.attributes
    assert bad.attributes["error.type"] == "tool_error"
    assert lk.name == "tools/call lookup"
    with ai.mcp_request("resources/read", "file:///a", session_id="s1"):
        pass
    r = spans.get_finished_spans()[-1]
    assert (r.attributes["mcp.resource.uri"], r.attributes["mcp.session.id"]) == ("file:///a", "s1")
