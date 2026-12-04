# AI agents and MCP servers

Vaka monitors AI agents and the MCP servers they call from ordinary spans: anything that emits the
[OpenTelemetry GenAI semantic conventions](https://opentelemetry.io/docs/specs/semconv/gen-ai/)
(`gen_ai.*` attributes) or the MCP conventions (`mcp.method.name`, `mcp.session.id`) shows up as
agent runs, model calls, tool calls, token usage, cost and MCP traffic. Send them over
[OTLP](opentelemetry.md) or as [span items](performance.md); no special endpoint is needed.

| Question | MCP tool | REST |
| --- | --- | --- |
| What did my agents do, and what did it cost? | `agent_runs` | `GET /api/v1/projects/{p}/agents/runs` |
| What happened in this run? | `get_agent_run` | `GET /api/v1/projects/{p}/agents/runs/{trace_id}` |
| Which tools fail or are slow? | `tool_failures` | `GET /api/v1/projects/{p}/agents/tools` |
| Tokens and spend by model, agent or release | `llm_usage` | `GET /api/v1/projects/{p}/agents/usage` |
| How is my MCP server doing? | `mcp_server_summary` | `GET /api/v1/projects/{p}/agents/mcp` |
| Prices and prompt capture | `get_ai_settings`, `update_ai_settings` | `GET`/`PATCH /api/v1/projects/{p}/agents/settings` |

All tools take `project`, `since` (default 24h), `until`, `environment`, `release` and `service`.

## What Vaka reads from spans

| Column | Attributes (first one present wins) |
| --- | --- |
| operation | `gen_ai.operation.name` (`chat`, `text_completion`, `embeddings`, `invoke_agent`, `execute_tool`, ...); `chat` when only a model is set |
| provider | `gen_ai.provider.name`, `gen_ai.system` |
| model | `gen_ai.response.model`, `gen_ai.request.model` |
| input / output tokens | `gen_ai.usage.input_tokens` / `gen_ai.usage.output_tokens` (also the older `prompt_tokens` / `completion_tokens`) |
| cached input tokens | `gen_ai.usage.cache_read.input_tokens`, `gen_ai.usage.cache_read_input_tokens` |
| tool | `gen_ai.tool.name` (for MCP `tools/call`, the span name's target too) |
| agent | `gen_ai.agent.name`, `gen_ai.agent.id` |
| conversation | `gen_ai.conversation.id` |
| MCP method, target, session | `mcp.method.name` (or `rpc.system=mcp` + `rpc.method`), tool name / `mcp.resource.uri` / `gen_ai.prompt.name`, `mcp.session.id` |

OpenLLMetry (`llm.usage.*`) and Vercel AI SDK (`ai.usage.*`, `ai.model.id`) names work too. Spans
without an op get `gen_ai.<operation>`, or `mcp.server` / `mcp.client` for MCP spans. A span with
`error.type` set counts as an error, which is how MCP tool results with `isError: true` are usually
reported.

Input tokens should include cached tokens, as the GenAI conventions say. Vaka's SDK helpers
normalize providers that report them separately.

## Runs

A run is one trace that contains at least one model call or `invoke_agent` span. `agent_runs`
returns, per run: start, duration, agent names, conversation id, models, number of model calls,
tool calls and tool errors, input/output/cached tokens and cost. Token totals come from model-call
spans; when a run only has usage on its `invoke_agent` span, that is used instead (so nothing is
counted twice). Filter by `agent`, `model`, `tool` or `conversation`; `errors_only=true`; sort by
`recent`, `cost`, `tokens`, `duration`, `errors` or `tool_calls`.

`get_agent_run` turns the trace into a transcript an agent can read:

```text
+0 ms agent triage, 5.0 s
  +10 ms chat claude-sonnet-4-5: 1000 in / 200 out tokens (400 cached), 1.5 s
  +1.6 s tool search_docs, 300 ms
  +2.0 s tool fetch_url, 2.0 s [error: timeout]
  +4.1 s chat claude-sonnet-4-5: 1500 in / 100 out tokens, finish end_turn, 800 ms
```

plus structured `steps`, totals and errors reported in the same trace. Plain spans inside a run
(HTTP calls, queries) are counted in `other_spans`; `get_trace` shows the full span tree.

## Cost

Cost is computed when you query, from a price table in USD per million tokens:

```json
{"claude-sonnet-4-5": {"input": 3, "output": 15, "cached_input": 0.3}, "gpt-5": {"input": 1.25, "output": 10}}
```

Set it per project with `update_ai_settings` (`prices` replaces the project's table) or for the
whole instance with the `VAKA_AI_PRICES` environment variable (same JSON); project prices win. A
name matches a model exactly or as a prefix, so `claude-sonnet-4-5` also prices
`claude-sonnet-4-5-20250929`. `cached_input` defaults to `input`. Vaka ships no prices, because they
change; models without one count as $0 and are listed in `pricing_note`. Because cost is computed at
query time, changing prices also changes past numbers.

## Prompts and completions

Prompt, completion, system instruction and tool argument/result attributes (`gen_ai.input.messages`,
`gen_ai.output.messages`, `gen_ai.prompt.*`, `gen_ai.completion.*`, `gen_ai.system_instructions`,
`gen_ai.tool.call.arguments`, `gen_ai.tool.call.result`, OpenLLMetry and Vercel AI SDK equivalents)
are **dropped at ingest** by default. An admin can turn on `capture_content` for a project; then
they are kept, scrubbed like error payloads (secrets, card numbers, email addresses) and cut at 4000
characters per attribute, and `get_agent_run` shows them under each step's `content`. Vaka's SDK
helpers don't send content unless you ask them to.

Spans follow the project's retention and `delete_user_data` (when they carry a user id).

## MCP servers

Instrument your MCP server's request handlers (Vaka's Node and Python helpers do this, as do OTel
instrumentations that follow the MCP conventions) and `mcp_server_summary` shows, per method and
tool / resource / prompt: calls, errors, error rate, p50/p95 latency, distinct sessions and the most
common error types. `side=client` shows calls your agents make to MCP servers instead.

## Alerts

Two [alert](alerts.md) triggers watch agents:

- `ai_spend`: model cost in the last 24 hours reaches `threshold` USD (or tokens, with
  `filters.unit = "tokens"`). Once per project per day.
- `tool_error_rate`: a tool fails in at least `threshold` percent of its calls in the last hour
  (`filters.min_calls`, default 10; `filters.tool` glob). Once per tool per day. The payload has
  `example_trace_id` for `get_agent_run`.

```json
{"project": "support-bot", "trigger": "tool_error_rate", "threshold": 25, "channel": "slack", "target": "https://hooks.slack.com/...", "filters": {"min_calls": 20}}
```

`test_alert_rule` sends the current numbers even below the threshold.

## Examples

- "Which agent runs failed in the last hour, and why?" → `agent_runs` with `errors_only=true` →
  `get_agent_run`.
- "What did we spend on models this week, per agent?" → `llm_usage` with `since=7d`,
  `group_by=agent`, `interval=day`.
- "Which tools fail most?" → `tool_failures`, then `get_agent_run` on `example_trace_id`.
- "Is the MCP server healthy?" → `mcp_server_summary`.
