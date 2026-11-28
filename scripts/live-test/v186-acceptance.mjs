#!/usr/bin/env node
// Node 22+, no npm dependencies. Run only from an operator shell.
// All gateway/model/MCP children are confined to loopback on macOS.
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { randomBytes, generateKeyPairSync, sign, verify, createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync, appendFileSync,
  existsSync, realpathSync, symlinkSync, unlinkSync, chmodSync, renameSync } from 'node:fs';
import net from 'node:net';
import { tmpdir, homedir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath, pathToFileURL } from 'node:url';

const file = fileURLToPath(import.meta.url);
const scriptDir = dirname(file);
const repo = resolve(scriptDir, '../..');
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
const children = new Set(), sockets = new Set(), secrets = new Set();
let context, lastRpcResponse, failures = 0;
const checks = [];
const scenarioNames = ['delegation-cas', 'member-key-policy', 'odoo-access', 'main-access-cas', 'approvals-decided', 'google-signin-cas', 'dashboard-assets'];
function check(value, message) { assert(value, message); }
function sanitise(value) {
  let text = String(value);
  for (const secret of secrets) if (secret) text = text.split(secret).join('[REDACTED]');
  return text.replace(/ddc_(?:run|member)_[A-Za-z0-9_-]+/g, '[REDACTED]')
    .replace(/eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+/g, '[REDACTED]')
    .replace(/((?:token|secret|password|credential|api[_-]?key|hash)["']?\s*[:=]\s*)[^\s,}]+/gi, '$1[REDACTED]')
    .replace(/[A-Za-z0-9_+/=-]{40,}/g, '[REDACTED]');
}
function artifact(name, value) {
  writeFileSync(join(context.root, name), JSON.stringify(redactArtifact(value), null, 2) + '\n', { mode: 0o600 });
}
function redactArtifact(value) {
  if (Array.isArray(value)) return value.map(redactArtifact);
  if (value && typeof value === 'object') return Object.fromEntries(Object.entries(value).map(([key, item]) =>
    [key, /^(?:password_hash|password|credential|access_token|refresh_token|secret|api_key)$/i.test(key) ? '[REDACTED]' : redactArtifact(item)]));
  return typeof value === 'string' ? sanitise(value) : value;
}
function report(status, id, what, evidence = '') {
  const row = { status, id, what, ...(evidence ? { evidence: sanitise(evidence) } : {}) };
  checks.push(row);
  if (status === 'FAIL') failures++;
  console.log(`${status} ${id} ${what}${evidence ? `: ${sanitise(evidence)}` : ''}`);
}
async function scenario(id, what, action) {
  lastRpcResponse = undefined;
  try { await action(); report('PASS', id, what); }
  catch (error) {
    const frame = lastRpcResponse && !error.message.includes('\nRPC response: ') ? responseEvidence(lastRpcResponse) : '';
    report('FAIL', id, what, error.message + frame);
  }
}
function minimalEnv(home, extra = {}) {
  return { TMPDIR: join(context.root, 'tmp'), LANG: 'en_US.UTF-8', LC_ALL: 'en_US.UTF-8', ...extra,
    // Registration files cannot redirect either home.
    HOME: join(home, 'os-home'), DUDUCLAW_HOME: home,
    PATH: `${join(context.root, 'bin')}:/usr/bin:/bin:/usr/sbin:/sbin`,
    // No listener can own TCP port zero. Reqwest's delayed update request
    // therefore fails locally without asking DNS for the upstream hostname.
    HTTP_PROXY: 'http://127.0.0.1:0', HTTPS_PROXY: 'http://127.0.0.1:0',
    ALL_PROXY: 'http://127.0.0.1:0', NO_PROXY: '127.0.0.1,localhost',
    DUDUCLAW_AUTO_UPDATE: '0', ...context.fixtureEnv };
}
function logChild(child, label, stdout = false) {
  const path = join(context.root, `${label}.log`);
  writeFileSync(path, '', { mode: 0o600 });
  for (const stream of [child.stderr, ...(stdout ? [child.stdout] : [])].filter(Boolean)) {
    // Redact whole lines, so a credential split across chunks cannot leak.
    const lines = createInterface({ input: stream });
    lines.on('line', line => appendFileSync(path, sanitise(line) + '\n'));
  }
}
function start(command, args, env, label, { confined = true, stdin = 'ignore' } = {}) {
  const argv = confined ? ['-f', context.policy, command, ...args] : args;
  const child = spawn(confined ? '/usr/bin/sandbox-exec' : command, argv, {
    env, cwd: env.HOME, detached: confined, stdio: [stdin, 'pipe', 'pipe'],
  });
  child.ownedGroup = confined;
  children.add(child);
  child.spawnError = null;
  child.on('error', error => { child.spawnError = error; });
  logChild(child, label, stdin === 'ignore');
  return child;
}
function alive(child) { check(!child.spawnError && child.exitCode === null && child.signalCode === null, 'owned child exited; inspect sanitised logs'); }
function groupAlive(child) {
  if (!child.pid) return false;
  if (!child.ownedGroup && (child.exitCode !== null || child.signalCode !== null)) return false;
  try { process.kill(child.ownedGroup ? -child.pid : child.pid, 0); return true; }
  catch (error) { if (error.code === 'ESRCH') return false; throw error; }
}
async function stop(child) {
  if (!child) return;
  if (groupAlive(child)) process.kill(child.ownedGroup ? -child.pid : child.pid, 'SIGTERM');
  let until = Date.now() + 3000;
  while (groupAlive(child) && Date.now() < until) await delay(50);
  if (groupAlive(child)) process.kill(child.ownedGroup ? -child.pid : child.pid, 'SIGKILL');
  until = Date.now() + 3000;
  while (groupAlive(child) && Date.now() < until) await delay(50);
  check(!groupAlive(child), 'owned process group failed to terminate');
  children.delete(child);
}
async function cleanup() {
  for (const ws of sockets) ws.close();
  const results = await Promise.allSettled([...children].map(stop));
  for (const result of results) if (result.status === 'rejected') report('FAIL', 'cleanup', 'owned child termination', result.reason.message);
  for (const path of context?.leasePaths || []) if (existsSync(path)) unlinkSync(path);
}
function system(command, args, input) {
  const result = spawnSync(command, args, { env: minimalEnv(context.home), cwd: context.home,
    input, encoding: 'utf8', timeout: 10000, maxBuffer: 4 * 1024 * 1024 });
  check(!result.error && result.status === 0, `${command} failed: ${sanitise(result.stderr || result.error?.message || result.status)}`);
  return result.stdout;
}
function sql(query, readonly = true) {
  return JSON.parse(system('/usr/bin/sqlite3', [...(readonly ? ['-readonly'] : []), '-json', join(context.home, 'users.db'), query]) || '[]');
}
function walReadArgs(path, query) {
  // A read-only opener can fail with SQLITE_CANTOPEN while the last WAL
  // writer retires its sidecars. Allow WAL recovery, but no SQL writes or
  // creation of a missing database; wait for concurrent checkpoint locks.
  return ['-cmd', '.timeout 2000', '-json', `${pathToFileURL(path).href}?mode=rw`,
    `PRAGMA query_only=ON; ${query}`];
}
async function until(action, label, ms = 15000) {
  const end = Date.now() + ms;
  do { const value = await action(); if (value) return value; await delay(100); } while (Date.now() < end);
  throw new Error(`${label} timed out`);
}
async function http(path, body, token) {
  const response = await fetch(`${context.base}${path}`, {
    method: body === undefined ? 'GET' : 'POST', redirect: 'error', signal: AbortSignal.timeout(2000),
    headers: { 'content-type': 'application/json', ...(token ? { authorization: `Bearer ${token}` } : {}),
      ...(path === '/api/session/local' ? { 'x-duduclaw-local': '1' } : {}) },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
  check(response.ok, `${path} HTTP ${response.status}`);
  return response.json();
}
async function freePort() {
  await new Promise((resolve, reject) => {
    const server = net.createServer();
    server.once('error', reject);
    server.listen({ host: '127.0.0.1', port: context.port, exclusive: true }, () => server.close(resolve));
  });
}
async function boot(label) {
  await freePort();
  const child = start(context.binary, ['run', '--yes'], minimalEnv(context.home), `gateway-${label}`);
  context.gateway = child;
  await until(async () => {
    alive(child);
    const owners = spawnSync('/usr/sbin/lsof', ['-nP', `-iTCP@127.0.0.1:${context.port}`, '-sTCP:LISTEN', '-t'],
      { env: minimalEnv(context.home), encoding: 'utf8', timeout: 2000 });
    check(!owners.error && [0, 1].includes(owners.status), 'lsof listener ownership check failed');
    if (owners.status === 1) return null;
    check(owners.stdout.trim() === String(child.pid), 'listener is not the owned gateway; refusing contact');
    try { return (await http('/healthz')).ok; } catch { return false; }
  }, 'isolated gateway health', 60000);
  if (!context.claimed) {
    await http('/api/first-run/claim', { email: context.ownerEmail, password: context.ownerPassword });
    context.claimed = true;
  }
  const login = await http('/api/login', { email: context.ownerEmail, password: context.ownerPassword });
  check(login.access_token, `owner login did not issue a session: ${JSON.stringify(login)}`);
  const jwt = login.access_token; secrets.add(login.refresh_token);
  secrets.add(jwt);
  const admin = await rpcClient({ jwt });
  const roster = await admin.call('agents.list');
  check(roster.agents?.some(agent => agent.name === context.canary), 'gateway instance canary missing');
  const status = await admin.call('system.status');
  check(status.edition_profile === 'enterprise', 'signed disposable OEM license did not enable Enterprise; DUDUCLAW_EDITION alone cannot elevate a community license');
  artifact(`edition-${label}.json`, { edition_profile: status.edition_profile, live_test_mocks: (await http('/healthz')).live_test_mocks === true });
  context.admin = admin;
  context.jwt = jwt;
  return admin;
}
async function shutdown() {
  context.admin?.close();
  await stop(context.gateway);
  context.gateway = null;
}

// Queue messages from construction time: no races between auth and session_info.
class Socket {
  constructor(path) {
    this.ws = new WebSocket(`ws://127.0.0.1:${context.port}${path}`);
    sockets.add(this.ws);
    this.queue = []; this.waiters = []; this.closed = false;
    this.ws.addEventListener('message', event => {
      try { this.queue.push(JSON.parse(event.data)); this.pump(); }
      catch { this.badFrame = true; this.pump(); }
    });
    this.ws.addEventListener('close', event => {
      this.closed = true; this.closeInfo = { code: event.code, wasClean: event.wasClean };
      this.pump(); sockets.delete(this.ws);
    });
    this.ws.addEventListener('error', () => { this.transportError = true; this.pump(); });
  }
  async open() {
    if (this.ws.readyState === WebSocket.OPEN) return;
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => { this.ws.close(); reject(new Error('WebSocket open timed out')); }, 5000);
      this.ws.addEventListener('open', () => { clearTimeout(timer); resolve(); }, { once: true });
      this.ws.addEventListener('error', () => { clearTimeout(timer); reject(new Error('WebSocket open failed')); }, { once: true });
    });
  }
  pump() { for (const wake of this.waiters.splice(0)) wake(); }
  send(value) { this.ws.send(JSON.stringify(value)); }
  async take(predicate, ms = 15000, allowClose = false) {
    const end = Date.now() + ms;
    while (Date.now() < end) {
      check(!this.badFrame, 'WebSocket JSON failure');
      check(allowClose || !this.transportError, 'WebSocket transport failure');
      const index = this.queue.findIndex(predicate);
      if (index >= 0) return this.queue.splice(index, 1)[0];
      if (this.closed) { check(allowClose, 'WebSocket closed before expected response'); return null; }
      await new Promise(resolve => {
        const wake = () => { clearTimeout(timer); resolve(); };
        const timer = setTimeout(() => { this.waiters = this.waiters.filter(w => w !== wake); resolve(); }, Math.min(100, end - Date.now()));
        this.waiters.push(wake);
      });
    }
    throw new Error('WebSocket expected frame timed out');
  }
  async expectRefusal(allowAuthError = false, ms = 5000) {
    // The product's member-key socket tests accept EOF, Close or transport
    // failure after retirement. An error event alone is not proof of closure,
    // and malformed JSON or any authenticated data must still fail this probe.
    const end = Date.now() + ms;
    for (;;) {
      const frame = await this.take(() => true, Math.max(0, end - Date.now()), true);
      if (frame === null) return { ...this.closeInfo, transport_error: Boolean(this.transportError) };
      check(allowAuthError && frame?.type === 'error' && /^authentication failed:/.test(frame.message),
        'refused member key received unexpected chat data');
    }
  }
  close() { this.ws.close(); }
}
async function rpcClient(credential) {
  const socket = new Socket('/ws'); await socket.open();
  let serial = 0;
  const raw = async (method, params = {}) => {
    const id = `acceptance-${++serial}`;
    socket.send({ type: 'req', id, method, params });
    const response = await socket.take(frame => frame.type === 'res' && frame.id === id);
    lastRpcResponse = response;
    return response;
  };
  const call = async (method, params = {}) => {
    const response = await raw(method, params);
    check(response.ok === true, `${method} refused: ${sanitise(rpcErrorMessage(response))}${responseEvidence(response)}`);
    return response.payload;
  };
  try { const hello = await call('connect', credential); check(hello.user && !hello.admin_fallback, 'account identity required'); }
  catch (error) { socket.close(); throw error; }
  return { raw, call, close: () => socket.close(), socket };
}

function seedLegacy(members = true) {
  // Pre-avatar users/bindings schema from auth/db.rs; no avatar column or index.
  system('/usr/bin/sqlite3', [join(context.home, 'users.db')], `
    CREATE TABLE users(id TEXT PRIMARY KEY, email TEXT UNIQUE NOT NULL, display_name TEXT NOT NULL,
      password_hash TEXT NOT NULL, role TEXT NOT NULL DEFAULT 'employee', status TEXT NOT NULL DEFAULT 'active',
      created_at TEXT NOT NULL, updated_at TEXT NOT NULL, last_login TEXT,
      must_change_password INTEGER NOT NULL DEFAULT 0, bootstrap_owner INTEGER NOT NULL DEFAULT 0,
      department TEXT, manager_user_id TEXT, primary_agent_id TEXT);
    CREATE TABLE user_agent_bindings(user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
      agent_name TEXT NOT NULL, access_level TEXT NOT NULL DEFAULT 'owner', bound_at TEXT NOT NULL,
      PRIMARY KEY(user_id,agent_name));
    INSERT INTO users(id,email,display_name,password_hash,role,bootstrap_owner,must_change_password,created_at,updated_at)
      VALUES('fixture-admin','admin@local','Fixture Owner','!','admin',1,1,'2026-01-01','2026-01-01');
  `);
  const rows = [ ['single', 'prod-shaped', 'operator', 'active'], ['multiple', 'plain', 'owner', 'active'],
    ['none', null, null, 'active'], ['shared-a', context.canary, 'operator', 'active'],
    ['shared-b', context.canary, 'operator', 'active'], ['viewer', 'read-only', 'viewer', 'active'],
    ['unbound', 'missing', null, 'active'], ['inactive', 'prod-shaped', 'operator', 'suspended'] ];
  const quote = v => v === null ? 'NULL' : `'${v.replaceAll("'", "''")}'`;
  for (const [id, primary, level, status] of members ? rows : []) {
    system('/usr/bin/sqlite3', [join(context.home, 'users.db')], `
      INSERT INTO users(id,email,display_name,password_hash,status,created_at,updated_at,primary_agent_id,department)
      VALUES(${quote(id)},${quote(`${id}@acceptance.invalid`)},${quote(id)},'!',${quote(status)},'2026-01-01','2026-01-01',${quote(primary)},'fixture');
      ${level ? `INSERT INTO user_agent_bindings VALUES(${quote(id)},${quote(primary)},${quote(level)},'2026-01-01');` : ''}
      ${id === 'multiple' ? "INSERT INTO user_agent_bindings VALUES('multiple','prod-shaped','operator','2026-01-01');" : ''}
    `);
  }
  chmodSync(join(context.home, 'users.db'), 0o600);
  check(!sql("PRAGMA table_info(users)").some(column => column.name === 'avatar_agent_id'), 'fixture is not pre-upgrade');
}
function disposableLicense(fingerprint, now = Date.now(), maxAgents) {
  const { publicKey, privateKey } = generateKeyPairSync('ed25519');
  const issuedAt = new Date(now).toISOString().replace(/\.000Z$/, 'Z');
  const expiresAt = new Date(now + 86400000).toISOString().replace(/\.000Z$/, 'Z');
  // Field order is License::canonical_payload, as in google-personal-identity.
  const payload = { version: 2, subscription_id: 'sub_v186_acceptance', customer_id: 'fixture', tier: 'oem',
    machine_fingerprint: fingerprint, issued_at: issuedAt, expires_at: expiresAt,
    last_phone_home: issuedAt, public_key_id: 'v186_fixture',
    ...(maxAgents === undefined ? {} : { max_agents: maxAgents }), nfr: true };
  const signature = sign(null, Buffer.from(JSON.stringify(payload)), privateKey).toString('base64');
  return { payload, license: { ...payload, signature }, publicKey };
}
function installEnterpriseLicense() {
  const fingerprint = spawnSync('/usr/bin/sandbox-exec', ['-f', context.policy, context.binary, 'license', 'fingerprint'], {
    env: minimalEnv(context.home), cwd: context.home, encoding: 'utf8', timeout: 10000,
  });
  check(!fingerprint.error && fingerprint.status === 0, `isolated license fingerprint failed: ${fingerprint.stderr || fingerprint.error?.message}`);
  const value = fingerprint.stdout.trim().split('\n')[0]; check(value, 'empty license fingerprint');
  const fixture = disposableLicense(value, Date.now(), context.seatLimit);
  writeFileSync(join(context.home, 'license.json'), JSON.stringify(fixture.license), { mode: 0o600 });
  context.fixtureEnv = { DUDUCLAW_EDITION: 'enterprise',
    DUDUCLAW_LICENSE_PUBKEY_V186_FIXTURE: Buffer.from(fixture.publicKey.export({ format: 'jwk' }).x, 'base64url').toString('hex') };
}

function parseOptions(args) {
  const options = { port: 18986, only: null };
  for (let index = 0; index < args.length; index++) {
    const key = args[index];
    if (key === '--help' || key === '-h') return { help: true };
    check(key === '--port' || key === '--only', `usage: v186-acceptance.mjs [--port N] [--only ${scenarioNames.join(',')}]`);
    const value = args[++index]; check(value, `${key} needs a value`);
    if (key === '--port') options.port = Number(value); else options.only = value.split(',');
  }
  check(Number.isInteger(options.port) && options.port >= 1024 && options.port <= 65535 && options.port !== 18889, 'invalid/non-isolated port');
  return options;
}

const MISSING_HASH = '設定頁的資料已過期，請重新整理後再儲存。';
const STALE_HASH = '設定已被其他人變更，請重新整理後再儲存。';
const warningCanary = 'raw-config-warning-canary';
function selectedNames(values) {
  const names = values || scenarioNames;
  check(names.length && names.every(name => scenarioNames.includes(name)), 'unknown/empty scenario selector');
  return new Set(names);
}
function hashOf(value) {
  check(typeof value?.hash === 'string' && /^[a-f0-9]{64}$/.test(value.hash), 'missing/invalid content hash');
  return value.hash;
}
function configHash() { return createHash('sha256').update(readFileSync(join(context.home, 'config.toml'))).digest('hex'); }
function rpcErrorMessage(response) {
  if (response?.ok !== false) return undefined;
  // WsFrame::error_response uses a string; structured errors carry a message.
  const message = typeof response.error === 'string' ? response.error : response.error?.message;
  return typeof message === 'string' ? message.trim() : undefined;
}
function responseEvidence(response) {
  return `\nRPC response: ${JSON.stringify(redactArtifact(response))}`;
}
function assertRefused(response, message) {
  const evidence = responseEvidence(response);
  const actual = rpcErrorMessage(response);
  check(response?.ok === false && actual, `RPC unexpectedly accepted or missing error text${evidence}`);
  if (message !== undefined) assert.equal(actual, message.trim(), `RPC refusal text mismatch${evidence}`);
}
async function refused(method, params, message, path = join(context.home, 'config.toml'), client = context.admin) {
  const before = readFileSync(path);
  const response = await client.raw(method, params);
  assertRefused(response, message);
  assert.deepEqual(readFileSync(path), before, `${method} refusal changed the effective file`);
  artifact(`${method.replaceAll('.', '-')}-refusal-${context.refusalSerial++}.json`, response);
  return response;
}
function auditRows() {
  const path = join(context.home, 'security_audit.jsonl');
  return existsSync(path) ? readFileSync(path, 'utf8').trim().split('\n').filter(Boolean).map(line => JSON.parse(line)) : [];
}
async function audited(eventType, action, predicate) {
  const start = auditRows().length;
  const result = await action();
  const row = await until(() => auditRows().slice(start).find(row => row.event_type === eventType && predicate(row.details)), `${eventType} audit`);
  artifact(`${eventType}-${start}.json`, row);
  return result;
}
function assertWarnings(warnings) {
  check(Array.isArray(warnings) && warnings.length > 0, 'warning fixture did not produce diagnostics');
  for (const warning of warnings) {
    assert.deepEqual(Object.keys(warning).sort(), ['code', 'message']);
    check(typeof warning.code === 'string' && warning.code.length > 0 && typeof warning.message === 'string' && warning.message.length > 0, 'invalid warning object');
  }
  const text = JSON.stringify(warnings);
  check(!text.includes(warningCanary) && !text.includes('config.toml') && !text.includes('[delegation]'), 'warnings contain raw config text');
}
async function delegationScenario() {
  const get = () => context.admin.call('delegation.get');
  const initial = await get(); assert.equal(hashOf(initial), configHash()); assertWarnings(initial.warnings);
  await refused('delegation.set', { policy: 'none' }, MISSING_HASH);
  // A second dashboard writer commits between the first get and set.
  const second = await rpcClient({ jwt: context.jwt });
  try { await second.call('delegation.set', { expected_hash: initial.hash, policy: 'none', allow: [] }); }
  finally { second.close(); }
  const fresh = await get(); check(hashOf(fresh) !== initial.hash, 'second writer did not change the hash');
  await refused('delegation.set', { expected_hash: initial.hash, policy: 'open' }, STALE_HASH);
  await refused('delegation.set', { expected_hash: fresh.hash, unrestricted_roles: ['admin'] },
    '新增不受委派範圍限制的角色前，請先確認風險。');
  const saved = await audited('delegation_config_changed', () => context.admin.call('delegation.set', {
    expected_hash: fresh.hash, unrestricted_roles: ['admin'], acknowledge_risk: true,
  }), d => d.roles_added?.includes('admin') && d.acknowledged_by === context.ownerId && typeof d.acknowledged_at === 'string');
  check(saved.success === true && saved.unrestricted_roles.includes('admin'), 'role exemption not saved');
  const final = await get(); check(hashOf(final) !== fresh.hash && final.unrestricted_roles.includes('admin'), 'current-hash write not reflected');
  assert.equal(final.hash, configHash());
  artifact('delegation-cas.json', { initial, fresh, saved, final, refused_files_unchanged: true });
}
async function memberPolicyScenario() {
  const initial = await context.admin.call('member_keys.policy_get');
  check(initial.readable === true && initial.allow_conversation_content === false, 'conversation policy default is not off');
  assert.deepEqual(initial.allow_mcp_scopes, []);
  await refused('member_keys.policy_set', { allow_conversation_content: true },
    '開放後，成員可讓新金鑰讀取自己的對話內容，持有金鑰的外部系統也能讀取。請確認已了解風險。');
  const saved = await audited('member_keys_policy_changed', () => context.admin.call('member_keys.policy_set', {
    allow_conversation_content: true, acknowledge_risk: true,
  }), d => d.acknowledged === true && d.after?.allow_conversation_content === true && d.actor_user_id === context.ownerId);
  check(saved.allow_conversation_content === true, 'acknowledged policy not saved');
  const listed = await context.admin.call('me.member_keys.list');
  check(listed.policy?.allow_conversation_content === true, 'member key list omits effective conversation policy');
  assert.deepEqual(listed.policy.allow_mcp_scopes, []);
  // Close the raw editor path from an actually disabled baseline.
  await context.admin.call('member_keys.policy_set', { allow_conversation_content: false });
  const raw = await context.admin.call('config.raw.get', { file: 'config' });
  check(/allow_conversation_content\s*=\s*false/.test(raw.content), 'raw editor baseline missing');
  await refused('config.raw.set', { file: 'config', base_hash: raw.hash,
    content: raw.content.replace(/allow_conversation_content\s*=\s*false/, 'allow_conversation_content = true') });
  check((await context.admin.call('member_keys.policy_get')).allow_conversation_content === false, 'raw editor widened policy');
  artifact('member-key-policy.json', { initial, saved, listed, raw_editor_refused: true });
}
async function odooScenario() {
  const initial = await context.admin.call('odoo.access_get');
  check(initial.readable === true, 'Odoo access unreadable'); assert.equal(hashOf(initial), configHash());
  await refused('odoo.access_set', { permission_mode: 'follow_odoo_account' }, MISSING_HASH);
  await refused('odoo.access_set', { expected_hash: initial.hash, permission_mode: 'follow_odoo_account' },
    '依 Odoo 帳號模式會略過員工的引擎權限表與模型封鎖；一律不允許清單、固定拒絕與必要核准仍生效。請確認已了解風險。');
  const saved = await audited('odoo_access_changed', () => context.admin.call('odoo.access_set', {
    expected_hash: initial.hash, permission_mode: 'follow_odoo_account', acknowledge_risk: true,
  }), d => d.acknowledged === true && d.after?.permission_mode === 'follow_odoo_account');
  check(saved.readable === true && hashOf(saved) !== initial.hash && saved.config.permission_mode === 'follow_odoo_account', 'follow mode not saved');
  assert.equal(saved.hash, configHash());
  const path = join(context.home, 'agents/prod-shaped/agent.toml');
  const set = params => context.admin.call('odoo.agent_access_set', { agent_id: 'prod-shaped', ...params });
  check((await set({ permission_override: 'read_only', act_as_requester: false })).success === true, 'narrowing without ack failed');
  for (const widening of [{ permission_override: 'inherit' }, { act_as_requester: true }]) {
    await refused('odoo.agent_access_set', { agent_id: 'prod-shaped', ...widening },
      '放寬 AI 的 Odoo 權限或使用請求者帳號，須確認已了解風險。', path);
    const result = await audited('odoo_agent_access_changed', () => set({ ...widening, acknowledge_risk: true }),
      d => d.acknowledged === true && d.agent_id === 'prod-shaped' && Object.entries(widening).every(([key, value]) => d.after?.[key] === value));
    check(result.success === true && Object.entries(widening).every(([key, value]) => result[key] === value), 'agent widening not reflected');
    await set({ permission_override: 'read_only', act_as_requester: false });
  }
  // Admin accounts cannot issue member keys. Use an authenticated ordinary
  // member key as a negative control, and state the origin-only coverage gap.
  const password = `Fixture-${randomBytes(24).toString('hex')}!`; secrets.add(password);
  const email = 'odoo-key@acceptance.invalid';
  await context.admin.call('users.create', { email, display_name: 'Odoo key control', password, role: 'employee' });
  const login = await http('/api/login', { email, password });
  secrets.add(login.access_token); secrets.add(login.refresh_token);
  const member = await rpcClient({ jwt: login.access_token });
  let keyClient;
  try {
    const issued = await member.call('me.member_keys.create', { name: 'Odoo origin control', expires_in_days: 1, password });
    check(issued.secret && issued.key?.id, 'origin control key missing'); secrets.add(issued.secret);
    keyClient = await rpcClient({ member_key: issued.secret });
    await refused('odoo.agent_access_set', { agent_id: 'prod-shaped', permission_override: 'inherit', acknowledge_risk: true }, undefined, path, keyClient);
    await member.call('me.member_keys.revoke', { id: issued.key.id });
  } finally { keyClient?.close(); member.close(); }
  report('SKIP', 'odoo-origin-only', 'ordinary member key widening is refused, but earlier role/key gates may decide it; Admin member keys are prohibited, so this does not isolate the handler DashboardSession-origin check');
  artifact('odoo-access.json', { initial, saved, non_dashboard_key_refused: true, agent_config: readFileSync(path, 'utf8') });
  report('SKIP', 'odoo-provider', 'real Odoo authentication, permission probes and calls need a provider; only local policy RPCs run against a dummy URL');
}
async function mainAccessScenario() {
  const get = () => context.admin.call('agents.main_access.get');
  const initial = await get(); hashOf(initial); assert.deepEqual(initial.users, []);
  const snapshot = () => sql('SELECT * FROM main_agent_users ORDER BY user_id');
  const before = snapshot();
  assertRefused(await context.admin.raw('agents.main_access.set', { user_ids: ['single'], acknowledged: true }), MISSING_HASH);
  assert.deepEqual(snapshot(), before);
  const noAck = await context.admin.raw('agents.main_access.set', { expected_hash: initial.hash, user_ids: ['single'] });
  assertRefused(noAck, '請先閱讀風險說明並勾選「我了解」後再授權。');
  assert.equal(noAck.error.code, 'acknowledgement_required'); assert.deepEqual(snapshot(), before);
  const second = await rpcClient({ jwt: context.jwt });
  let saved;
  try { saved = await second.call('agents.main_access.set', { expected_hash: initial.hash, user_ids: ['single'], acknowledged: true }); }
  finally { second.close(); }
  check(hashOf(saved) !== initial.hash && saved.users.some(row => row.user_id === 'single'), 'acknowledged main list addition failed');
  const after = snapshot();
  assertRefused(await context.admin.raw('agents.main_access.set', { expected_hash: initial.hash, user_ids: [] }), STALE_HASH);
  assert.deepEqual(snapshot(), after);
  const fresh = await get(); assert.equal(hashOf(fresh), saved.hash);
  const final = await context.admin.call('agents.main_access.set', { expected_hash: fresh.hash, user_ids: [] });
  check(hashOf(final) !== fresh.hash && final.users.length === 0, 'current-hash narrowing failed');
  artifact('main-access-cas.json', { initial, saved, final, refused_rows_unchanged: true });
  report('SKIP', 'main-access-protected', 'actual main-agent access enforcement needs native Linux protected mode; this checks list storage and CAS only');
}
function assertDecider(row, displayName) {
  check(typeof row.decided_at === 'string' && Number.isFinite(Date.parse(row.decided_at)), 'decision timestamp missing');
  check(typeof row.decided_by_display === 'string' && row.decided_by_display.includes(displayName), 'decision did not resolve the account display name');
  check(!/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/i.test(row.decided_by_display)
    && !row.decided_by_display.includes('chat-admin:'), 'decision exposes an identity marker');
}
async function approvalsScenario() {
  const draft = await context.admin.call('skills.custom_create', { slug: 'v186-local-review', display_name: 'Local acceptance review', built_by_agent: 'prod-shaped' });
  check(typeof draft.id === 'string' && /^[0-9a-f-]{36}$/.test(draft.id), 'skill draft id missing/unsafe');
  // Supply static local content rather than dispatching a model authoring turn.
  const dir = join(context.home, 'skills-drafts', draft.id); mkdirSync(dir, { recursive: true, mode: 0o700 });
  writeFileSync(join(dir, 'SKILL.md'), '---\nname: v186-local-review\ndescription: Format local fixture notes.\n---\n\nFormat the supplied fixture notes as a short list.\n', { mode: 0o600 });
  const submitted = await context.admin.call('skills.custom_submit', { id: draft.id });
  check(submitted.approval_id, 'dashboard submission did not file an approval');
  const pending = await context.admin.call('approvals.list', { status: 'pending' });
  check(pending.approvals.some(row => row.id === submitted.approval_id), 'submitted approval not pending');
  await context.admin.call('approvals.decide', { id: submitted.approval_id, approve: false, reason: 'Disposable acceptance denial' });
  const decided = await context.admin.call('approvals.list', { status: 'decided' });
  const row = decided.approvals.find(row => row.id === submitted.approval_id);
  check(row && row.status === 'denied', 'decided filter omitted denied fixture');
  assertDecider(row, context.ownerDisplayName);
  artifact('approvals-decided.json', row);
}
async function signinScenario() {
  const initial = await context.admin.call('google.signin.get'); assert.equal(hashOf(initial), configHash());
  check(initial.settings.enabled === true && initial.settings.enabled_requested === true, 'synthetic sign-in baseline is not enabled');
  const { allowed_hd, approval, daily_new_accounts, avatar_template, avatar_template_revision, approval_grants_mfa_enrollment } = initial.settings;
  const params = { enabled: false, allowed_hd, approval, daily_new_accounts, avatar_template, avatar_template_revision, approval_grants_mfa_enrollment };
  await refused('google.signin.set', params, MISSING_HASH);
  const saved = await context.admin.call('google.signin.set', { ...params, expected_hash: initial.hash });
  check(saved.settings.enabled === false && saved.settings.enabled_requested === false, 'plain turn-off not saved'); assert.equal(hashOf(saved), configHash());
  check(saved.hash !== initial.hash, 'enabled sign-in disable did not change the effective hash');
  const final = await context.admin.call('google.signin.get'); assert.equal(hashOf(final), saved.hash);
  check(final.settings.enabled === false, 'turn-off readback mismatch');
  artifact('google-signin-cas.json', { initial, saved, final, step_up_supplied: false });
  report('SKIP', 'google-oauth', 'real Google OAuth, sign-in, step-up ceremony and Telegram delivery require external accounts; no real provider credentials are used');
}
function assertIndex(status, contentType, body, index) {
  assert.equal(status, 200); check(/^text\/html(?:;|$)/i.test(contentType || ''), 'SPA response is not text/html');
  check(/<!doctype html/i.test(body) && /<script\b[^>]*src=/i.test(body), 'embedded index/script missing');
  if (index !== undefined) assert.equal(body, index, 'SPA route did not return the embedded index');
}
async function assetsScenario() {
  const evidence = []; let index;
  for (const path of ['/', '/approvals/confirm', '/me/external-access', '/app/system/settings/company']) {
    const response = await fetch(`${context.base}${path}`, { redirect: 'error', signal: AbortSignal.timeout(3000) });
    const body = await response.text();
    assertIndex(response.status, response.headers.get('content-type'), body, index);
    index ??= body;
    evidence.push({ path, status: response.status, content_type: response.headers.get('content-type'), same_index: true });
  }
  artifact('dashboard-assets.json', evidence);
  report('SKIP', 'dashboard-rendering', 'HTTP SPA fallback only; embedded build version, JavaScript execution, visual rendering and route authorization are not proved');
}

function fixtureConfig(port) {
  return `[gateway]
bind = "127.0.0.1"
port = ${port}
auto_update = false
[general]
default_language = "zh-TW"
log_level = "info"
[dashboard]
local_auto_login = true
[member_api_keys]
enabled = true
rate_per_minute = 120
[delegation]
policy = "none"
allow = [["${warningCanary}"]]
[odoo]
url = "http://127.0.0.1:0"
db = "acceptance-dummy"
poll_enabled = false
webhook_enabled = false
[google_signin]
enabled = true
allowed_hd = ["acceptance.invalid"]
[google_signin.enabled_ack]
by = "fixture-admin"
at = "2026-01-01T00:00:00Z"
[runtime]
utility_provider = "claude"
[knowledge.embedding]
provider = "none"
[dispatch]
enabled = false
[tick]
enabled = false
[proactive]
enabled = false
[responsibilities]
enabled = false
`;
}
async function main() {
  const options = parseOptions(process.argv.slice(2));
  if (options.help) { console.log(`DUDUCLAW_BIN=/absolute/path node scripts/live-test/v186-acceptance.mjs [--port N] [--only ${scenarioNames.join(',')}]`); return; }
  check(Number(process.versions.node.split('.')[0]) >= 22 && typeof WebSocket === 'function', 'Node 22+ with global WebSocket required');
  check(process.env.DUDUCLAW_BIN, 'set DUDUCLAW_BIN to an already-built executable');
  const binary = realpathSync(resolve(process.env.DUDUCLAW_BIN));
  const selected = selectedNames(options.only);
  const root = realpathSync(mkdtempSync(join(process.platform === 'darwin' ? '/private/tmp' : tmpdir(), 'dv186-')));
  chmodSync(root, 0o700);
  context = { root, home: join(root, 'home'), port: options.port, base: `http://127.0.0.1:${options.port}`,
    binary, canary: `acceptance-${randomBytes(12).toString('hex')}`,
    ownerEmail: 'owner@acceptance.invalid', ownerPassword: `Fixture-${randomBytes(24).toString('hex')}!`,
    leasePaths: new Set(), refusalSerial: 0 };
  secrets.add(context.ownerPassword);
  console.log(`ARTIFACTS ${root}`);
  let booted = false;
  try {
    check(process.platform === 'darwin' && existsSync('/usr/bin/sandbox-exec'), 'macOS sandbox-exec required for loopback/keychain isolation; native Linux/Windows acceptance is separate');
    for (const path of ['tmp', 'bin', 'setup-home', 'setup-home/os-home', 'home']) mkdirSync(join(root, path), { mode: 0o700 });
    const home = context.home;
    // Setup itself receives both isolated homes; make-home refuses nonempty targets.
    const setup = spawnSync('/bin/bash', [join(scriptDir, 'make-home.sh'), home, '--port', String(options.port)], {
      env: minimalEnv(join(root, 'setup-home')), cwd: root, encoding: 'utf8', timeout: 10000,
    });
    check(!setup.error && setup.status === 0, `make-home.sh failed: ${setup.stderr || setup.error?.message}`);
    artifact('setup.json', { stdout: setup.stdout });
    writeFileSync(join(home, 'config.toml'), fixtureConfig(options.port), { mode: 0o600 });
    const source = readFileSync(join(home, 'agents/plain/agent.toml'), 'utf8');
    const canaryDir = join(home, 'agents', context.canary); mkdirSync(canaryDir, { mode: 0o700 });
    writeFileSync(join(canaryDir, 'agent.toml'), source.replace(/name\s*=\s*"plain"/, `name = "${context.canary}"`), { mode: 0o600 });
    // No scenario dispatches model work; installed host CLIs cannot be reached via PATH.
    for (const runtime of ['claude', 'codex', 'grok']) writeFileSync(join(root, 'bin', runtime), '#!/bin/sh\nexit 1\n', { mode: 0o700 });
    context.policy = join(root, 'isolation.sb');
    const forbidden = [join(homedir(), '.duduclaw'), join(homedir(), 'Library/Keychains'), '/Library/Keychains', '/System/Library/Keychains'];
    writeFileSync(context.policy, `(version 1)(allow default)\n(deny network*)\n(allow network-bind (local ip "localhost:*"))\n(allow network-inbound (local ip "localhost:*"))\n(allow network-outbound (remote ip "localhost:*"))\n(allow network* (subpath ${JSON.stringify(root)}))\n(deny mach-lookup (global-name-regex #".*[Ss]ecurity.*" #".*secd.*"))\n(deny file-read* file-write* ${forbidden.map(path => `(subpath ${JSON.stringify(path)})`).join(' ')})\n`, { mode: 0o600 });
    installEnterpriseLicense();
    // Match v185's pre-MFA upgrade fixture; fresh Enterprise MFA enrollment is outside this suite.
    seedLegacy(true);
    await boot('baseline'); booted = true;
    const me = (await context.admin.call('users.me')).user;
    check(me?.id && me.display_name, 'owner identity/display name missing');
    context.ownerId = me.id; context.ownerDisplayName = me.display_name;
    report('SKIP', 'update-check-switch', 'periodic check has no disabling switch; auto-install is off and non-loopback network is sandbox-denied');
    const actions = {
      'delegation-cas': delegationScenario,
      'member-key-policy': memberPolicyScenario,
      'odoo-access': odooScenario,
      'main-access-cas': mainAccessScenario,
      'approvals-decided': approvalsScenario,
      'google-signin-cas': signinScenario,
      'dashboard-assets': assetsScenario,
    };
    for (const name of selected) await scenario(name, 'v1.86 local RPC contract', actions[name]);
  } catch (error) { report('FAIL', 'setup', 'isolated harness prerequisites/startup', error.message); }
  finally {
    await cleanup();
    for (const name of selected) if (!checks.some(row => row.id === name)) report('SKIP', name, 'not reached after isolated setup/startup failure');
    const summary = Object.fromEntries(['PASS', 'FAIL', 'SKIP'].map(status => [status, checks.filter(row => row.status === status).length]));
    artifact('results.json', { checks, summary, live_gateway_run_by_harness: booted });
    console.log(`SUMMARY PASS=${summary.PASS} FAIL=${summary.FAIL} SKIP=${summary.SKIP}`);
    console.log(`ARTIFACTS ${root}`);
    if (failures) process.exitCode = 1;
  }
}

async function testHelpers() {
  // No gateway, subprocess, listener, credential lookup or filesystem fixture.
  const tests = [
    ['selectors', () => {
      assert.equal(selectedNames().size, 7);
      assert.deepEqual([...selectedNames(['delegation-cas', 'dashboard-assets'])], ['delegation-cas', 'dashboard-assets']);
      assert.throws(() => selectedNames(['unknown'])); assert.throws(() => selectedNames([]));
    }],
    ['ports', () => {
      assert.equal(parseOptions(['--port', '19886']).port, 19886);
      for (const port of ['0', '18889', '65536', 'NaN', '1.5']) assert.throws(() => parseOptions(['--port', port]));
      assert.throws(() => parseOptions(['--port'])); assert.throws(() => parseOptions(['--unknown', 'x']));
      assert.deepEqual(parseOptions(['--only', 'delegation-cas,odoo-access']).only, ['delegation-cas', 'odoo-access']);
    }],
    ['refusal contract', () => {
      assertRefused({ type: 'res', id: '1', ok: false, error: ` ${MISSING_HASH}\n` }, MISSING_HASH);
      assertRefused({ ok: false, error: { message: MISSING_HASH } }, MISSING_HASH);
      assert.throws(() => assertRefused({ ok: true, error: { message: MISSING_HASH } }, MISSING_HASH));
      assert.throws(() => assertRefused({ ok: false, error: { message: STALE_HASH } }, MISSING_HASH));
      assert.throws(() => assertRefused({ ok: false }));
    }],
    ['RPC error-frame parser', () => {
      const frame = { type: 'res', id: 'fixture-error', ok: false, error: MISSING_HASH };
      assert.equal(rpcErrorMessage(frame), MISSING_HASH);
      const structured = { ...frame, error: { code: 'acknowledgement_required', message: ' 請確認風險。\n' } };
      assert.equal(rpcErrorMessage(structured), '請確認風險。');
      assertRefused(structured, '請確認風險。');
      assert.equal(structured.error.code, 'acknowledgement_required');
      // Successful unreadable views report payload.message, never RPC errors.
      const unreadable = { type: 'res', id: 'fixture-view', ok: true, payload: { readable: false, message: '無法讀取設定。' } };
      assert.equal(rpcErrorMessage(unreadable), undefined);
      assert.equal(unreadable.payload.readable, false);
      assert.equal(unreadable.payload.message, '無法讀取設定。');
      assert.throws(() => assertRefused(unreadable));
      for (const response of [{ ok: true, error: MISSING_HASH }, { error: MISSING_HASH },
        { ok: false, error: { code: 'missing-message' } }, { ok: false, error: { message: 42 } },
        { ok: false, error: '' }]) assert.throws(() => assertRefused(response, MISSING_HASH));
      // Exact sentences remain required: prefixes and suffixes must fail.
      for (const error of [`prefix: ${MISSING_HASH}`, `${MISSING_HASH}suffix`]) {
        assert.throws(() => assertRefused({ ...frame, error }, MISSING_HASH));
      }
      const secret = 'fixture-frame-secret'; secrets.add(secret);
      try {
        const sensitive = { ...frame, payload: { access_token: secret, nested: { secret } } };
        assert.throws(() => assertRefused(sensitive, STALE_HASH), error => {
          const evidence = error.message.split('\nRPC response: ')[1].split('\n')[0];
          assert.deepEqual(JSON.parse(evidence), { ...frame,
            payload: { access_token: '[REDACTED]', nested: { secret: '[REDACTED]' } } });
          check(!error.message.includes(secret), 'response frame leaked a secret');
          return true;
        });
      } finally { secrets.delete(secret); }
    }],
    ['hash contract', () => {
      assert.equal(hashOf({ hash: 'a'.repeat(64) }), 'a'.repeat(64));
      for (const hash of [undefined, '', 'a'.repeat(63), 'z'.repeat(64), 123]) assert.throws(() => hashOf({ hash }));
    }],
    ['content-free warnings', () => {
      assertWarnings([{ code: 'allow_pair_invalid', message: '第 1 組委派配對格式有誤，已忽略。' }]);
      for (const warnings of [[], ['raw'], [{ code: 'x', message: warningCanary }], [{ code: 'x', message: 'ok', raw: 'config' }]]) {
        assert.throws(() => assertWarnings(warnings));
      }
    }],
    ['resolved decision identity', () => {
      const row = { decided_at: '2026-11-29T00:00:00Z', decided_by_display: 'Fixture Owner（儀表板）' };
      assertDecider(row, 'Fixture Owner');
      for (const patch of [{ decided_at: null }, { decided_by_display: 'chat-admin:Fixture Owner' },
        { decided_by_display: 'Fixture Owner 12345678-1234-1234-1234-123456789abc' }, { decided_by_display: 'someone else' }]) {
        assert.throws(() => assertDecider({ ...row, ...patch }, 'Fixture Owner'));
      }
    }],
    ['SPA response contract', () => {
      const body = '<!doctype html><html><script type="module" src="/assets/index-fixture.js"></script></html>';
      assertIndex(200, 'text/html; charset=utf-8', body, body);
      for (const args of [[404, 'text/html', body], [200, 'application/json', body], [200, 'text/html', '{}'], [200, 'text/html', body, 'different']]) {
        assert.throws(() => assertIndex(...args));
      }
    }],
    ['secret redaction', () => {
      const secret = 'fixture-password-value'; secrets.add(secret);
      const value = sanitise(`${secret} ddc_member_fixture eyJfixture.payload.signature token=private-value`);
      for (const raw of [secret, 'ddc_member_fixture', 'eyJfixture.payload.signature', 'private-value']) check(!value.includes(raw), 'secret leaked');
      assert.equal(redactArtifact({ nested: [{ password: secret }] }).nested[0].password, '[REDACTED]');
      secrets.delete(secret);
    }],
    ['disposable OEM signature', () => {
      const fixture = disposableLicense('fixture-fingerprint', Date.UTC(2026, 10, 29));
      assert.equal(fixture.payload.tier, 'oem');
      check(verify(null, Buffer.from(JSON.stringify(fixture.payload)), fixture.publicKey, Buffer.from(fixture.license.signature, 'base64')), 'license signature invalid');
      check(!verify(null, Buffer.from(JSON.stringify({ ...fixture.payload, tier: 'community' })), fixture.publicKey, Buffer.from(fixture.license.signature, 'base64')), 'tampered license accepted');
    }],
  ];
  for (const [name, action] of tests) await scenario('helpers', name, action);
  console.log(`SUMMARY PASS=${tests.length - failures} FAIL=${failures} SKIP=0 (helpers only; gateway not run)`);
  if (failures) process.exitCode = 1;
}

if (process.argv[1] && resolve(process.argv[1]) === file) {
  if (process.argv[2] === '--test-helpers') await testHelpers();
  else {
    for (const signal of ['SIGINT', 'SIGTERM']) process.once(signal, () => {
      void cleanup().finally(() => { console.error('FAIL interrupted harness stopped'); process.exit(signal === 'SIGINT' ? 130 : 143); });
    });
    try { await main(); }
    catch (error) { console.error(`FAIL usage ${sanitise(error.message)}`); process.exitCode = 1; }
  }
}
