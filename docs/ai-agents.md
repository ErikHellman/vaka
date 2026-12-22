# AI agents and MCP servers

Vaka monitors AI agents and the MCP servers that they call. It uses ordinary spans. Spans that
follow the [OpenTelemetry GenAI semantic conventions](https://opentelemetry.io/docs/specs/semconv/gen-ai/)
(`gen_ai.*` attributes) or the MCP conventions (`mcp.method.name`, `mcp.session.id`) become agent
runs, model calls, tool calls, token use, cost and MCP traffic. Send the spans over
[OTLP](opentelemetry.md) or as [span items](performance.md). You do not need a special endpoint.

| Question | MCP tool | REST |
| --- | --- | --- |
| What did my agents do, and what did it cost? | `agent_runs` | `GET /api/v1/projects/{p}/agents/runs` |
| What happened in this run? | `get_agent_run` | `GET /api/v1/projects/{p}/agents/runs/{trace_id}` |
| Which tools fail or are slow? | `tool_failures` | `GET /api/v1/projects/{p}/agents/tools` |
| Tokens and cost for each model, agent or release | `llm_usage` | `GET /api/v1/projects/{p}/agents/usage` |
| Is my MCP server healthy? | `mcp_server_summary` | `GET /api/v1/projects/{p}/agents/mcp` |
| Prices and prompt capture | `get_ai_settings`, `update_ai_settings` | `GET`/`PATCH /api/v1/projects/{p}/agents/settings` |

All tools accept `project`, `since` (default 24h), `until`, `environment`, `release` and
`service`.

## What Vaka reads from spans

| Column | Attributes (Vaka uses the first one that is present) |
| --- | --- |
| operation | `gen_ai.operation.name` (`chat`, `text_completion`, `embeddings`, `invoke_agent`, `execute_tool`, ...). `chat` when only a model is set. |
| provider | `gen_ai.provider.name`, `gen_ai.system` |
| model | `gen_ai.response.model`, `gen_ai.request.model` |
| input / output tokens | `gen_ai.usage.input_tokens` / `gen_ai.usage.output_tokens` (also the older `prompt_tokens` / `completion_tokens`) |
| cached input tokens | `gen_ai.usage.cache_read.input_tokens`, `gen_ai.usage.cache_read_input_tokens` |
| tool | `gen_ai.tool.name` (for MCP `tools/call`, also the target in the span name) |
| agent | `gen_ai.agent.name`, `gen_ai.agent.id` |
| conversation | `gen_ai.conversation.id` |
| MCP method, target, session | `mcp.method.name` (or `rpc.system=mcp` + `rpc.method`), tool name / `mcp.resource.uri` / `gen_ai.prompt.name`, `mcp.session.id` |

Vaka also reads the OpenLLMetry names (`llm.usage.*`) and the Vercel AI SDK names (`ai.usage.*`,
`ai.model.id`).

- A span without an op gets `gen_ai.<operation>`, or `mcp.server` / `mcp.client` for MCP spans.
- A span with `error.type` counts as an error. MCP tool results with `isError: true` are usually
  reported in this way.

Input tokens must include cached tokens, as the GenAI conventions specify. The Vaka SDK helpers
correct the values of providers that report cached tokens separately.

## Runs

A run is one trace that contains at least one model call or `invoke_agent` span. For each run,
`agent_runs` returns:

- the start time and the duration,
- the agent names and the conversation id,
- the models and the number of model calls,
- the number of tool calls and tool errors,
- input, output and cached tokens, and the cost.

The token totals come from model-call spans. When a run has usage only on its `invoke_agent`
span, Vaka uses that span. Thus Vaka does not count tokens two times.

Filters: `agent`, `model`, `tool`, `conversation` and `errors_only=true`. Sort by `recent`,
`cost`, `tokens`, `duration`, `errors` or `tool_calls`.

`get_agent_run` makes the trace into a transcript that an agent can read:

```text
+0 ms agent triage, 5.0 s
  +10 ms chat claude-sonnet-4-5: 1000 in / 200 out tokens (400 cached), 1.5 s
  +1.6 s tool search_docs, 300 ms
  +2.0 s tool fetch_url, 2.0 s [error: timeout]
  +4.1 s chat claude-sonnet-4-5: 1500 in / 100 out tokens, finish end_turn, 800 ms
```

It also returns structured `steps`, totals, and the errors in the same trace. Other spans in a
run (HTTP calls, queries) are counted in `other_spans`. `get_trace` shows the full span tree.

## Cost

Vaka calculates the cost when you query. It uses a price table in USD for each million tokens:

```json
{"claude-sonnet-4-5": {"input": 3, "output": 15, "cached_input": 0.3}, "gpt-5": {"input": 1.25, "output": 10}}
```

- For a project, set the prices with `update_ai_settings`. `prices` replaces the table of the
  project.
- For the instance, set the `VAKA_AI_PRICES` environment variable (the same JSON).
- Project prices have priority.

A name matches a model exactly or as a prefix. Thus `claude-sonnet-4-5` also gives the price of
`claude-sonnet-4-5-20250929`. `cached_input` has the same default as `input`.

Vaka does not include prices, because they change. Models without a price cost $0, and Vaka
lists them in `pricing_note`. Vaka calculates the cost at query time, so a change of the prices
also changes past numbers.

## Prompts and completions

By default, Vaka **drops these attributes at ingest**: prompts, completions, system instructions,
and tool arguments and results (`gen_ai.input.messages`, `gen_ai.output.messages`,
`gen_ai.prompt.*`, `gen_ai.completion.*`, `gen_ai.system_instructions`,
`gen_ai.tool.call.arguments`, `gen_ai.tool.call.result`, and the OpenLLMetry and Vercel AI SDK
equivalents).

An admin can turn on `capture_content` for a project. Then Vaka keeps these attributes:

- Vaka scrubs them like error payloads (secrets, card numbers, email addresses).
- Vaka cuts each attribute at 4000 characters.
- `get_agent_run` shows them in the `content` of each step.

The Vaka SDK helpers do not send content unless you tell them to.

Spans follow the retention of the project and `delete_user_data` (when they have a user id).

## MCP servers

Instrument the request handlers of your MCP server. The Vaka Node and Python helpers do this, and
so do OpenTelemetry instrumentations that follow the MCP conventions. Then
`mcp_server_summary` shows these values for each method and each tool, resource or prompt:

- calls, errors and the error rate,
- p50 and p95 latency,
- distinct sessions,
- the most frequent error types.

`side=client` shows the calls that your agents make to MCP servers.

## Alerts

Two [alert](alerts.md) triggers monitor agents:

- `ai_spend`: the model cost in the last 24 hours is `threshold` USD or more (or tokens, with
  `filters.unit = "tokens"`). One time for each project each day.
- `tool_error_rate`: a tool fails in at least `threshold` percent of its calls in the last hour
  (`filters.min_calls`, default 10; `filters.tool` is a glob). One time for each tool each day.
  The payload has `example_trace_id` for `get_agent_run`.

```json
{"project": "support-bot", "trigger": "tool_error_rate", "threshold": 25, "channel": "slack", "target": "https://hooks.slack.com/...", "filters": {"min_calls": 20}}
```

`test_alert_rule` sends the current numbers, also when they are below the threshold.

## Examples

- "Which agent runs failed in the last hour, and why?" → `agent_runs` with `errors_only=true` →
  `get_agent_run`.
- "What did we spend on models this week, for each agent?" → `llm_usage` with `since=7d`,
  `group_by=agent`, `interval=day`.
- "Which tools fail most?" → `tool_failures`, then `get_agent_run` on `example_trace_id`.
- "Is the MCP server healthy?" → `mcp_server_summary`.
