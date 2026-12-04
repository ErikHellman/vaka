import test from 'node:test';
import assert from 'node:assert/strict';
import { trace, context } from '@opentelemetry/api';
import { AsyncLocalStorageContextManager } from '@opentelemetry/context-async-hooks';
import { TracerProvider, InMemorySpanExporter, SimpleSpanProcessor, AlwaysOnSampler } from '@opentelemetry/sdk-trace';
import { traceAgent, traceTool, traceLlm, instrumentOpenAI, instrumentAnthropic, instrumentMcpServer, readResponse } from '../dist/index.mjs';

const exporter = new InMemorySpanExporter();
context.setGlobalContextManager(new AsyncLocalStorageContextManager().enable());
const provider = new TracerProvider({ sampler: new AlwaysOnSampler(), spanProcessors: [new SimpleSpanProcessor({ exporter })] });
trace.setGlobalTracerProvider(provider);
let finished = [];
const flush = async () => { await provider.forceFlush(); finished = exporter.getFinishedSpans(); };
const spans = () => finished;
const byName = (n) => spans().find((s) => s.name === n);

test('agent run with model and tool calls', async () => {
  exporter.reset();
  const anthropic = instrumentAnthropic({ messages: { create: async (p) => ({ type: 'message', model: 'claude-x-1', stop_reason: 'end_turn', content: [{ type: 'text', text: 'hi' }], usage: { input_tokens: 100, output_tokens: 20, cache_read_input_tokens: 400, cache_creation_input_tokens: 0 } }) } });
  await traceAgent('triage', async () => {
    await anthropic.messages.create({ model: 'claude-x', max_tokens: 100, messages: [{ role: 'user', content: 'secret' }] });
    await traceTool('search', async () => 'ok');
    await assert.rejects(traceTool('fetch', async () => { throw new TypeError('timeout'); }));
  }, { conversationId: 'c1' });
  await flush();
  const agent = byName('invoke_agent triage');
  const chat = byName('chat claude-x');
  assert.equal(agent.attributes['gen_ai.conversation.id'], 'c1');
  assert.equal(chat.parentSpanContext.spanId, agent.spanContext().spanId);
  assert.equal(chat.attributes['gen_ai.provider.name'], 'anthropic');
  assert.equal(chat.attributes['gen_ai.response.model'], 'claude-x-1');
  assert.equal(chat.attributes['gen_ai.usage.input_tokens'], 500);
  assert.equal(chat.attributes['gen_ai.usage.cache_read.input_tokens'], 400);
  assert.deepEqual(chat.attributes['gen_ai.response.finish_reasons'], ['end_turn']);
  assert.equal(chat.attributes['gen_ai.input.messages'], undefined, 'no content by default');
  assert.equal(byName('execute_tool fetch').attributes['error.type'], 'TypeError');
  assert.equal(byName('execute_tool search').status.code, 0);
});

test('openai chat, responses and streaming usage', async () => {
  exporter.reset();
  async function* chunks() {
    yield { model: 'gpt-x', choices: [{ delta: { content: 'a' } }] };
    yield { model: 'gpt-x', choices: [{ finish_reason: 'stop' }] };
    yield { model: 'gpt-x', choices: [], usage: { prompt_tokens: 7, completion_tokens: 3, prompt_tokens_details: { cached_tokens: 2 } } };
  }
  const client = instrumentOpenAI({
    chat: { completions: { create: async (p) => (p.stream ? chunks() : { model: 'gpt-x', choices: [{ finish_reason: 'stop', message: { content: 'x' } }], usage: { prompt_tokens: 10, completion_tokens: 5 } }) } },
    responses: { create: async () => ({ object: 'response', status: 'completed', model: 'gpt-r', usage: { input_tokens: 4, output_tokens: 6, input_tokens_details: { cached_tokens: 1 } } }) },
  }, { captureContent: true });
  await client.chat.completions.create({ model: 'gpt-x', messages: [{ role: 'user', content: 'q' }] });
  await client.responses.create({ model: 'gpt-r', input: 'q' });
  for await (const _ of await client.chat.completions.create({ model: 'gpt-x', stream: true, messages: [] })) { /* consume */ }
  await flush();
  const [a, b, c] = spans();
  assert.equal(a.attributes['gen_ai.usage.input_tokens'], 10);
  assert.match(a.attributes['gen_ai.input.messages'], /"q"/);
  assert.equal(b.attributes['gen_ai.usage.cache_read.input_tokens'], 1);
  assert.equal(b.attributes['gen_ai.response.model'], 'gpt-r');
  assert.deepEqual([c.attributes['gen_ai.usage.input_tokens'], c.attributes['gen_ai.usage.output_tokens'], c.attributes['gen_ai.usage.cache_read.input_tokens']], [7, 3, 2]);
  assert.deepEqual(c.attributes['gen_ai.response.finish_reasons'], ['stop']);
});

test('traceLlm with a custom extractor and readResponse shapes', async () => {
  exporter.reset();
  await traceLlm({ model: 'm', provider: 'local', operation: 'embeddings' }, async () => ({ n: 3 }), (r) => ({ usage: { inputTokens: r.n } }));
  await flush();
  assert.equal(spans()[0].name, 'embeddings m');
  assert.equal(spans()[0].attributes['gen_ai.usage.input_tokens'], 3);
  assert.equal(readResponse(null).usage, undefined);
});

test('MCP server requests become server spans', async () => {
  exporter.reset();
  const handlers = {};
  const server = { server: { setRequestHandler(schema, h) { handlers[schema.shape.method.value] = h; } } };
  instrumentMcpServer(server);
  server.server.setRequestHandler({ shape: { method: { value: 'tools/call' } } }, async (req) => ({ isError: req.params.name === 'bad', content: [] }));
  server.server.setRequestHandler({ shape: { method: { value: 'resources/read' } } }, async () => ({ contents: [] }));
  await handlers['tools/call']({ params: { name: 'get_weather', arguments: { city: 'x' } } }, { sessionId: 's1' });
  await handlers['tools/call']({ params: { name: 'bad' } }, {});
  await handlers['resources/read']({ params: { uri: 'file:///a' } }, {});
  await flush();
  const ok = byName('tools/call get_weather');
  assert.equal(ok.kind, 1);
  assert.equal(ok.attributes['mcp.session.id'], 's1');
  assert.equal(ok.attributes['gen_ai.tool.name'], 'get_weather');
  assert.equal(ok.attributes['gen_ai.tool.call.arguments'], undefined);
  assert.equal(byName('tools/call bad').attributes['error.type'], 'tool_error');
  assert.equal(byName('resources/read file:///a').attributes['mcp.resource.uri'], 'file:///a');
});
