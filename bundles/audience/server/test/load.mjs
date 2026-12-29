// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

// 200 phones that join and say they are here, as the page does: how long until each has the change.
import { spawn } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { request } from 'node:http';
import { fileURLToPath } from 'node:url';
const N = Number(process.argv[2] || 200), PORT = 8613, SECRET = 'only-for-the-load-test-01234', BASE = `http://127.0.0.1:${PORT}`;
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const server = spawn(process.execPath, [fileURLToPath(new URL('../server.mjs', import.meta.url))], { env: { PATH: '', PORT, AUDIENCE_SECRET: SECRET } });
await new Promise((r) => server.stdout.on('data', (d) => String(d).includes('presenter:') && r()));
const cpu = () => { const f = readFileSync(`/proc/${server.pid}/stat`, 'utf8').split(') ')[1].split(' '); return (Number(f[11]) + Number(f[12])) / 100; };
const rss = () => Math.round(Number(/VmRSS:\s+(\d+)/.exec(readFileSync(`/proc/${server.pid}/status`, 'utf8'))[1]) / 1024);
let got = [];
let ready = 0;
const phones = Array.from({ length: N }, () => {
  const p = {};
  request(`${BASE}/events?join=1`, { agent: false }, (res) => {
    let text = '';
    res.setEncoding('utf8').on('data', (d) => {
      text += d;
      for (let end; (end = text.indexOf('\n\n')) >= 0; text = text.slice(end + 2)) {
        const [, e, data] = /^event: (\w+)\ndata: (.*)$/.exec(text.slice(0, end));
        if (e === 'light') p.token = JSON.parse(data).token;
        if (e === 'mode') { got.push(performance.now()); if (!p.ready) ready++; p.ready = true; }
      }
    });
  }).end();
  return p;
});
const t0 = performance.now();
while (ready < N) await wait(5);
console.log(`${N} phones joined in ${Math.round(performance.now() - t0)} ms`);
let refused = 0;
const talk = setInterval(() => phones.forEach((p) => setTimeout(async () => { if ((await fetch(`${BASE}/here?t=${p.token}`)).status !== 204) refused++; }, Math.random() * 3500)), 4000);
const c0 = cpu();
await wait(16_000);
const idle = ((cpu() - c0) / 16) * 100;
const runs = [];
for (let i = 0; i < 6; i++) {
  got = [];
  const t = performance.now();
  await fetch(`${BASE}/mode`, { method: 'POST', headers: { Authorization: `Bearer ${SECRET}` }, body: JSON.stringify({ mode: i % 2 ? 'night' : 'day' }) });
  while (got.length < N) await wait(2);
  const ms = got.map((x) => x - t).sort((a, b) => a - b);
  runs.push([ms[0], ms[N >> 1], ms[N - 1]]);
  await wait(1200);
}
clearInterval(talk);
for (const [a, b, c] of runs) console.log(`change: first ${a.toFixed(1)} ms, half ${b.toFixed(1)} ms, all ${c.toFixed(1)} ms`);
console.log(`server: ${idle.toFixed(1)} % of a core with ${N} phones here, ${rss()} MB; refused signs of life: ${refused}`);
server.kill();
process.exit(refused ? 1 : 0);
