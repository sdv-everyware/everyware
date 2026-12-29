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

import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { request } from 'node:http';
import { after, before, test } from 'node:test';
import { fileURLToPath } from 'node:url';

const PORT = 8612;
const SECRET = 'only-for-the-tests-0123456789';
const BASE = `http://127.0.0.1:${PORT}`;
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
let server;
let log = '';
before(async () => {
  server = spawn(process.execPath, [fileURLToPath(new URL('../server.mjs', import.meta.url))], { env: { PATH: '', PORT, AUDIENCE_SECRET: SECRET, PRESENTER_ORIGIN: 'http://127.0.0.1:9999' } });
  server.stdout.on('data', (d) => (log += d));
  server.stderr.on('data', (d) => (log += d));
  while (!log.includes('presenter:')) await wait(20);
});
after(() => server.kill());

// a stream as a list of [event, data]
function stream(path, headers = {}) {
  const events = [];
  const s = { events, last: (name) => events.findLast(([e]) => e === name)?.[1], close: () => req.destroy() };
  const req = request(BASE + path, { headers, agent: false }, (res) => {
    s.status = res.statusCode;
    s.headers = res.headers;
    let text = '';
    res.setEncoding('utf8').on('data', (d) => {
      text += d;
      for (let end; (end = text.indexOf('\n\n')) >= 0; text = text.slice(end + 2)) {
        const [, e, data] = /^event: (\w+)\ndata: (.*)$/.exec(text.slice(0, end));
        events.push([e, JSON.parse(data)]);
      }
    });
    res.on('error', () => {}).on('close', () => (s.ended = true));
  });
  req.on('error', () => {}).end();
  return s;
}
const until = async (f, ms = 3000) => {
  for (const end = Date.now() + ms; Date.now() < end; await wait(20)) if (f()) return;
  assert.fail(`not in ${ms} ms: ${f}`);
};
const say = (body, headers = { Authorization: `Bearer ${SECRET}` }) => fetch(`${BASE}/mode`, { method: 'POST', body, headers });
const here = (t) => fetch(`${BASE}/here?t=${t}`).then((r) => r.status);

test('phones, seats and the mode', async () => {
  const hall = stream('/presenter/stream');
  await until(() => hall.last('state'));
  assert.deepEqual(hall.last('state'), { mode: 'night', online: 0, lights: [] });

  const looker = stream('/events'); // not joined: hears, is not counted
  const [a, b, c] = [1, 2, 3].map(() => stream('/events?join=1'));
  await until(() => hall.last('state').online === 3);
  assert.deepEqual(hall.last('state').lights, [1, 2, 3]);
  const seats = [a, b, c].map((s) => s.last('light'));
  assert.deepEqual(seats.map((s) => s.number).sort(), [1, 2, 3]);

  assert.equal((await say('{"mode":"day"}')).status, 204);
  await until(() => [looker, a, b, c].every((s) => s.last('mode') === 'day') && hall.last('state').mode === 'day');
  const late = stream('/events');
  await until(() => late.last('mode') === 'day');

  // a short drop keeps the seat, and nobody gets it meanwhile
  const two = seats.findIndex((s) => s.number === 2);
  [a, b, c][two].close();
  await until(() => hall.last('state').online === 2);
  const other = stream('/events?join=1');
  await until(() => other.last('light'));
  assert.equal(other.last('light').number, 4);
  const back = stream(`/events?join=1&t=${seats[two].token}`);
  await until(() => back.last('light'));
  assert.deepEqual(back.last('light'), seats[two]);
  await until(() => hall.last('state').online === 4);

  // a phone that says nothing any more, with its line still open, is not counted after 10 s;
  // later its seat goes to the next one
  const talk = setInterval(() => [seats[(two + 1) % 3].token, seats[(two + 2) % 3].token, other.last('light').token].forEach(here), 2000);
  await until(() => hall.last('state').online === 3, 10_500);
  assert.ok(!hall.last('state').lights.includes(2));
  await wait(7500);
  assert.equal(await here(seats[two].token), 410);
  const next = stream('/events?join=1');
  await until(() => next.last('light'));
  assert.equal(next.last('light').number, 2);
  clearInterval(talk);
  [hall, looker, a, b, c, late, other, back, next].forEach((s) => s.close());
});

test('only the secret changes the mode, and only to night or day', async () => {
  const hall = stream('/presenter/stream');
  await until(() => hall.last('state'));
  const mode = hall.last('state').mode;
  for (const headers of [{}, { Authorization: 'Bearer wrong' }, { Authorization: SECRET }, { Authorization: `Bearer ${SECRET}x` }]) assert.equal((await say('{"mode":"night"}', headers)).status, 401);
  for (const body of ['', 'day', '{"mode":"noon"}', 'null', '[]', '{"mode":["day"]}']) assert.equal((await say(body)).status, 400, body);
  const big = await say('x'.repeat(100_000)).then((r) => r.status, () => 'cut');
  assert.ok(big === 413 || big === 'cut');
  assert.equal((await fetch(`${BASE}/mode`)).status, 404);
  assert.equal((await fetch(`${BASE}/../server.mjs`)).status, 404);
  assert.equal((await fetch(`${BASE}/here?t=x`)).status, 410);
  assert.equal(hall.last('state').mode, mode);
  hall.close();
});

test('the panel page of the set origin may use it, no other', async () => {
  const cors = async (origin) => (await fetch(`${BASE}/mode`, { method: 'OPTIONS', headers: { Origin: origin } })).headers.get('access-control-allow-origin');
  assert.equal(await cors('http://127.0.0.1:9999'), 'http://127.0.0.1:9999');
  assert.equal(await cors('https://evil.example'), null);
  const ask = await fetch(`${BASE}/presenter/stream`, { method: 'OPTIONS', headers: { Origin: 'http://127.0.0.1:9999' } });
  assert.match(ask.headers.get('access-control-allow-headers'), /Authorization/);
});

test('a panel with the secret always has a place', async () => {
  const path = '/presenter/stream';
  const Authorization = `Bearer ${SECRET}`;
  const open = Array.from({ length: 20 }, () => stream(path));
  await until(() => open.every((s) => s.last('state')));
  const more = stream(path);
  await until(() => more.status);
  assert.equal(more.status, 503); // all open places are taken

  const panels = [];
  for (let i = 0; i < 5; i++) {
    panels.push(stream(path, { Authorization }));
    await until(() => panels[i].last('state'));
  }
  const again = stream(path, { Authorization }); // the sixth: the oldest goes, nobody else
  await until(() => again.last('state') && panels[0].ended);
  assert.ok([...panels.slice(1), ...open].every((s) => !s.ended));

  // all of them still hear
  const wanted = again.last('state').mode === 'day' ? 'night' : 'day';
  await say(JSON.stringify({ mode: wanted }));
  await until(() => [again, ...panels.slice(1), ...open].every((s) => s.last('state').mode === wanted));

  // a wrong secret gets no place, neither kind, and moves nobody
  for (const wrong of ['Bearer wrong', SECRET, `Bearer ${SECRET}x`, '']) {
    const s = stream(path, { Authorization: wrong });
    await until(() => s.status);
    assert.equal(s.status, 401, wrong);
  }
  // the places of panels are no places for others
  panels.slice(1).forEach((s) => s.close());
  await wait(100);
  const still = stream(path);
  await until(() => still.status);
  assert.equal(still.status, 503);
  assert.ok(!again.ended);
  [again, ...open].forEach((s) => s.close());
  await wait(100);
});

test('more phones than seats: everybody hears, 200 have a number', async () => {
  const hall = stream('/presenter/stream');
  const all = Array.from({ length: 210 }, () => stream('/events?join=1'));
  await until(() => all.every((s) => s.last('light')), 6000);
  const numbers = all.map((s) => s.last('light').number);
  const seated = numbers.filter(Boolean);
  assert.equal(new Set(seated).size, seated.length);
  assert.ok(seated.every((n) => n <= 200) && numbers.some((n) => n === 0));
  await until(() => hall.last('state').online === 210);
  assert.equal(hall.last('state').lights.length, seated.length);
  await say('{"mode":"night"}');
  await until(() => all.every((s) => s.last('mode') === 'night'));
  const states = hall.events.filter(([e]) => e === 'state').length;
  assert.ok(states < 40, `${states} states`);
  [hall, ...all].forEach((s) => s.close());
});

test('the log says nothing of a phone', () => assert.doesNotMatch(log, /token|127\.0\.0\.1:\d{5}|join|user-agent|Bearer/i));
