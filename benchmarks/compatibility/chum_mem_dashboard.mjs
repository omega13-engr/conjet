import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

const [directory, screenshot, dashboard] = process.argv.slice(2);
await mkdir(directory, { mode: 0o700 });
const readyFile = join(directory, 'ready.json');
const browser = spawn('/opt/homebrew/bin/obscura', [
  'serve', '--port', '0', '--allow-private-network', '--storage-dir', directory,
  '--ready-file', readyFile,
], { stdio: ['ignore', 'ignore', 'inherit'] });

async function waitFor(check, description) {
  const expires = performance.now() + 8000;
  while (performance.now() < expires) {
    const value = await check();
    if (value) return value;
    await delay(80);
  }
  throw new Error(`Timed out waiting for ${description}`);
}

let ws;
try {
  const ready = await waitFor(async () => {
    if (browser.exitCode !== null) throw new Error('Obscura exited before opening CDP');
    try {
      return JSON.parse(await readFile(readyFile, 'utf8'));
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
      return null;
    }
  }, 'the owned Obscura endpoint');
  if (ready.pid !== browser.pid || ready.host !== '127.0.0.1') {
    throw new Error('Obscura reported an unexpected endpoint owner');
  }

  ws = new WebSocket(`ws://${ready.host}:${ready.port}${ready.websocket_path}`);
  await once(ws, 'open');

  let id = 0;
  let sessionId;
  const pending = new Map();
  ws.addEventListener('message', ({ data }) => {
    const reply = JSON.parse(data);
    const request = pending.get(reply.id);
    if (!request) return;
    pending.delete(reply.id);
    if (reply.error) request.reject(new Error(reply.error.message));
    else request.resolve(reply.result);
  });
  const send = (method, params) => new Promise((resolve, reject) => {
    const current = ++id;
    pending.set(current, { resolve, reject });
    ws.send(JSON.stringify({ id: current, method, params, sessionId }));
  });
  async function evaluate(expression) {
    const result = await send('Runtime.evaluate', { expression, returnByValue: true });
    return result.exceptionDetails ? null : result.result.value;
  }

  const { targetId } = await send('Target.createTarget', { url: 'about:blank' });
  ({ sessionId } = await send('Target.attachToTarget', { targetId, flatten: true }));
  await send('Page.navigate', { url: dashboard });
  await waitFor(() => evaluate('!!document.querySelector("button[data-tab-id=sessions]")'),
    'the Sessions tab');
  await evaluate('document.querySelector("button[data-tab-id=sessions]").click()');
  const rendered = await waitFor(async () => {
    const cards = await evaluate('document.querySelectorAll(".session-timeline .session-card").length');
    return cards >= 2 ? cards : null;
  }, 'both session cards');
  const capture = await send('Page.captureScreenshot', { format: 'png' });
  await writeFile(screenshot, Buffer.from(capture.data, 'base64'), { mode: 0o600 });
  console.log(JSON.stringify({ renderedSessions: rendered }));
} finally {
  ws?.close();
  if (browser.exitCode === null && browser.signalCode === null) {
    const exited = once(browser, 'exit');
    browser.kill();
    await exited;
  }
}
