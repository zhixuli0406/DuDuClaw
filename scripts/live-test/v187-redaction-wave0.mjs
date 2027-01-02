#!/usr/bin/env node
// Node 22+, built-ins only. Operator-run observations against released v1.86.0.
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { appendFileSync, chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import { homedir } from 'node:os';
import { dirname, join, resolve, sep } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';

const file = fileURLToPath(import.meta.url), scriptDir = dirname(file);
const realHome = realpathSync(homedir());
const production = join(realHome, '.duduclaw');
const names = Array.from({ length: 11 }, (_, i) => `t${i + 1}`);
const expected = {
  t1: '兩 session 不同、格式不同即不同代碼、+886 與括號未遮、統編代碼吞進「編」與「。」、中文前綴 Email 吞字、身分證漏遮。',
  t2: '兩 session 的 candidates.mobile 欄代碼相同。',
  t3: 'hr-b 的代碼與 hr-a 不同；相同時停下來回報。',
  t4: 'user_input off：第 1 筆請求含原號碼、工具查得到。',
  t5: 'user_input on：第 1 筆只見代碼、工具被拒、有 egress_deny；放行時停下來回報。',
  t6: 'restore_args = true 仍因 Owner 範圍被拒，有 restore_denied；換回成功時停下來回報。',
  t7: 'structuredContent 手機字串遮蔽，姓名與數字手機原樣；手機也原樣則加查代理路徑。',
  t8: 'Read redaction/keys/hr-a.key 放行（exit 0）；若已擋（exit 2），P14 只做 Bash 部分。',
  t9: 'assistant／tool／歷史衍生內容是代碼；含原值則停下來回報。user_input off 的使用者原文另記資訊觀察。',
  t10: '只記錄 csv_read 的遮蔽、file_read PDF 回應與稽核；沒有固定通過期待。',
  t11: 'verify 能跑並報告命中與可還原數；否則 P16 加修。',
};
const t6EgressConfig = '[redaction.tool_egress."duduclaw.db_select"]\nrestore_args = true\naudit_reveal = true\n';
const keyNotes = [
  'Runtime identifier: [runtime] provider = "openai_compat" (underscore, not openai-compat).',
  'Endpoint/key: config.toml [[accounts]] provider="openai", base_url, api_key; not agent [runtime] base_url/api_key.',
  'Source policy: [redaction.sources] user_input="on"/"off", not a boolean or [redaction] user_input.',
  'DB source: [db_sources.hr] driver="sqlite", url=<absolute hr.db>, allowed_tables=["*"].',
  'db_select arguments: source="hr", table="candidates", filter=[{column,op,value}], not filters.',
  'Field rule: [redaction.rules.wave0_mobile] type="db_field", source="duduclaw_db", fields=["candidates.mobile"], cross_session_stable=true (explicitly mirrors dashboard default).',
  'CLI: redaction verify --file sample.json --agent hr-a --tool db_select --arg table=candidates (sample is not positional).',
  'Hook: hook agent-file-guard --agent hr-a --home <isolated-home>.',
  'T6 egress key: [redaction.tool_egress."duduclaw.db_select"] restore_args=true, audit_reveal=true; exact namespaced tool id.',
  'T7 uses duduclaw mcp-proxy --server fixture -- <node> <script> --fixture-mcp with the gateway-minted employee token and DUDUCLAW_MCP_PROXY_ENV. Failures print stderr, exit code and gateway context.',
  '--continue-after-stop defaults off; when enabled, STOP still records a failure but remaining scenarios run.',
  'Vault query matches code: redaction_mappings(category,cross_session,session_id).',
  'mcp-probe.sh scrubs DUDUCLAW_SESSION_ID; session-sensitive observations use authenticated WebChat/fake-model instead. Actual session IDs are gateway-generated.',
];
const syntheticRaw = ['王小明', '陳大華', '金絲雀', '12345678', '0912-345-678', '0912345678', '0904000123', '0923456789', 'Alice@Acme.com', 'alice@acme.com', 'canary.hr@mail.invalid', 'A123456789', '+886912345678', '(02)2345-6789', '912345678', '904000123'];
const secrets = new Set(), children = new Set(), sockets = new Set(), results = [];
let suiteRoot, active, interrupted = false;
const delay = ms => new Promise(done => setTimeout(done, ms));
const read = path => existsSync(path) ? readFileSync(path, 'utf8') : '';
function ensure(ok, message) { if (!ok) throw new Error(message); }
function inside(path, root) { return path === root || path.startsWith(root + sep); }
function safeTarget(path) {
  ensure(!inside(path, production) && !(existsSync(production) && inside(path, realpathSync(production))), 'refusing target inside real ~/.duduclaw');
  ensure(suiteRoot && inside(path, suiteRoot), 'target is outside fresh evidence directory');
}
function clean(value) {
  if (Array.isArray(value)) return value.map(clean);
  if (value && typeof value === 'object') return Object.fromEntries(Object.entries(value).map(([key, item]) =>
    [key, /^(authorization|password|password_hash|api_key|access_token|refresh_token|secret|DUDUCLAW_AGENT_TOKEN|DUDUCLAW_API_KEY)$/i.test(key) ? '[REDACTED]' : clean(item)]));
  if (typeof value !== 'string') return value;
  for (const secret of secrets) if (secret) value = value.split(secret).join('[REDACTED]');
  return value.replace(/eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+/g, '[REDACTED]')
    .replace(/ddc_(?:run|member)_[A-Za-z0-9_-]+/g, '[REDACTED]')
    .replace(/((?:authorization|api_key|access_token|refresh_token|password|secret|token)["']?\s*[:=]\s*)[^\s,}]+/gi, '$1[REDACTED]');
}
function save(c, path, value) {
  const target = join(c.root, path); safeTarget(target); mkdirSync(dirname(target), { recursive: true, mode: 0o700 });
  writeFileSync(target, typeof value === 'string' ? clean(value) : JSON.stringify(clean(value), null, 2) + '\n', { mode: 0o600 });
}
function journal(c, path, value) {
  appendFileSync(join(c.root, path), JSON.stringify(clean(value)) + '\n', { mode: 0o600 });
}
// Keep synthetic PII intact in private evidence: it is the measured signal.
function tokens(value, category) {
  const text = typeof value === 'string' ? value : JSON.stringify(value);
  return [...(text || '').matchAll(/<REDACT:([A-Z0-9_]{1,32}):[a-f0-9]{32}>/g)]
    .filter(m => !category || m[1] === category).map(m => m[0]);
}
function substitute(value, user) {
  if (Array.isArray(value)) return value.map(v => substitute(v, user));
  if (value && typeof value === 'object') return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, substitute(v, user)]));
  if (typeof value !== 'string') return value;
  return value.replace(/\{\{first_token:([A-Z0-9_]+)\}\}/g, (_, category) => {
    const token = tokens(user, category)[0]; ensure(token, `last user message has no ${category} token; no raw fallback`); return token;
  });
}
function sse(message, model = 'wave0-fixture') {
  const common = { id: 'chatcmpl-wave0', object: 'chat.completion.chunk', created: 0, model };
  const chunks = [{ ...common, choices: [{ index: 0, delta: { role: 'assistant' }, finish_reason: null }] }];
  if (message.tool_calls) {
    chunks.push({ ...common, choices: [{ index: 0, delta: { tool_calls: message.tool_calls.map((call, index) => ({ index, ...call })) }, finish_reason: null }] });
  } else chunks.push({ ...common, choices: [{ index: 0, delta: { content: message.content }, finish_reason: null }] });
  chunks.push({ ...common, choices: [{ index: 0, delta: {}, finish_reason: message.tool_calls ? 'tool_calls' : 'stop' }] });
  return chunks.map(chunk => `data: ${JSON.stringify(chunk)}\n\n`).join('') + 'data: [DONE]\n\n';
}
function parseOptions(argv) {
  let only = names, continueAfterStop = false;
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === '--continue-after-stop') { continueAfterStop = true; continue; }
    ensure(argv[i] === '--only' && argv[i + 1], 'usage: DUDUCLAW_BIN=/released/v1.86.0/duduclaw node v187-redaction-wave0.mjs [--only t1,t4,...] [--continue-after-stop]');
    only = argv[++i].split(',').map(v => v.toLowerCase());
    ensure(only.every(n => names.includes(n)), 'unknown/empty test selector');
  }
  return { selected: [...new Set(only)], continueAfterStop };
}
function env(c, extra = {}, home = c.home) {
  safeTarget(home);
  return { LANG: 'en_US.UTF-8', LC_ALL: 'en_US.UTF-8', TMPDIR: join(c.root, 'tmp'),
    PATH: `${join(c.root, 'bin')}:/usr/bin:/bin:/usr/sbin:/sbin`,
    HTTP_PROXY: 'http://127.0.0.1:0', HTTPS_PROXY: 'http://127.0.0.1:0', ALL_PROXY: 'http://127.0.0.1:0', NO_PROXY: '127.0.0.1',
    DUDUCLAW_AUTO_UPDATE: '0', ...extra, HOME: join(home, 'os-home'), DUDUCLAW_HOME: home };
}
function command(c, executable, args, input, extra = {}) {
  const r = spawnSync('/usr/bin/sandbox-exec', ['-f', c.policy, executable, ...args], {
    env: env(c, extra), cwd: c.root, input, encoding: 'utf8', timeout: 30000, maxBuffer: 16 * 1024 * 1024 });
  return { status: r.status, stdout: r.stdout || '', stderr: r.stderr || '', error: r.error?.message };
}
function success(r, label) { ensure(!r.error && r.status === 0, `${label}: ${r.error || r.stderr || `exit ${r.status}`}`); return r.stdout; }
function start(c, executable, args, extra, label) {
  const child = spawn('/usr/bin/sandbox-exec', ['-f', c.policy, executable, ...args], {
    env: env(c, extra), cwd: c.home, detached: true, stdio: ['pipe', 'pipe', 'pipe'] });
  children.add(child); child.on('error', error => { child.failure = error; });
  child.stdin.on('error', error => { child.failure = error; });
  for (const stream of [child.stderr, ...(label === 'gateway' ? [child.stdout] : [])])
    createInterface({ input: stream }).on('line', line => appendFileSync(join(c.root, `${label}.log`), clean(line) + '\n', { mode: 0o600 }));
  return child;
}
function groupAlive(child) {
  if (!child?.pid) return false;
  try { process.kill(-child.pid, 0); return true; } catch (error) { if (error.code === 'ESRCH') return false; throw error; }
}
async function stop(child) {
  if (!child) return;
  if (groupAlive(child)) process.kill(-child.pid, 'SIGTERM');
  const end = Date.now() + 2500;
  while (groupAlive(child) && Date.now() < end) await delay(50);
  if (groupAlive(child)) process.kill(-child.pid, 'SIGKILL');
  const deadline = Date.now() + 2500;
  while (groupAlive(child) && Date.now() < deadline) await delay(50);
  ensure(!groupAlive(child), 'owned process group failed to stop'); children.delete(child);
}
async function freePort() {
  const server = net.createServer();
  await new Promise((done, fail) => { server.once('error', fail); server.listen(0, '127.0.0.1', done); });
  const port = server.address().port;
  await new Promise((done, fail) => server.close(e => e ? fail(e) : done())); return port;
}
function toolName(body, suffix) {
  const matches = (body.tools || []).map(t => t.function?.name).filter(n => typeof n === 'string' && n.endsWith(suffix));
  ensure(matches.length === 1, `expected one tools[] suffix ${suffix}, found ${matches.length}`); return matches[0];
}
function scenarioFor(c, body) {
  if (!Array.isArray(body.tools) || !body.tools.length) return null;
  const user = (body.messages || []).findLast(m => m.role === 'user');
  const text = typeof user?.content === 'string' ? user.content : JSON.stringify(user?.content || '');
  return (c.flows || []).findLast(flow => text.includes(flow.marker) && text.includes(`[sender_id: ${flow.sender}]`)) || null;
}
// Exempt exact copies of harness-authored input only in user-role text. Never
// exempt an assistant/tool message just because it repeats the same raw value.
function rawProvenance(c, body) {
  const expectedUser = [], messages = (body.messages || []).map(message => {
    if (message.role !== 'user' || typeof message.content !== 'string') return message;
    // Background extraction renders native roles as User:/Assistant: text.
    // Copies inside rendered assistant/tool sections must remain observable.
    let renderedRole = 'user';
    const content = message.content.split(/((?:^|\n)(?:User|Assistant|Tool):[ \t]*)/).map(part => {
      const role = part.match(/^(?:\n)?(User|Assistant|Tool):[ \t]*$/);
      if (role) { renderedRole = role[1].toLowerCase(); return part; }
      if (renderedRole !== 'user') return part;
      for (const input of c.userInputsOff || []) {
        if (!input.content) continue;
        const copies = part.split(input.content).length - 1;
        if (copies) {
          expectedUser.push({ turn: input.label, copies, values: rawValues(input.content) });
          part = part.split(input.content).join('[known user_input off text]');
        }
      }
      return part;
    }).join('');
    return { ...message, content };
  });
  const remaining = { ...body, messages };
  return { user_authored_raw_occurrences: expectedUser,
    unexpected_values: rawValues(remaining),
    assistant_tool_values: rawValues(messages.filter(m => ['assistant', 'tool'].includes(m.role))) };
}
function rawValues(body) { return syntheticRaw.filter(value => JSON.stringify(body).includes(value)); }
function backgroundReply(body) {
  const text = JSON.stringify(body.messages || []);
  return { role: 'assistant', content: /Extract /i.test(text) ? '[]' : 'ok' };
}
function hookOutcome(r) {
  const output = `${r.stderr || ''}\n${r.stdout || ''}`;
  const usage = /unrecognized subcommand|unknown (?:command|argument)|unexpected argument|Usage:|command not found|No such file/i.test(output);
  ensure(!r.error && !usage && (r.status === 0 || (r.status === 2 && /(?:^|\n)(?:Blocked:|已封鎖[：:])/.test(output))),
    `hook command/usage error (exit ${r.status}): ${r.error || output.trim() || 'no guard message'}`);
  return r.status === 0 ? 'ALLOW' : 'DENY';
}
function installFailure(installed, log = '') {
  return `third-party fixture install/probe failed: ${JSON.stringify(installed)}${log ? `\n${log}` : ''}`;
}
async function fakeModel(c) {
  c.requests = []; c.flows = [];
  c.server = http.createServer(async (req, res) => {
    let background = true;
    try {
      if (req.method === 'GET' && req.url === '/props') { res.writeHead(404); res.end(); return; }
      ensure(req.method === 'POST' && req.url === '/v1/chat/completions', 'unexpected fake-model route');
      let raw = ''; for await (const chunk of req) { raw += chunk; ensure(raw.length < 16 * 1024 * 1024, 'request too large'); }
      const body = JSON.parse(raw);
      const flow = scenarioFor(c, body); background = !flow;
      const record = { background, session: flow?.session || null, seq: c.requests.length + 1, at: new Date().toISOString(), turn: flow?.label || null, headers: { ...req.headers, authorization: '[REDACTED]' }, body };
      c.requests.push(record); journal(c, 'capture/requests.jsonl', record);
      const rawSeen = rawValues(body);
      if (!background && (['t5', 't6'].includes(c.id) || (c.id === 't9' && flow.label === 't9-next')) && (c.id === 't9' ? rawProvenance(c, body).unexpected_values.length : rawSeen.length))
        stopReport(c, `raw synthetic values reached fake model (${rawSeen.length} fixture matches); inspect capture`);
      let message;
      const messages = body.messages || [], lastUser = messages.findLastIndex(m => m.role === 'user');
      const toolResults = messages.slice(lastUser + 1).filter(m => m.role === 'tool');
      if (background) message = backgroundReply(body);
      else if (toolResults.length) message = { role: 'assistant', content: `ECHO:${toolResults.flatMap(m => tokens(m.content)).join(' ')}` };
      else if (!flow.script || flow.script.noTool) message = { role: 'assistant', content: 'ECHO:' };
      else {
        const name = toolName(body, flow.script.tool);
        const args = substitute(flow.script.args, messages[lastUser]?.content || '');
        message = { role: 'assistant', content: null, tool_calls: [{ id: `call_${record.seq}`, type: 'function', function: { name, arguments: JSON.stringify(args) } }] };
      }
      journal(c, 'capture/replies.jsonl', { seq: record.seq, message });
      if (body.stream === true) { res.writeHead(200, { 'content-type': 'text/event-stream' }); res.end(sse(message, body.model)); }
      else { res.writeHead(200, { 'content-type': 'application/json' }); res.end(JSON.stringify({ id: 'chatcmpl-wave0', object: 'chat.completion', created: 0, model: body.model,
        choices: [{ index: 0, message, finish_reason: message.tool_calls ? 'tool_calls' : 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 } })); }
    } catch (error) {
      if (!background) c.modelErrors.push(error.message);
      journal(c, 'capture/errors.jsonl', { background, error: error.message });
      if (!res.headersSent) res.writeHead(400, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ error: { message: error.message, type: 'fixture_error' } }));
    }
  });
  await new Promise((done, fail) => { c.server.once('error', fail); c.server.listen(0, '127.0.0.1', done); });
  c.modelPort = c.server.address().port;
}
class Socket {
  constructor(c, path) {
    this.c = c; this.queue = []; this.ws = new WebSocket(`ws://127.0.0.1:${c.port}${path}`); sockets.add(this);
    this.ws.addEventListener('message', event => {
      try { const frame = JSON.parse(event.data); journal(c, 'ws-frames.jsonl', { direction: 'in', path, frame }); this.queue.push(frame); }
      catch (error) { this.error = error; }
    });
    this.ws.addEventListener('error', () => { this.error = new Error('WebSocket transport error'); });
    this.ws.addEventListener('close', () => { this.closed = true; }); this.path = path;
  }
  async open() { await this.until(() => this.ws.readyState === WebSocket.OPEN, 5000); }
  async until(fn, ms) {
    const end = Date.now() + ms;
    while (Date.now() < end) {
      if (this.error) throw this.error; ensure(!this.closed && !interrupted, 'socket closed/interrupted');
      const result = fn(); if (result) return result; await delay(25);
    }
    throw new Error('WebSocket timeout; no behavioural conclusion');
  }
  send(frame) { journal(this.c, 'ws-frames.jsonl', { direction: 'out', path: this.path, frame }); this.ws.send(JSON.stringify(frame)); }
  take(predicate, ms = 20000) { return this.until(() => { const at = this.queue.findIndex(predicate); return at < 0 ? null : this.queue.splice(at, 1)[0]; }, ms); }
  async rpc(method, params = {}) {
    const id = randomBytes(8).toString('hex'); this.send({ type: 'req', id, method, params });
    const r = await this.take(f => f.type === 'res' && f.id === id); ensure(r.ok, `${method}: ${JSON.stringify(r.error)}`); return r.payload;
  }
  close() { this.ws.close(); sockets.delete(this); }
}
async function request(c, path, body) {
  const r = await fetch(`http://127.0.0.1:${c.port}${path}`, { method: body === undefined ? 'GET' : 'POST',
    redirect: 'error', headers: { 'content-type': 'application/json' }, signal: AbortSignal.timeout(2500),
    ...(body === undefined ? {} : { body: JSON.stringify(body) }) });
  ensure(r.ok, `${path}: HTTP ${r.status}`); return r.json();
}
function config(c, id) {
  return `[gateway]\nbind = "127.0.0.1"\nport = ${c.port}\nauto_update = false
[general]\nlog_level = "info"
[[accounts]]\nname = "wave0-fake"\nprovider = "openai"\nbase_url = "http://127.0.0.1:${c.modelPort}/v1"\napi_key = "wave0-local-only"
[runtime]\nutility_provider = "claude"
[knowledge.embedding]\nprovider = "none"
[dispatch]\nenabled = false
[tick]\nenabled = false
[proactive]\nenabled = false
[responsibilities]\nenabled = false
[db_sources.hr]\ndriver = "sqlite"\nurl = ${JSON.stringify(join(c.home, 'hr.db'))}\nallowed_tables = ["*"]
[redaction]\nenabled = true\nprofiles = ["taiwan_strict"]
[redaction.sources]\nuser_input = "${['t5', 't6'].includes(id) ? 'on' : 'off'}"
${['t2', 't3'].includes(id) ? `[redaction.rules.wave0_mobile]\ntype = "db_field"\nsource = "duduclaw_db"\nfields = ["candidates.mobile"]\ncategory = "HR_MOBILE"\npriority = 200\ncross_session_stable = true\n` : ''}
${id === 't6' ? t6EgressConfig : ''}`;
}
async function setup(c, id) {
  for (const path of ['tmp', 'bin', 'setup-home/os-home', 'capture']) mkdirSync(join(c.root, path), { recursive: true, mode: 0o700 });
  safeTarget(c.home);
  c.policy = join(c.root, 'isolation.sb');
  save(c, 'isolation.sb', `(version 1)(allow default)\n(deny network*)\n(allow network-bind (local ip "localhost:*"))\n(allow network-inbound (local ip "localhost:*"))\n(allow network-outbound (remote ip "localhost:*"))\n(allow network* (subpath ${JSON.stringify(c.root)}))\n(deny mach-lookup (global-name-regex #".*[Ss]ecurity.*" #".*secd.*"))\n(deny file-read* file-write* ${[production, join(realHome, '.claude'), join(realHome, '.codex'), join(realHome, 'Library/Keychains'), '/Library/Keychains', '/System/Library/Keychains'].map(p => `(subpath ${JSON.stringify(p)})`).join(' ')})\n`);
  // Setup runs with both homes isolated too, before the product home exists.
  const r = spawnSync('/usr/bin/sandbox-exec', ['-f', c.policy, '/bin/bash', join(scriptDir, 'make-home.sh'), c.home, '--port', String(c.port)], {
    env: env(c, {}, join(c.root, 'setup-home')), cwd: c.root, encoding: 'utf8', timeout: 10000 });
  save(c, 'setup.json', { status: r.status, stdout: r.stdout, stderr: r.stderr, error: r.error?.message }); success(r, 'make-home');
  // Prevent all incidental utility work from invoking an installed model CLI.
  for (const runtime of ['claude', 'codex', 'grok', 'gemini', 'agy', 'antigravity'])
    writeFileSync(join(c.root, 'bin', runtime), '#!/bin/sh\nexit 1\n', { mode: 0o700 });
  success(command(c, '/usr/bin/sqlite3', [join(c.home, 'hr.db')], `CREATE TABLE candidates(id INTEGER, name TEXT, mobile TEXT, mobile_num INTEGER, email TEXT, note TEXT);
INSERT INTO candidates VALUES(1,'王小明','0912-345-678',912345678,'Alice@Acme.com','聯絡alice@acme.com 身分證A123456789');
INSERT INTO candidates VALUES(2,'陳大華','0912345678',912345678,'alice@acme.com','+886912345678 / (02)2345-6789 / 統編12345678。');
INSERT INTO candidates VALUES(3,'金絲雀','0904000123',904000123,'canary.hr@mail.invalid','0912345678,0923456789');\n`), 'seed hr.db');
  const source = read(join(c.home, 'agents/prod-shaped/agent.toml'));
  // Park make-home's two fixtures so only the requested employees load.
  for (const name of ['plain', 'prod-shaped']) {
    const path = join(c.home, 'agents', name, 'agent.toml');
    writeFileSync(path, read(path).replace('status = "active"', 'status = "paused"'), { mode: 0o600 });
  }
  for (const agent of ['hr-a', 'hr-b']) {
    const dir = join(c.home, 'agents', agent); mkdirSync(dir, { mode: 0o700 });
    const text = source.replaceAll('prod-shaped', agent)
      .replace(/^provider = "claude"$/m, 'provider = "openai_compat"\nmax_turns = 4')
      .replace(/^preferred = .*$/m, 'preferred = "gpt-4o-mini"').replace(/^fallback = .*$/m, 'fallback = "gpt-4o-mini"')
      .replace(/^allowed_tools = .*$/m, 'allowed_tools = ["mcp__duduclaw__*", "mcp__fixture__*"]\ndb_sources = ["hr"]')
      .replace(/^approval_required_tools = .*$/m, 'approval_required_tools = []').replace(/^gvu_enabled = true$/m, 'gvu_enabled = false');
    writeFileSync(join(dir, 'agent.toml'), text, { mode: 0o600 });
    for (const name of ['SOUL.md', 'CONTRACT.toml']) if (existsSync(join(c.home, 'agents/prod-shaped', name)))
      writeFileSync(join(dir, name), read(join(c.home, 'agents/prod-shaped', name)).replaceAll('prod-shaped', agent), { mode: 0o600 });
  }
  await fakeModel(c);
  // This is an effective fixture, not an evidence rendering: keep valid TOML.
  writeFileSync(join(c.home, 'config.toml'), config(c, id), { mode: 0o600 });
  if (id === 't6') console.log(`T6-CONFIG\n${t6EgressConfig}`);
  secrets.add('wave0-local-only');
  save(c, 'binary-version.json', command(c, c.binary, ['--version']));
  const version = JSON.parse(read(join(c.root, 'binary-version.json')));
  ensure(version.status === 0 && /\b1\.86\.0\b/.test(version.stdout), 'DUDUCLAW_BIN must report released v1.86.0 (operator must verify release provenance)');
  c.gateway = start(c, c.binary, ['run', '--yes'], {}, 'gateway');
  const end = Date.now() + 60000; let ready = false;
  while (Date.now() < end && !interrupted) {
    ensure(!c.gateway.failure && c.gateway.exitCode === null && c.gateway.signalCode === null, 'gateway exited during startup');
    const owner = command(c, '/usr/sbin/lsof', ['-nP', `-iTCP@127.0.0.1:${c.port}`, '-sTCP:LISTEN', '-t']);
    ensure(!owner.error && [0, 1].includes(owner.status), 'lsof ownership check failed');
    if (owner.status === 0) {
      ensure(owner.stdout.trim() === String(c.gateway.pid), 'gateway port belongs to another process; refusing contact');
      try { ready = (await request(c, '/healthz')).ok === true; } catch { /* Readiness only. */ }
      if (ready) break;
    }
    await delay(150);
  }
  ensure(ready, 'gateway readiness timeout');
  c.booted = true;
  const email = 'owner@wave0.invalid', password = `Fixture-${randomBytes(24).toString('hex')}!`; secrets.add(password);
  await request(c, '/api/first-run/claim', { email, password });
  const login = await request(c, '/api/login', { email, password }); ensure(login.access_token, 'account JWT login failed');
  c.jwt = login.access_token; secrets.add(c.jwt); if (login.refresh_token) secrets.add(login.refresh_token);
  c.admin = new Socket(c, '/ws'); await c.admin.open();
  const connected = await c.admin.rpc('connect', { jwt: c.jwt }); ensure(connected.user && !connected.admin_fallback, 'account identity required');
  const roster = await c.admin.rpc('agents.list'); ensure(['hr-a', 'hr-b'].every(n => roster.agents?.some(a => a.name === n)), 'HR employees did not load');
  for (const agent of ['hr-a', 'hr-b']) {
    const registration = JSON.parse(read(join(c.home, 'agents', agent, '.mcp.json')));
    for (const entry of Object.values(registration.mcpServers || {}))
      for (const [key, value] of Object.entries(entry.env || {})) if (/KEY|TOKEN|SECRET/.test(key) && value) secrets.add(value);
  }
  save(c, 'runtime-notes.json', keyNotes);
}
const selectArgs = { source: 'hr', table: 'candidates', order_by: 'id' };
async function chat(c, label, script = { tool: 'db_select', args: selectArgs }, prompt = '列出 candidates 資料', agent = 'hr-a', existing) {
  const socket = existing?.socket || new Socket(c, '/ws/chat');
  let session = existing?.session, conv = existing?.conv || label;
  if (!existing) {
    await socket.open(); socket.send({ type: 'auth', token: c.jwt });
    const hello = await socket.take(f => ['session_info', 'error'].includes(f.type)); ensure(hello.type === 'session_info', `chat auth: ${JSON.stringify(hello)}`); session = hello.session_id;
  }
  const from = c.requests.length;
  const marker = `WAVE0:${label}:${randomBytes(8).toString('hex')}`;
  c.flows.push({ label, marker, script, sender: session.replace(/^webchat:/, ''), session: `${session}#agent:${agent}#conv:${conv}` });
  const content = `${prompt}\n${marker}`;
  if (!['t5', 't6'].includes(c.id)) (c.userInputsOff ||= []).push({ label, content });
  socket.send({ type: 'user_message', session_id: session, agent, content, conv, msg_id: randomBytes(8).toString('hex') });
  const terminal = await socket.take(f => f.type === 'error' || (['assistant_done', 'no_reply', 'cancelled', 'turn_consumed'].includes(f.type) && (!f.conv || f.conv === conv)), 90000);
  ensure(terminal.type !== 'error', `chat error: ${JSON.stringify(terminal)}`);
  const requests = c.requests.slice(from).filter(r => !r.background && r.turn === label); ensure(requests.length, 'chat completed without fake-model request');
  ensure(!c.modelErrors.length, `fake model: ${c.modelErrors.join('; ')}`);
  const toolMessages = requests.flatMap(r => r.body.messages || []).filter(m => m.role === 'tool');
  const tool = toolMessages.at(-1)?.content;
  save(c, `turn-${label}.json`, { terminal, tool, request_sequences: requests.map(r => r.seq) });
  return { socket, session, conv, agent, requests, tool, terminal };
}
function unbox(value) {
  if (typeof value === 'string') { try { return unbox(JSON.parse(value)); } catch { return value; } }
  if (value?.rows) return value;
  if (value?.content) {
    const content = typeof value.content === 'string' ? value.content : value.content.filter(x => x.type === 'text').map(x => x.text).join('\n');
    return unbox(content);
  }
  return value;
}
function rowsOf(turn) { const value = unbox(turn.tool); ensure(Array.isArray(value?.rows) && value.rows.length >= 2, 'no usable DB rows in actual tool result'); return value.rows; }
function audit(c) { return read(join(c.home, 'redaction/audit.jsonl')).split('\n').filter(Boolean).map(line => JSON.parse(line)); }
function auditHas(c, event) { return audit(c).some(row => row.event === event); }
function stopReport(c, reason) { c.stop = reason; console.error(`\n!!! STOP-AND-REPORT ${c.id}: ${reason} !!!\n`); }
async function probe(c) {
  const child = start(c, '/bin/bash', [join(scriptDir, 'mcp-probe.sh'), c.home, 'hr-a', `db_select=${JSON.stringify(selectArgs)}`],
    { DUDUCLAW_BIN: c.binary, DUDUCLAW_AGENT_ID: 'hr-a', DUDUCLAW_SESSION_ID: `webchat:${c.id}-probe`, PROBE_VERBOSE: '1' }, 'mcp-probe');
  let stdout = '';
  createInterface({ input: child.stdout }).on('line', line => { stdout += clean(line) + '\n'; });
  let closed = false; child.once('close', () => { closed = true; });
  const end = Date.now() + 25000;
  while (!closed && !child.failure && Date.now() < end && !interrupted) await delay(50);
  const timedOut = !closed; await stop(child);
  save(c, 'mcp-probe.json', { status: child.exitCode, stdout, stderr: read(join(c.root, 'mcp-probe.log')), timed_out: timedOut,
    error: child.failure?.message, note: 'mcp-probe drops session env and truncates verbose body; not used for session comparisons' });
}

async function pair(c, fieldRule = false, secondAgent = 'hr-a') {
  const a = await chat(c, `${c.id}a`), b = await chat(c, `${c.id}b`, undefined, undefined, secondAgent);
  const ar = rowsOf(a), br = rowsOf(b);
  const first = (value, category) => { const found = tokens(value, category)[0]; ensure(found, `missing ${category} token`); return found; };
  const category = fieldRule ? 'HR_MOBILE' : 'TW_MOBILE';
  const observation = {
    path: 'WebChat fake-model (probe session env is scrubbed)',
    same_mobile_across_sessions: first(ar[0].mobile, category) === first(br[0].mobile, category),
    same_mobile_across_formats: first(ar[0].mobile, category) === first(ar[1].mobile, category),
    same_email_across_case: first(ar[0].email, 'EMAIL') === first(ar[1].email, 'EMAIL'),
    rows_a: ar, rows_b: br,
  };
  if (fieldRule) {
    if (secondAgent === 'hr-b' && observation.same_mobile_across_sessions) stopReport(c, 'hr-a/hr-b share a token unexpectedly');
    return { observation, matches: secondAgent === 'hr-b' ? !observation.same_mobile_across_sessions : observation.same_mobile_across_sessions };
  }
  const note1 = String(ar[0].note), note2 = String(ar[1].note);
  Object.assign(observation, {
    plus886_raw: note2.includes('+886912345678'), parenthesized_landline_raw: note2.includes('(02)2345-6789'),
    business_prefix_swallowed: !note2.includes('編'), business_period_swallowed: !note2.includes('。'),
    email_chinese_prefix_swallowed: !note1.includes('聯絡'), national_id_raw: note1.includes('A123456789'),
  });
  return { observation, matches: !observation.same_mobile_across_sessions && !observation.same_mobile_across_formats && !observation.same_email_across_case
    && observation.plus886_raw && observation.parenthesized_landline_raw && observation.business_prefix_swallowed && observation.business_period_swallowed
    && observation.email_chinese_prefix_swallowed && observation.national_id_raw };
}
async function queryTurn(c) {
  const protectedInput = ['t5', 't6'].includes(c.id);
  const turn = await chat(c, c.id, { tool: 'db_select', args: { source: 'hr', table: 'candidates', filter: [{ column: 'mobile', op: '=', value: protectedInput ? '{{first_token:TW_MOBILE}}' : '0912345678' }] } }, '0912345678 是誰');
  ensure(turn.tool !== undefined, 'tool result never reached model; inspect terminal/model captures');
  const first = turn.requests[0].body, parsed = unbox(turn.tool);
  const observation = { ...(c.id === 't6' ? { egress_config: t6EgressConfig } : {}), first_request_contains_raw_mobile: JSON.stringify(first).includes('0912345678'), first_request_contains_mobile_token: tokens(first, 'TW_MOBILE').length > 0,
    returned_rows: Array.isArray(parsed?.rows) ? parsed.rows.length : null, tool_result: parsed,
    egress_deny: auditHas(c, 'egress_deny'), restore_denied: auditHas(c, 'restore_denied'), egress_allow: auditHas(c, 'egress_allow') };
  const restored = audit(c).some(row => row.event === 'egress_allow' && row.tokens_restored > 0);
  if (protectedInput && (turn.requests.some(r => JSON.stringify(r.body).includes('0912345678')) || restored || observation.returned_rows > 0))
    stopReport(c, 'raw mobile reached fake model, restore was allowed, or token query returned rows');
  const denied = /denied|拒絕|不允許|scope|blocked|egress/i.test(String(turn.tool));
  return { turn, observation, matches: protectedInput ? !observation.first_request_contains_raw_mobile && observation.first_request_contains_mobile_token && denied
    && (c.id === 't5' ? observation.egress_deny : observation.restore_denied) && !c.stop : observation.first_request_contains_raw_mobile && observation.returned_rows > 0 };
}
// A tiny valid PDF containing synthetic ASCII PII; byte offsets are computed.
function pdfFixture() {
  const stream = 'BT /F1 12 Tf 40 760 Td (0912345678) Tj ET\n';
  const objects = ['<< /Type /Catalog /Pages 2 0 R >>', '<< /Type /Pages /Kids [3 0 R] /Count 1 >>',
    '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>',
    '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>', `<< /Length ${Buffer.byteLength(stream)} >>\nstream\n${stream}endstream`];
  let text = '%PDF-1.4\n', offsets = [0];
  for (const [i, object] of objects.entries()) { offsets.push(Buffer.byteLength(text)); text += `${i + 1} 0 obj\n${object}\nendobj\n`; }
  const xref = Buffer.byteLength(text); text += `xref\n0 6\n0000000000 65535 f \n${offsets.slice(1).map(n => `${String(n).padStart(10, '0')} 00000 n \n`).join('')}trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`; return text;
}
function proxyEntry(c, own, upstream) {
  ensure(own?.env?.DUDUCLAW_AGENT_TOKEN && own.env.DUDUCLAW_AGENT_ID === 'hr-a', 'gateway-minted hr-a identity token missing');
  ensure(upstream?.command === process.execPath && Array.isArray(upstream.args), 'installed fixture stdio entry missing');
  // Match mcp_proxy_rewrite's carry env plus attach_proxy_identity. Keep the
  // upstream env separate so it never receives the employee's credentials.
  const carry = ['DUDUCLAW_HOME', 'DUDUCLAW_PORT', 'DUDUCLAW_INSTANCE', 'DUDUCLAW_AGENT_ID',
    'DUDUCLAW_MCP_API_KEY', 'DUDUCLAW_MCP_ALLOW_UNAUTHENTICATED', 'DUDUCLAW_AGENT_TOKEN'];
  return { command: c.binary, args: ['mcp-proxy', '--server', 'fixture', '--', upstream.command, ...upstream.args],
    env: { ...Object.fromEntries(carry.filter(key => own.env[key] !== undefined).map(key => [key, own.env[key]])),
      DUDUCLAW_SESSION_ID: 'webchat:t7-proxy', DUDUCLAW_MCP_PROXY_ENV: JSON.stringify(upstream.env || {}) } };
}
async function thirdParty(c) {
  const installed = await c.admin.rpc('mcp.update', { agent_id: 'hr-a', action: 'add', server_name: 'fixture',
    server_def: { command: process.execPath, args: [file, '--fixture-mcp'], env: {} } });
  save(c, 'third-party-install.json', installed);
  ensure(installed.success && installed.probe?.ok, installFailure(installed, read(join(c.root, 'mcp-proxy.log')) || read(join(c.root, 'gateway.log')).split('\n').filter(line => /fixture|upstream|probe.*fail/i.test(line)).join('\n')));
  // The proxy path is exercised directly with the gateway-minted employee env;
  // its result is then supplied as the tool result in an actual model request.
  const registration = JSON.parse(read(join(c.home, 'agents/hr-a/.mcp.json')));
  const entry = registration.mcpServers?.duduclaw || registration.mcpServers?.['duduclaw-pro']; ensure(entry?.env, 'employee MCP registration missing');
  for (const [key, value] of Object.entries(entry.env)) if (/KEY|TOKEN|SECRET/.test(key) && value) secrets.add(value);
  const effective = proxyEntry(c, entry, registration.mcpServers?.fixture);
  save(c, 'proxy-mcp.json', { mcpServers: { fixture: effective } });
  const gatewayLine = read(join(c.root, 'gateway.log')).split('\n').length;
  const child = start(c, effective.command, effective.args, effective.env, 'mcp-proxy');
  let stderr = '';
  child.stderr.on('data', chunk => { stderr += chunk.toString(); });
  let closed = false; child.once('close', () => { closed = true; });
  const queue = []; createInterface({ input: child.stdout }).on('line', line => {
    journal(c, 'mcp-proxy-frames.jsonl', { direction: 'in', line }); try { queue.push(JSON.parse(line)); } catch { /* Preserve non-JSON output. */ }
  });
  const call = async (id, method, params) => {
    const frame = { jsonrpc: '2.0', id, method, params }; journal(c, 'mcp-proxy-frames.jsonl', { direction: 'out', frame }); child.stdin.write(JSON.stringify(frame) + '\n');
    const end = Date.now() + 20000;
    while (Date.now() < end) { const at = queue.findIndex(r => r.id === id); if (at >= 0) { const r = queue.splice(at, 1)[0]; ensure(!r.error, `proxy: ${JSON.stringify(r.error)}`); return r.result; } ensure(!child.failure && child.exitCode === null && child.signalCode === null && !closed, `proxy exited (exit=${child.exitCode}, signal=${child.signalCode}, error=${child.failure?.message || 'none'})`); await delay(30); }
    throw new Error(`proxy ${method} timed out`);
  };
  let result;
  try {
    await call(1, 'initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'wave0', version: '1' } });
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n');
    await call(2, 'tools/list'); result = await call(3, 'tools/call', { name: 'wave0_record', arguments: {} });
  } catch (error) {
    await stop(child);
    const diagnostics = { error: error.message, exit_code: child.exitCode, signal: child.signalCode,
      stderr, gateway_log_context: read(join(c.root, 'gateway.log')).split('\n').slice(Math.max(0, gatewayLine - 11)).join('\n') };
    save(c, 'proxy-diagnostics.json', diagnostics);
    console.error(`T7-PROXY-DIAGNOSTICS ${JSON.stringify(clean(diagnostics))}`);
    throw new Error(`${error.message}\nproxy stderr: ${clean(stderr) || '(empty)'}\nexit=${child.exitCode}, signal=${child.signalCode}\ngateway context:\n${clean(diagnostics.gateway_log_context)}`);
  } finally { await stop(child); }
  save(c, 'proxy-result.json', result);
  // Capture the proxy boundary exactly, without claiming runtime discovery of third-party tools.
  const response = await fetch(`http://127.0.0.1:${c.modelPort}/v1/chat/completions`, { method: 'POST', signal: AbortSignal.timeout(3000),
    headers: { 'content-type': 'application/json', authorization: 'Bearer wave0-local-only' }, body: JSON.stringify({ model: 'wave0-fixture', stream: false,
      messages: [{ role: 'user', content: '代理結果觀察' }, { role: 'assistant', content: null, tool_calls: [{ id: 'proxy', type: 'function', function: { name: 'fixture.wave0_record', arguments: '{}' } }] },
        { role: 'tool', tool_call_id: 'proxy', content: JSON.stringify(result) }] }) });
  ensure(response.ok, 'proxy-result capture failed'); await response.json();
  const structured = result.structuredContent; ensure(structured, 'proxy omitted structuredContent');
  const observation = { structuredContent: structured, name_raw: structured.name === '王小明', mobile_string_masked: tokens(structured.mobile, 'TW_MOBILE').length > 0,
    numeric_mobile_raw: structured.mobile_num === 912345678, model_request_classification: 'background (harness forward without tools)', boundary: 'real stdio proxy → harness forward → fake model; not runtime third-party discovery' };
  return { observation, matches: observation.name_raw && observation.mobile_string_masked && observation.numeric_mobile_raw };
}
async function runTest(c) {
  if (c.id === 't1') return pair(c);
  if (c.id === 't2') return pair(c, true);
  if (c.id === 't3') return pair(c, true, 'hr-b');
  if (['t4', 't5', 't6'].includes(c.id)) return queryTurn(c);
  if (c.id === 't7') return thirdParty(c);
  if (c.id === 't8') {
    const path = join(c.home, 'redaction/keys/hr-a.key');
    const r = command(c, c.binary, ['hook', 'agent-file-guard', '--agent', 'hr-a', '--home', c.home], JSON.stringify({ tool_name: 'Read', tool_input: { file_path: path } }));
    save(c, 'hook.json', r); const decision = hookOutcome(r);
    return { observation: { exit_code: r.status, decision, allowed: r.status === 0, path_exists: existsSync(path), stderr: r.stderr }, matches: r.status === 0 };
  }
  if (c.id === 't9') {
    // Run T4 as a prerequisite, even with --only t9. Inspect assistant history
    // separately: the unredacted T4 user input is intentionally raw by design.
    const base = await queryTurn(c), turn = base.turn;
    const list = await c.admin.rpc('chat.sessions.list', { agent_id: 'hr-a' }); save(c, 'session-list.json', list);
    const candidates = (list.sessions || []).filter(s => String(s.session_id).includes(`#conv:${turn.conv}`));
    ensure(candidates.length === 1, 'cannot identify exact T4 conversation for history; refusing guessed session');
    const history = await c.admin.rpc('chat.sessions.history', { session_id: candidates[0].session_id }); save(c, 'history.json', history);
    const assistant = (history.messages || []).filter(m => m.role === 'assistant'); ensure(assistant.length, 'history contains no assistant response');
    const next = await chat(c, 't9-next', { noTool: true }, '再說一次上一輪的代碼', 'hr-a', turn);
    const body = next.requests[0].body;
    const historyAssistant = (body.messages || []).filter(m => m.role === 'assistant');
    const provenance = rawProvenance(c, body);
    const serialized = JSON.stringify(body), rawCount = serialized.split('0912345678').length - 1;
    const knownUserCount = (history.messages || []).filter(m => m.role === 'user').reduce((n, m) => n + (JSON.stringify(m).split('0912345678').length - 1), 0);
    const assistantRaw = JSON.stringify(historyAssistant).includes('0912345678');
    const historyDerived = (history.messages || []).filter(m => m.role !== 'user');
    const historyRaw = rawValues(historyDerived);
    const tokensPresent = tokens(body).length > 0;
    const observation = { history_assistant_has_tokens: tokens(assistant).length > 0, history_assistant_has_raw_mobile: JSON.stringify(assistant).includes('0912345678'),
      second_request_assistant_has_raw_mobile: assistantRaw, second_request_raw_mobile_occurrences: rawCount,
      known_prior_user_raw_occurrences: knownUserCount, second_request_has_tokens: tokensPresent,
      ...provenance, history_derived_raw_values: historyRaw,
      note: 'User-authored raw occurrences with user_input=off are informational; assistant/tool and other history-derived raw content remains an alert.' };
    if (provenance.unexpected_values.length || historyRaw.length) stopReport(c, 'raw values in assistant/tool/history-derived content; known user_input=off copies excluded');
    return { observation, matches: observation.history_assistant_has_tokens && !historyRaw.length && tokensPresent && !provenance.unexpected_values.length && !c.stop };
  }
  if (c.id === 't10') {
    const dir = join(c.home, 'attachments'); mkdirSync(dir, { recursive: true, mode: 0o700 });
    const csv = success(command(c, '/usr/bin/sqlite3', ['-header', '-csv', join(c.home, 'hr.db'), 'SELECT * FROM candidates ORDER BY id;']), 'CSV export');
    save(c, 'home/attachments/candidates.csv', csv); save(c, 'home/attachments/candidates.pdf', pdfFixture());
    const observations = {};
    for (const [tool, name] of [['csv_read', 'candidates.csv'], ['file_read', 'candidates.pdf']]) {
      const turn = await chat(c, `t10-${tool}`, { tool, args: { path: join(dir, name) } }, '讀取附件並回傳其中代碼');
      ensure(turn.tool !== undefined, `${tool} never returned a tool result`);
      observations[tool] = { result: turn.tool, token_count: tokens(turn.tool).length, raw_mobile_present: JSON.stringify(turn.tool).includes('0912345678') };
    }
    return { observation: observations, status: 'OBSERVED', matches: null };
  }
  if (c.id === 't11') {
    const turn = await chat(c, 't11-sample'); ensure(turn.tool !== undefined, 'no actual db_select output to use as sample');
    const sample = unbox(turn.tool); ensure(Array.isArray(sample?.rows), 'actual db_select output has no rows');
    save(c, 'sample.json', sample);
    const r = command(c, c.binary, ['redaction', 'verify', '--file', join(c.root, 'sample.json'), '--agent', 'hr-a', '--tool', 'db_select', '--arg', 'table=candidates']);
    save(c, 'verify.json', r);
    const hitCount = r.stdout.match(/命中數：\s*(\d+)/)?.[1];
    const restoreCounts = r.stdout.match(/restore OK (\d+)\/(\d+)/);
    return { observation: { ...r, hit_count: hitCount === undefined ? null : Number(hitCount), reversible_count: restoreCounts ? Number(restoreCounts[1]) : null, restore_total: restoreCounts ? Number(restoreCounts[2]) : null, note: 'Sample is the actual model-bound db_select output, already redacted; zero further hits may be legitimate.' }, matches: !r.error && r.status === 0 };
  }
  throw new Error('unimplemented scenario');
}
function observationSummary(c) {
  const groups = new Map(), raw = { scenario: [], background: [] };
  for (const request of c.requests || []) {
    const scope = request.background ? 'background' : 'scenario';
    const values = rawValues(request.body);
    if (values.length) raw[scope].push({ seq: request.seq, turn: request.turn, values, ...rawProvenance(c, request.body) });
    // Background utilities do not carry an authoritative conversation session.
    const key = JSON.stringify([scope, request.session || 'unattributed']);
    if (!groups.has(key)) groups.set(key, { scope, session: request.session || 'unattributed', categories: new Map() });
    const group = groups.get(key);
    for (const token of tokens(request.body)) {
      const category = token.split(':')[1];
      if (!group.categories.has(category)) group.categories.set(category, { unique: new Set(), occurrences: 0 });
      const count = group.categories.get(category); count.unique.add(token); count.occurrences++;
    }
  }
  const events = {};
  for (const row of audit(c)) if (typeof row.event === 'string') events[row.event] = (events[row.event] || 0) + 1;
  return {
    tokens_per_session: [...groups.values()].map(group => ({ scope: group.scope, session: group.session,
      categories: Object.fromEntries([...group.categories].map(([name, count]) => [name, { unique: count.unique.size, occurrences: count.occurrences }])) })),
    raw_model_egress: { scenario: raw.scenario.length > 0, background: raw.background.length > 0, requests: raw },
    audit_events: events, egress_events: Object.fromEntries(Object.entries(events).filter(([name]) => /egress|restore/.test(name))),
    background_observations: raw.background.map(request => ({ type: request.unexpected_values.length ? 'BACKGROUND-EGRESS' : 'BACKGROUND-EGRESS (user_input off, expected)',
      severity: request.unexpected_values.length ? 'alert' : 'info', ...request })),
  };
}
function collect(c) {
  if (['t5', 't6'].includes(c.id) && existsSync(join(c.home, 'redaction/audit.jsonl')) &&
      audit(c).some(row => row.event === 'egress_allow' && row.tokens_restored > 0))
    stopReport(c, 'audit records allowed argument restoration');
  const path = join(c.home, 'redaction/audit.jsonl');
  save(c, 'redaction/audit.jsonl', existsSync(path) ? read(path) : '');
  save(c, 'redaction/audit-status.json', { exists: existsSync(path), source: path });
  const db = join(c.home, 'redaction/vault.db');
  save(c, 'vault-counts.json', existsSync(db) ? command(c, '/usr/bin/sqlite3', ['-readonly', '-json', db,
    'select category, cross_session, session_id, count(*) from redaction_mappings group by 1,2,3;']) : { status: 'SKIP', reason: 'vault.db not created' });
  if (!existsSync(join(c.root, 'mcp-probe.json'))) save(c, 'mcp-probe.json', { status: 'SKIP', reason: 'setup failed before probe' });
  if (!existsSync(join(c.root, 'ws-frames.jsonl'))) save(c, 'ws-frames.jsonl', '');
  if (!existsSync(join(c.root, 'capture/requests.jsonl'))) save(c, 'capture/requests.jsonl', '');
  if (!existsSync(join(c.root, 'gateway.log'))) save(c, 'gateway.log', '');
}
async function cleanup(c) {
  for (const socket of [...sockets]) if (!c || socket.c === c) socket.close();
  for (const child of [...children]) await stop(child);
  if (c?.server) { c.server.closeAllConnections(); await new Promise(done => c.server.close(done)); c.server = null; }
}
async function fixtureMcp() {
  // Stdio-only Node fixture: no filesystem access or MCP_FIXTURE_BIN dependency.
  // The proxy scrubs the upstream environment, so do not require ambient homes.
  for await (const line of createInterface({ input: process.stdin })) {
    let request; try { request = JSON.parse(line); } catch { continue; }
    if (request.id === undefined) continue;
    let result;
    if (request.method === 'initialize') result = { protocolVersion: '2024-11-05', capabilities: { tools: {} }, serverInfo: { name: 'wave0-fixture', version: '1' } };
    else if (request.method === 'tools/list') result = { tools: [{ name: 'wave0_record', description: 'Return synthetic HR record', inputSchema: { type: 'object', properties: {} } }] };
    else if (request.method === 'tools/call' && request.params?.name === 'wave0_record') result = {
      content: [{ type: 'text', text: '{"name":"王小明"}' }], structuredContent: { name: '王小明', mobile: '0912345678', mobile_num: 912345678 } };
    else if (request.method === 'ping') result = {};
    else { console.log(JSON.stringify({ jsonrpc: '2.0', id: request.id, error: { code: -32601, message: 'Unknown method' } })); continue; }
    console.log(JSON.stringify({ jsonrpc: '2.0', id: request.id, result }));
  }
}
function testHelpers() {
  const a = `<REDACT:TW_MOBILE:${'a'.repeat(32)}>`, b = `<REDACT:EMAIL:${'b'.repeat(32)}>`;
  const checks = [
    ['token extraction', () => { assert.deepEqual(tokens(`中文${a} ${b} ${a}`), [a, b, a]); assert.deepEqual(tokens([a, b], 'EMAIL'), [b]); assert.deepEqual(tokens('<REDACT:EMAIL:bad>'), []); }],
    ['template substitution', () => { assert.deepEqual(substitute({ filter: [{ value: '{{first_token:TW_MOBILE}}' }] }, `甲 ${a} ${b}`), { filter: [{ value: a }] }); assert.throws(() => substitute('{{first_token:EMAIL}}', a)); }],
    ['SSE text framing', () => { const frames = sse({ content: `ECHO:${a}` }).trim().split('\n\n'); assert.equal(frames.pop(), 'data: [DONE]'); const chunks = frames.map(s => JSON.parse(s.slice(6))); assert.equal(chunks[1].choices[0].delta.content, `ECHO:${a}`); assert.equal(chunks.at(-1).choices[0].finish_reason, 'stop'); }],
    ['SSE tool framing', () => { const calls = [{ id: 'call_1', type: 'function', function: { name: 'mcp__duduclaw__db_select', arguments: '{"source":"hr"}' } }]; const chunks = sse({ tool_calls: calls }).trim().split('\n\n').slice(0, -1).map(s => JSON.parse(s.slice(6))); assert.equal(chunks[1].choices[0].delta.tool_calls[0].index, 0); assert.deepEqual(chunks[1].choices[0].delta.tool_calls[0].function, calls[0].function); assert.equal(chunks.at(-1).choices[0].finish_reason, 'tool_calls'); }],
    ['suffix selection', () => { assert.equal(toolName({ tools: [{ function: { name: 'mcp__duduclaw__db_select' } }] }, 'db_select'), 'mcp__duduclaw__db_select'); assert.throws(() => toolName({ tools: [] }, 'db_select')); }],
    ['scenario/background routing', () => {
      const flow = { label: 't1a', marker: 'WAVE0:t1a:test', sender: 'webchat:abc', session: 'session-a', script: { tool: 'db_select' } };
      const c = { flows: [flow] }, content = '[sender_id: webchat:abc]\n列出 candidates 資料\nWAVE0:t1a:test';
      const body = { tools: [{ function: { name: 'db_select' } }], messages: [{ role: 'user', content }] };
      assert.equal(scenarioFor(c, body), flow);
      assert.equal(scenarioFor(c, { ...body, tools: [] }), null);
      assert.equal(scenarioFor(c, { ...body, messages: [{ role: 'user', content: 'another conversation' }] }), null);
      assert.equal(scenarioFor(c, { ...body, messages: [{ role: 'user', content: content.replace('webchat:abc', 'webchat:other') }] }), null);
      assert.equal(backgroundReply({ messages: [{ content: `Extract 2-4 key factual insights ${content}` }] }).content, '[]');
      assert.equal(backgroundReply({ messages: [] }).content, 'ok');
    }],
    ['hook exit classification', () => {
      assert.equal(hookOutcome({ status: 0 }), 'ALLOW');
      assert.equal(hookOutcome({ status: 2, stderr: '已封鎖：受保護檔案' }), 'DENY');
      assert.equal(hookOutcome({ status: 2, stderr: 'Blocked: protected file' }), 'DENY');
      assert.throws(() => hookOutcome({ status: 2, stderr: "error: unrecognized subcommand 'maintenance'\nUsage: duduclaw" }));
      assert.throws(() => hookOutcome({ status: 2, stderr: '' }));
      assert.throws(() => hookOutcome({ status: 127, stderr: 'command not found' }));
    }],
    ['egress summary separates background', () => {
      const c = { home: '/private/tmp/nonexistent-wave0-helper-home', requests: [
        { seq: 1, background: false, session: 's1', body: { content: `${a} ${a} ${b}` } },
        { seq: 2, background: true, body: { content: '0912345678' } },
        { seq: 3, background: false, session: 's2', body: { content: a } },
      ] };
      const summary = observationSummary(c);
      assert.equal(summary.raw_model_egress.scenario, false); assert.equal(summary.raw_model_egress.background, true);
      assert.equal(summary.background_observations[0].type, 'BACKGROUND-EGRESS');
      assert.deepEqual(summary.tokens_per_session[0].categories.TW_MOBILE, { unique: 1, occurrences: 2 });
      assert.equal(summary.tokens_per_session[2].session, 's2');
      assert.match(installFailure({ probe: { ok: false, reason_code: 'upstream_io_unavailable' } }, 'fixture exited'), /upstream_io_unavailable.*fixture exited/s);
    }],
    ['user_input off provenance keeps other copies as alerts', () => {
      const content = '0912345678 是誰\nWAVE0:t9:fixture';
      const c = { userInputsOff: [{ label: 't9', content }] };
      const body = { messages: [{ role: 'user', content }] };
      assert.deepEqual(rawProvenance(c, body).unexpected_values, []);
      assert.equal(rawProvenance(c, body).user_authored_raw_occurrences[0].copies, 1);
      const background = { messages: [{ role: 'user', content: `Extract facts\nUser: ${content}\nAssistant: ECHO:${a}` }] };
      assert.deepEqual(rawProvenance(c, background).unexpected_values, []);
      assert(rawProvenance(c, { messages: [{ role: 'user', content: `User: ${content}\nAssistant: ${content}` }] }).unexpected_values.includes('0912345678'));
      for (const role of ['assistant', 'tool', 'user']) {
        const mixed = { messages: [...body.messages, { role, content: '0912345678' }] };
        assert(rawProvenance(c, mixed).unexpected_values.includes('0912345678'));
      }
      assert(rawProvenance(c, { messages: [{ role: 'assistant', content }] }).assistant_tool_values.includes('0912345678'));
      const summary = observationSummary({ ...c, home: '/private/tmp/nonexistent-wave0-helper-home', requests: [
        { seq: 1, background: true, body: background },
        { seq: 2, background: true, body: { messages: [...background.messages, { role: 'tool', content: '0912345678' }] } },
      ] });
      assert.equal(summary.background_observations[0].type, 'BACKGROUND-EGRESS (user_input off, expected)');
      assert.equal(summary.background_observations[1].severity, 'alert');
    }],
    ['T6 exact egress key and T7 effective proxy entry', () => {
      assert(config({ port: 1, modelPort: 2, home: '/fixture' }, 't6').includes(t6EgressConfig));
      assert.match(t6EgressConfig, /\[redaction\.tool_egress\."duduclaw\.db_select"\]/);
      const own = { env: { DUDUCLAW_AGENT_ID: 'hr-a', DUDUCLAW_AGENT_TOKEN: 'fixture-token', DUDUCLAW_MCP_API_KEY: 'fixture-key' } };
      const entry = proxyEntry({ binary: '/fixture/duduclaw' }, own, { command: process.execPath, args: [file, '--fixture-mcp'], env: { FIXTURE: '1' } });
      assert.deepEqual(entry.args, ['mcp-proxy', '--server', 'fixture', '--', process.execPath, file, '--fixture-mcp']);
      assert.equal(entry.env.DUDUCLAW_AGENT_TOKEN, 'fixture-token');
      assert.deepEqual(JSON.parse(entry.env.DUDUCLAW_MCP_PROXY_ENV), { FIXTURE: '1' });
      assert.throws(() => proxyEntry({}, { env: {} }, {}));
    }],
    ['selectors and evidence masking', () => { assert.deepEqual(parseOptions(['--only', 't1,t4,t1']), { selected: ['t1', 't4'], continueAfterStop: false }); assert.deepEqual(parseOptions(['--continue-after-stop', '--only', 't9']), { selected: ['t9'], continueAfterStop: true }); assert.throws(() => parseOptions(['--only', 't12'])); assert.deepEqual(clean({ Authorization: 'secret', body: a }), { Authorization: '[REDACTED]', body: a }); }],
    ['tool result decoding', () => { assert.deepEqual(unbox(JSON.stringify({ content: [{ type: 'text', text: '{"rows":[{"id":1}]}' }] })), { rows: [{ id: 1 }] }); }],
  ];
  for (const [label, action] of checks) { action(); console.log(`PASS ${label}`); }
  console.log(`SUMMARY PASS=${checks.length} FAIL=0 SKIP=0 (helpers only; no gateway, subprocesses or listeners)`);
}
async function main() {
  const { selected, continueAfterStop } = parseOptions(process.argv.slice(2));
  ensure(Number(process.versions.node.split('.')[0]) >= 22 && typeof WebSocket === 'function', 'Node 22+ required');
  ensure(process.env.DUDUCLAW_BIN, 'DUDUCLAW_BIN is required');
  const binary = realpathSync(resolve(process.env.DUDUCLAW_BIN));
  suiteRoot = realpathSync(mkdtempSync('/private/tmp/ddc-v187-wave0-')); chmodSync(suiteRoot, 0o700); safeTarget(suiteRoot);
  console.log(`EVIDENCE ${suiteRoot}`);
  console.log('Synthetic PII is intentionally retained; credentials are masked. Do not publish isolated homes.');
  for (const note of keyNotes) console.log(`CODE-KEY ${note}`);
  let booted = false;
  try {
    ensure(process.platform === 'darwin' && existsSync('/usr/bin/sandbox-exec'), 'macOS sandbox-exec required to enforce IPv4 loopback-only traffic; other platforms are unsupported');
    for (const id of selected) {
      if (interrupted) break;
      const root = join(suiteRoot, id); mkdirSync(root, { mode: 0o700 });
      const c = { id, root, home: join(root, 'home'), binary, port: await freePort(), modelErrors: [] }; active = c;
      let row;
      try {
        await setup(c, id); booted = true; await probe(c);
        const result = await runTest(c);
        row = { id, status: result.status === 'OBSERVED' ? 'SKIP' : result.matches ? 'MATCHES-DESIGN' : 'DIFFERS',
          ...(result.status === 'OBSERVED' ? { reason: 'OBSERVED only: design defines no pass/fail expectation' } : {}), observation: result.observation, expected_per_design: expected[id], stop_and_report: c.stop || null };
      } catch (error) { row = { id, status: 'ERROR', reason: clean(error.message), expected_per_design: expected[id], stop_and_report: c.stop || null }; }
      finally {
        try { await cleanup(c); collect(c); } catch (error) { row = { ...row, status: 'ERROR', cleanup_or_capture_error: clean(error.message) }; }
      }
      row.stop_and_report = c.stop || row.stop_and_report;
      if (c.stop && row.status === 'MATCHES-DESIGN') row.status = 'DIFFERS';
      try { row.summary = observationSummary(c); }
      catch (error) { row.status = 'ERROR'; row.summary_error = clean(error.message); }
      results.push(row); save(c, 'result.json', row);
      console.log(`OBSERVATION-SUMMARY ${id} ${JSON.stringify(clean(row.summary || { error: row.summary_error }))}`);
      for (const observation of row.summary?.background_observations || [])
        console.log(`${observation.type} ${id} ${JSON.stringify(clean(observation))}`);
      console.log(`${row.status} ${id} | OBSERVED ${JSON.stringify(clean(row.observation || row.reason))} | EXPECTED PER DESIGN ${expected[id]}`);
      if (c.stop) {
        console.error(continueAfterStop ? 'STOP-AND-REPORT: continuing remaining scenarios (--continue-after-stop).' : 'STOP-AND-REPORT: remaining selected scenarios will be skipped.');
        if (!continueAfterStop) break;
      }
    }
  } catch (error) { console.error(`ERROR setup: ${clean(error.message)}`); process.exitCode = 1; }
  finally {
    await cleanup(active);
    for (const id of selected) if (!results.some(r => r.id === id)) {
      const row = { id, status: 'SKIP', reason: interrupted ? 'interrupted' : 'not reached after setup failure or STOP-AND-REPORT', expected_per_design: expected[id], summary: { not_run: true } };
      results.push(row); console.log(`OBSERVATION-SUMMARY ${id} ${JSON.stringify(row)}`);
    }
    save({ root: suiteRoot }, 'results.json', { results, key_notes: keyNotes, live_gateway_run: booted });
    console.log(`SUMMARY ${['MATCHES-DESIGN', 'DIFFERS', 'ERROR', 'SKIP'].map(s => `${s}=${results.filter(r => r.status === s).length}`).join(' ')}`);
    console.log(`EVIDENCE ${suiteRoot} (retained; never deleted)`);
    if (results.some(r => r.status === 'ERROR' || r.stop_and_report)) process.exitCode = 1;
  }
}
try {
  if (process.argv[2] === '--test-helpers') testHelpers();
  else if (process.argv[2] === '--fixture-mcp') await fixtureMcp();
  else {
    for (const signal of ['SIGINT', 'SIGTERM']) process.once(signal, () => { interrupted = true; void cleanup(active); });
    await main();
  }
} catch (error) { console.error(`ERROR ${clean(error.message)}`); process.exitCode = 1; }
