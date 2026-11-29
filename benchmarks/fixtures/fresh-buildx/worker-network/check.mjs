import assert from 'node:assert/strict';
import { lookup } from 'node:dns/promises';
import https from 'node:https';

const url = new URL('https://registry.npmjs.org/pnpm/-/pnpm-10.6.0.tgz');
const online = process.argv[2] === 'online';
const signal = AbortSignal.timeout(10000);

function request(hostname, servername) {
  return new Promise((resolve, reject) => {
    const req = https.get({
      hostname, servername, path: url.pathname, method: 'HEAD',
      headers: { Host: url.hostname }, agent: false, signal,
    }, response => {
      response.resume();
      resolve(response.statusCode);
    });
    req.on('error', reject);
  });
}

if (online) {
  const { address } = await lookup(url.hostname, { family: 4 });
  assert.equal(await request(address, url.hostname), 200);
} else {
  await assert.rejects(lookup(url.hostname, { family: 4 }));
  await assert.rejects(request('1.1.1.1', 'one.one.one.one'), { code: 'ENETUNREACH' });
}
