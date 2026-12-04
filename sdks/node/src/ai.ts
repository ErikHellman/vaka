/**
 * AI agent and MCP server monitoring: OpenTelemetry spans that follow the GenAI and MCP semantic
 * conventions, so Vaka can show agent runs, tool failures, token usage and cost.
 *
 * Prompt and completion text is never recorded unless `captureContent` is set (and the Vaka
 * project stores it only when an admin turns content capture on).
 */
import { context, trace, SpanKind, SpanStatusCode, type Attributes, type Span } from '@opentelemetry/api';

const tracer = () => trace.getTracer('vaka-ai', '0.5.0');
const CONTENT_MAX = 4000;

export interface AiOptions {
  /** Record prompts, completions, tool arguments and results (truncated). Default false. */
  captureContent?: boolean;
}

export interface AgentOptions extends AiOptions {
  /** gen_ai.agent.id */
  id?: string;
  /** gen_ai.conversation.id: ties several runs of one conversation together. */
  conversationId?: string;
  attributes?: Attributes;
}

export interface Usage {
  inputTokens?: number;
  outputTokens?: number;
  /** Cache-read input tokens (also counted in inputTokens). */
  cachedTokens?: number;
}

export interface LlmCall extends AiOptions {
  model: string;
  /** gen_ai.provider.name: anthropic, openai, aws.bedrock, ... */
  provider?: string;
  /** chat (default), text_completion, embeddings, generate_content */
  operation?: string;
  input?: unknown;
  attributes?: Attributes;
}

/** The result of a model call that `traceLlm` reads usage from. */
export interface LlmResult {
  model?: string;
  usage?: Usage;
  finishReasons?: string[];
  output?: unknown;
}

function content(v: unknown): string {
  let s: string;
  try {
    s = typeof v === 'string' ? v : JSON.stringify(v);
  } catch {
    s = String(v);
  }
  return s.length > CONTENT_MAX ? s.slice(0, CONTENT_MAX) : s;
}

function fail(span: Span, e: unknown, type?: string): void {
  const err = e instanceof Error ? e : new Error(String(e));
  span.setAttribute('error.type', type ?? (err.name || 'Error'));
  span.recordException(err);
  span.setStatus({ code: SpanStatusCode.ERROR, message: err.message });
}

async function run<T>(name: string, kind: SpanKind, attrs: Attributes, fn: (span: Span) => T | Promise<T>, after?: (span: Span, r: T) => void): Promise<T> {
  return tracer().startActiveSpan(name, { kind, attributes: attrs }, async (span) => {
    try {
      const r = await fn(span);
      after?.(span, r);
      return r;
    } catch (e) {
      fail(span, e);
      throw e;
    } finally {
      span.end();
    }
  });
}

/** Set token usage on a span (the active one by default). */
export function recordUsage(u: Usage, span: Span | undefined = trace.getActiveSpan()): void {
  if (!span) return;
  if (u.inputTokens != null) span.setAttribute('gen_ai.usage.input_tokens', u.inputTokens);
  if (u.outputTokens != null) span.setAttribute('gen_ai.usage.output_tokens', u.outputTokens);
  if (u.cachedTokens) span.setAttribute('gen_ai.usage.cache_read.input_tokens', u.cachedTokens);
}

/**
 * Run an agent: one `invoke_agent` span; model and tool calls inside become its children. Each
 * call is one run in Vaka's `agent_runs`.
 */
export function traceAgent<T>(name: string, fn: (span: Span) => T | Promise<T>, o: AgentOptions = {}): Promise<T> {
  const attrs: Attributes = { 'gen_ai.operation.name': 'invoke_agent', 'gen_ai.agent.name': name, ...o.attributes };
  if (o.id) attrs['gen_ai.agent.id'] = o.id;
  if (o.conversationId) attrs['gen_ai.conversation.id'] = o.conversationId;
  return run(`invoke_agent ${name}`, SpanKind.INTERNAL, attrs, fn);
}

/** Run a tool call: an `execute_tool` span. Throwing marks it failed (`error.type`). */
export function traceTool<T>(name: string, fn: (span: Span) => T | Promise<T>, o: AiOptions & { args?: unknown; callId?: string } = {}): Promise<T> {
  const attrs: Attributes = { 'gen_ai.operation.name': 'execute_tool', 'gen_ai.tool.name': name };
  if (o.callId) attrs['gen_ai.tool.call.id'] = o.callId;
  if (o.captureContent && o.args !== undefined) attrs['gen_ai.tool.call.arguments'] = content(o.args);
  return run(`execute_tool ${name}`, SpanKind.INTERNAL, attrs, fn, (span, r) => {
    if (o.captureContent && r !== undefined) span.setAttribute('gen_ai.tool.call.result', content(r));
  });
}

/**
 * Run one model call. `fn` returns the provider's response; usage, response model and finish
 * reasons are read from OpenAI (chat completions and responses) and Anthropic shapes, or pass
 * `extract` for anything else.
 */
export function traceLlm<T>(call: LlmCall, fn: (span: Span) => T | Promise<T>, extract: (r: T) => LlmResult = (r) => readResponse(r)): Promise<T> {
  const op = call.operation ?? 'chat';
  const attrs: Attributes = { 'gen_ai.operation.name': op, 'gen_ai.request.model': call.model, ...call.attributes };
  if (call.provider) attrs['gen_ai.provider.name'] = call.provider;
  if (call.captureContent && call.input !== undefined) attrs['gen_ai.input.messages'] = content(call.input);
  return run(`${op} ${call.model}`, SpanKind.CLIENT, attrs, fn, (span, r) => {
    const x = extract(r);
    if (x.model) span.setAttribute('gen_ai.response.model', x.model);
    if (x.usage) recordUsage(x.usage, span);
    if (x.finishReasons?.length) span.setAttribute('gen_ai.response.finish_reasons', x.finishReasons);
    if (call.captureContent && x.output !== undefined) span.setAttribute('gen_ai.output.messages', content(x.output));
  });
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
type Any = any;

/** Usage from an OpenAI or Anthropic response (or a final stream chunk). */
export function readResponse(r: unknown): LlmResult {
  const o = (r ?? {}) as Any;
  const u = (o.usage ?? {}) as Any;
  const out: LlmResult = { model: typeof o.model === 'string' ? o.model : undefined };
  if (u.cache_read_input_tokens != null || u.cache_creation_input_tokens != null || (o.type === 'message' && u.input_tokens != null)) {
    // Anthropic reports cached tokens apart from input_tokens.
    const cached = Number(u.cache_read_input_tokens ?? 0);
    out.usage = { inputTokens: Number(u.input_tokens ?? 0) + cached + Number(u.cache_creation_input_tokens ?? 0), outputTokens: Number(u.output_tokens ?? 0), cachedTokens: cached };
  } else if (u.prompt_tokens != null || u.completion_tokens != null) {
    out.usage = { inputTokens: Number(u.prompt_tokens ?? 0), outputTokens: Number(u.completion_tokens ?? 0), cachedTokens: Number(u.prompt_tokens_details?.cached_tokens ?? 0) };
  } else if (u.input_tokens != null || u.output_tokens != null) {
    out.usage = { inputTokens: Number(u.input_tokens ?? 0), outputTokens: Number(u.output_tokens ?? 0), cachedTokens: Number(u.input_tokens_details?.cached_tokens ?? 0) };
  }
  if (Array.isArray(o.choices)) out.finishReasons = o.choices.map((c: Any) => c?.finish_reason).filter(Boolean);
  else if (o.stop_reason) out.finishReasons = [o.stop_reason];
  else if (o.status && o.object === 'response') out.finishReasons = [o.status];
  if (Array.isArray(o.choices)) out.output = o.choices.map((c: Any) => c?.message);
  else if (Array.isArray(o.content)) out.output = o.content;
  else if (o.output !== undefined) out.output = o.output;
  return out;
}

function isAsyncIterable(v: unknown): v is AsyncIterable<unknown> {
  return v != null && typeof (v as Any)[Symbol.asyncIterator] === 'function';
}

/** Wrap one `create` method so each call is a model-call span. Streams end the span when consumed. */
function wrapCreate(obj: Any, method: string, provider: string, o: AiOptions): void {
  const orig = obj?.[method];
  if (typeof orig !== 'function' || orig.__vaka) return;
  const wrapped = function (this: unknown, params: Any = {}, ...rest: unknown[]) {
    const model = String(params.model ?? 'unknown');
    const attrs: Attributes = { 'gen_ai.operation.name': 'chat', 'gen_ai.provider.name': provider, 'gen_ai.request.model': model };
    if (typeof params.max_tokens === 'number') attrs['gen_ai.request.max_tokens'] = params.max_tokens;
    if (typeof params.temperature === 'number') attrs['gen_ai.request.temperature'] = params.temperature;
    if (o.captureContent) attrs['gen_ai.input.messages'] = content(params.messages ?? params.input);
    const span = tracer().startSpan(`chat ${model}`, { kind: SpanKind.CLIENT, attributes: attrs });
    const finish = (x: LlmResult) => {
      if (x.model) span.setAttribute('gen_ai.response.model', x.model);
      if (x.usage) recordUsage(x.usage, span);
      if (x.finishReasons?.length) span.setAttribute('gen_ai.response.finish_reasons', x.finishReasons);
      if (o.captureContent && x.output !== undefined) span.setAttribute('gen_ai.output.messages', content(x.output));
    };
    let result: any;
    try {
      result = context.with(trace.setSpan(context.active(), span), () => orig.call(this, params, ...rest));
    } catch (e) {
      fail(span, e);
      span.end();
      throw e;
    }
    // SDK calls return API promises that carry extra methods (withResponse, ...): keep the
    // original object and observe it.
    Promise.resolve(result).then(
      (r: unknown) => {
        if (params.stream && isAsyncIterable(r)) {
          watchStream(r as Any, span, finish);
        } else {
          finish(readResponse(r));
          span.end();
        }
      },
      (e: unknown) => {
        fail(span, e);
        span.end();
      },
    );
    return result;
  };
  (wrapped as Any).__vaka = true;
  obj[method] = wrapped;
}

/** Collect usage from stream chunks (OpenAI with include_usage, Anthropic message events). */
function watchStream(stream: Any, span: Span, finish: (x: LlmResult) => void): void {
  const origIter = stream[Symbol.asyncIterator].bind(stream);
  const acc: { model?: string; input: number; output: number; cached: number; finish: string[]; seen: boolean } = { input: 0, output: 0, cached: 0, finish: [], seen: false };
  stream[Symbol.asyncIterator] = function () {
    const it = origIter();
    let done = false;
    const end = (e?: unknown) => {
      if (done) return;
      done = true;
      if (e) fail(span, e);
      finish({ model: acc.model, usage: acc.seen ? { inputTokens: acc.input, outputTokens: acc.output, cachedTokens: acc.cached } : undefined, finishReasons: acc.finish });
      span.end();
    };
    return {
      async next(...a: unknown[]) {
        try {
          const r = await it.next(...a);
          if (r.done) end();
          else observe(r.value as Any, acc);
          return r;
        } catch (e) {
          end(e);
          throw e;
        }
      },
      async return(v?: unknown) {
        end();
        return it.return ? it.return(v) : { done: true, value: v };
      },
      async throw(e?: unknown) {
        end(e);
        if (it.throw) return it.throw(e);
        throw e;
      },
      [Symbol.asyncIterator]() {
        return this;
      },
    };
  };
}

function observe(c: Any, acc: { model?: string; input: number; output: number; cached: number; finish: string[]; seen: boolean }): void {
  if (!c) return;
  if (c.type === 'message_start' && c.message) {
    acc.model = c.message.model ?? acc.model;
    const x = readResponse({ type: 'message', usage: c.message.usage });
    acc.input = x.usage?.inputTokens ?? 0;
    acc.cached = x.usage?.cachedTokens ?? 0;
    acc.output = x.usage?.outputTokens ?? 0;
    acc.seen = true;
  } else if (c.type === 'message_delta') {
    if (c.usage?.output_tokens != null) acc.output = Number(c.usage.output_tokens);
    if (c.delta?.stop_reason) acc.finish = [c.delta.stop_reason];
    acc.seen = true;
  } else if (c.type === 'response.completed' && c.response) {
    const x = readResponse(c.response);
    acc.model = x.model ?? acc.model;
    if (x.usage) Object.assign(acc, { input: x.usage.inputTokens ?? 0, output: x.usage.outputTokens ?? 0, cached: x.usage.cachedTokens ?? 0, seen: true });
    acc.finish = x.finishReasons ?? acc.finish;
  } else {
    if (typeof c.model === 'string') acc.model = c.model;
    for (const ch of c.choices ?? []) if (ch?.finish_reason) acc.finish = [ch.finish_reason];
    if (c.usage) {
      const x = readResponse({ usage: c.usage });
      if (x.usage) Object.assign(acc, { input: x.usage.inputTokens ?? 0, output: x.usage.outputTokens ?? 0, cached: x.usage.cachedTokens ?? 0, seen: true });
    }
  }
}

/**
 * Trace every call of an OpenAI SDK client (or any OpenAI-compatible client with the same shape):
 * `chat.completions.create` and `responses.create`. For streamed chat completions, pass
 * `stream_options: {include_usage: true}` to get token counts. Returns the same client.
 */
export function instrumentOpenAI<C>(client: C, o: AiOptions & { provider?: string } = {}): C {
  const c = client as Any;
  const provider = o.provider ?? 'openai';
  wrapCreate(c?.chat?.completions, 'create', provider, o);
  wrapCreate(c?.responses, 'create', provider, o);
  return client;
}

/** Trace every `messages.create` call of an Anthropic SDK client. Returns the same client. */
export function instrumentAnthropic<C>(client: C, o: AiOptions = {}): C {
  const c = client as Any;
  wrapCreate(c?.messages, 'create', 'anthropic', o);
  wrapCreate(c?.beta?.messages, 'create', 'anthropic', o);
  return client;
}

/**
 * Trace an MCP server built with `@modelcontextprotocol/sdk`: every request (tools/call,
 * resources/read, prompts/get, ...) becomes a server span with `mcp.method.name`,
 * `mcp.session.id` and the tool name. Tool results with `isError: true` count as failures.
 * Call it before registering tools; pass an `McpServer` or its low-level `Server`.
 */
export function instrumentMcpServer<S>(server: S, o: AiOptions = {}): S {
  const s = ((server as Any)?.server ?? server) as Any;
  const orig = s?.setRequestHandler;
  if (typeof orig !== 'function' || orig.__vaka) return server;
  const wrapped = function (this: unknown, schema: Any, handler: (req: Any, extra: Any) => unknown) {
    const method: string = schema?.shape?.method?.value ?? schema?.shape?.method?._def?.value ?? schema?.method ?? 'unknown';
    const traced = (req: Any, extra: Any) => {
      const params = (req?.params ?? {}) as Any;
      const target: string | undefined = method === 'tools/call' || method === 'prompts/get' ? params.name : method === 'resources/read' ? params.uri : undefined;
      const attrs: Attributes = { 'mcp.method.name': method };
      if (extra?.sessionId) attrs['mcp.session.id'] = String(extra.sessionId);
      if (method === 'tools/call' && target) {
        attrs['gen_ai.operation.name'] = 'execute_tool';
        attrs['gen_ai.tool.name'] = target;
        if (o.captureContent && params.arguments !== undefined) attrs['gen_ai.tool.call.arguments'] = content(params.arguments);
      } else if (method === 'resources/read' && target) {
        attrs['mcp.resource.uri'] = target;
      } else if (method === 'prompts/get' && target) {
        attrs['gen_ai.prompt.name'] = target;
      }
      return run(target ? `${method} ${target}` : method, SpanKind.SERVER, attrs, () => handler(req, extra), (span, r) => {
        const res = r as Any;
        if (method === 'tools/call' && res?.isError) {
          span.setAttribute('error.type', 'tool_error');
          span.setStatus({ code: SpanStatusCode.ERROR });
        }
        if (o.captureContent && method === 'tools/call' && res?.content !== undefined) span.setAttribute('gen_ai.tool.call.result', content(res.content));
      });
    };
    return orig.call(this, schema, traced);
  };
  (wrapped as Any).__vaka = true;
  s.setRequestHandler = wrapped;
  return server;
}
