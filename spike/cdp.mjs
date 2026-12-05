import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { once } from 'node:events';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

const [mode, profile] = process.argv.slice(2);
const ms = start => Math.round((performance.now() - start) * 100) / 100;
const evidence = (event, data) => console.log(JSON.stringify({ event, ...data }));
let socket;
let server;
let nextId = 0;
const pending = new Map();

function call(method, params = {}, sessionId) {
  const id = ++nextId;
  const started = performance.now();
  return new Promise((resolve, reject) => {
    function finish() {
      clearTimeout(timeout);
      pending.delete(id);
      socket.removeEventListener('close', disconnected);
    }
    function disconnected({ code, wasClean }) {
      finish();
      evidence('cdp_transport_disconnect', { method, ms: ms(started), code, wasClean });
      // The controller still has to prove that the browser root exited with status zero.
      resolve();
    }
    const timeout = setTimeout(() => {
      finish();
      evidence('cdp_deadline', { method, ms: ms(started) });
      reject(new Error(`${method} deadline exceeded`));
    }, 4000);
    pending.set(id, message => {
      finish();
      const ok = !message.error && message.sessionId === sessionId;
      evidence('cdp_reply', { method, ms: ms(started), ok });
      if (!ok) {
        reject(new Error(`${method} failed: ${message.error?.message ?? 'session mismatch'}`));
      } else {
        resolve(message.result);
      }
    });
    try {
      assert.equal(socket.readyState, WebSocket.OPEN, `${method} requires an open WebSocket`);
      socket.send(JSON.stringify({ id, method, params, sessionId }));
      if (method === 'Browser.close') socket.addEventListener('close', disconnected);
    } catch (error) {
      finish();
      reject(error);
    }
  });
}

async function endpoint() {
  const started = performance.now();
  while (ms(started) < 12000) {
    const contents = await readFile(join(profile, 'DevToolsActivePort'), 'utf8')
      .catch(error => {
        if (error.code === 'ENOENT') return '';
        throw error;
      });
    const [raw, path] = contents.trim().split(/\r?\n/);
    const port = Number(raw);
    if (/^\d+$/.test(raw) && port > 0 && port <= 65535 &&
        /^\/devtools\/browser\/[0-9a-f-]+$/i.test(path ?? '')) {
      evidence('devtools_active_port', { host: '127.0.0.1', ready_ms_from_poll: ms(started) });
      return { url: `ws://127.0.0.1:${port}${path}`, started };
    }
    await delay(25);
  }
  throw new Error('DevToolsActivePort deadline exceeded');
}

async function verifyFixture() {
  const fixture = await readFile(new URL('./fixture.html', import.meta.url));
  server = createServer((_request, response) => {
    response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
    response.end(fixture);
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening', { signal: AbortSignal.timeout(3000) });
  const url = `http://127.0.0.1:${server.address().port}/`;
  const { targetId } = await call('Target.createTarget', { url: 'about:blank' });
  const { sessionId } = await call('Target.attachToTarget', { targetId, flatten: true });
  await call('Page.enable', {}, sessionId);
  const loaded = new EventTarget();
  socket.addEventListener('message', ({ data }) => {
    const message = JSON.parse(data);
    if (message.sessionId === sessionId && message.method === 'Page.loadEventFired') {
      loaded.dispatchEvent(new Event('load'));
    }
  });
  const load = once(loaded, 'load', { signal: AbortSignal.timeout(5000) });
  const navigation = call('Page.navigate', { url }, sessionId);
  const [nav] = await Promise.all([navigation, load]);
  assert.ok(!nav.errorText, nav.errorText);
  const document = await call('Runtime.evaluate', { expression: 'location.href' }, sessionId);
  assert.equal(document.result.value, url);
  await call('Accessibility.enable', {}, sessionId);
  const { nodes } = await call('Accessibility.getFullAXTree', {}, sessionId);
  const controls = [
    ['textbox', 'Email'],
    ['textbox', 'Password'],
    ['checkbox', 'Remember'],
    ['button', 'Submit'],
  ].map(([role, name]) => {
    const node = nodes.find(node => !node.ignored && node.role?.value === role &&
      node.name?.value.trim() === name);
    assert.ok(node?.backendDOMNodeId, `missing ${role} ${name} or backend DOM ID`);
    return { role, name, backendDOMNodeId: node.backendDOMNodeId };
  });
  evidence('ax_fixture', { nodes: nodes.length, controls });
}

try {
  const { url, started } = await endpoint();
  socket = new WebSocket(url);
  await once(socket, 'open', { signal: AbortSignal.timeout(4000) });
  evidence('websocket_open', { ms_from_poll: ms(started) });
  socket.addEventListener('message', ({ data }) => {
    const reply = JSON.parse(data);
    pending.get(reply.id)?.(reply);
  });
  if (mode === 'close') {
    await call('Browser.close');
  } else {
    assert.ok(mode === 'ax' || mode === 'live', 'unknown CDP probe mode');
    const { product, protocolVersion } = await call('Browser.getVersion');
    assert.match(product, /^(Chrome|HeadlessChrome|Edg)\//);
    assert.ok(protocolVersion);
    evidence('cdp_version', { product, protocolVersion });
    if (mode === 'ax') await verifyFixture();
    const { processInfo } = await call('SystemInfo.getProcessInfo');
    const processes = processInfo.map(({ id, type }) => ({ pid: id, type }));
    assert.ok(processes.some(({ type }) => type === 'browser'));
    evidence('cdp_pids', { processes });
  }
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
} finally {
  socket?.close();
  server?.closeAllConnections();
  server?.close();
}
