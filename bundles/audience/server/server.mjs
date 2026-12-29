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

// The hall as a light of the house: phones listen, one presenter says night or day.
//
// Phones only read. The one route that changes something is POST /mode, with the secret.
// Nothing about a phone is kept but a random token, its seat (its light number) and when it was
// last here; 15 s after it is gone that is forgotten too.
import { createHash, randomBytes, timingSafeEqual } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { homedir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const HOST = '127.0.0.1'; // hosted: a reverse proxy on the same machine, with HTTPS
const PORT = Number(process.env.PORT || 8611);
const PUBLIC_URL = process.env.PUBLIC_URL || `http://127.0.0.1:${PORT}/`; // what the QR code says
// The page with the panel may send the mode from here, e.g. http://127.0.0.1:8000
const PRESENTER_ORIGIN = process.env.PRESENTER_ORIGIN || '';

const MAX_STREAMS = 600;
const MAX_BODY = 64;
const MAX_PRESENTERS = 20; // open to read, so anybody can take these places
const MAX_PANELS = 5; // with the secret: places of their own
const MAX_PHONES = 4000; // also the ones that left a moment ago
const SEATS = 200;
const BEAT_MS = 4000; // the server's sign of life, and how often a phone says it is here
const GONE_MS = 9000; // a phone not heard of for so long is not counted
const SEAT_MS = 15_000; // and its seat is free after so long, not at every short drop
const TELL_MS = 200; // presenters hear of changes 5 times a second at most

function secret() {
  const fromEnv = process.env.AUDIENCE_SECRET;
  const file = process.env.AUDIENCE_SECRET_FILE || join(homedir(), '.config/audience-demo/secret');
  let value = fromEnv;
  if (!value) {
    try {
      value = readFileSync(file, 'utf8').trim();
    } catch (e) {
      if (e.code !== 'ENOENT') throw e;
      value = randomBytes(24).toString('base64url');
      mkdirSync(dirname(file), { recursive: true, mode: 0o700 });
      writeFileSync(file, `${value}\n`, { mode: 0o600, flag: 'wx' });
    }
    console.log(`secret: ${file}`);
  }
  if (value.length < 16) throw new Error('the secret needs 16 characters or more');
  return createHash('sha256').update(value).digest();
}
const SECRET = secret();

function authorized(req) {
  const given = /^Bearer (\S{1,200})$/.exec(req.headers.authorization || '');
  // both hashed: equal lengths, and the time says nothing about the secret
  return !!given && timingSafeEqual(createHash('sha256').update(given[1]).digest(), SECRET);
}

let mode = 'night';
const phones = new Map(); // token -> { seat, seen, streams }, seat 0: none was free
const listeners = new Set(); // every phone's stream, joined or not
const presenters = new Set();
const panels = new Set(); // presenters that showed the secret, oldest first

const isOnline = (p, now) => p.streams > 0 && now - p.seen < GONE_MS;

function hall() {
  const now = Date.now();
  const here = [...phones.values()].filter((p) => isOnline(p, now));
  return { mode, online: here.length, lights: here.map((p) => p.seat).filter(Boolean).sort((a, b) => a - b) };
}

function freeSeat() {
  const taken = new Set([...phones.values()].map((p) => p.seat));
  for (let seat = 1; seat <= SEATS; seat++) if (!taken.has(seat)) return seat;
  return 0;
}

// The phone of the token, or a new one; null when there are too many.
function phone(token) {
  const known = phones.get(token);
  if (known) {
    known.seat ||= freeSeat();
    return [token, known];
  }
  if (phones.size >= MAX_PHONES) return null;
  const fresh = randomBytes(12).toString('base64url');
  const p = { seat: freeSeat(), seen: Date.now(), streams: 0 };
  phones.set(fresh, p);
  return [fresh, p];
}

function forgetTheGone() {
  const now = Date.now();
  // one that wakes up later is not known any more and joins again
  for (const [token, p] of phones) if (now - p.seen > SEAT_MS) phones.delete(token);
}

// ---- streams -----------------------------------------------------------------------------

const send = (res, event, data) => {
  // a reader that does not read is let go, it would fill the memory
  if (res.writableLength > 64 * 1024) res.destroy();
  else res.write(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`);
};

function openStream(req, res, set, most, cors = {}) {
  if (set === panels && set.size >= most) {
    // a panel that starts again always gets in; its old line may still look alive
    const [oldest] = set;
    set.delete(oldest);
    oldest.destroy();
  }
  if (set.size >= most) {
    res.writeHead(503, { 'Retry-After': '5' }).end();
    return false;
  }
  req.socket.setNoDelay(true);
  res.writeHead(200, {
    'Content-Type': 'text/event-stream',
    'Cache-Control': 'no-cache, no-transform',
    'X-Accel-Buffering': 'no',
    'X-Content-Type-Options': 'nosniff',
    ...cors,
  });
  set.add(res);
  res.on('error', () => {});
  return true;
}

function phoneStream(req, res, query) {
  const joining = query.get('join') === '1' ? phone(query.get('t') || '') : [];
  if (!joining) return void res.writeHead(503, { 'Retry-After': '5' }).end();
  if (!openStream(req, res, listeners, MAX_STREAMS)) return;
  const [token, p] = joining;
  if (p) {
    p.streams += 1;
    p.seen = Date.now();
    send(res, 'light', { token, number: p.seat });
    tellPresenters();
  }
  send(res, 'mode', mode); // also for the one who comes late
  res.on('close', () => {
    listeners.delete(res);
    if (p) {
      p.streams -= 1;
      tellPresenters();
    }
  });
}

let told = '';
let telling = null;
function tellPresenters() {
  telling ??= setTimeout(() => {
    telling = null;
    const state = hall();
    const now = JSON.stringify(state);
    if (now === told) return;
    told = now;
    for (const res of [...panels, ...presenters]) send(res, 'state', state);
  }, TELL_MS);
}

setInterval(() => {
  for (const res of [...listeners, ...panels, ...presenters]) send(res, 'beat', 0);
}, BEAT_MS);
setInterval(() => {
  forgetTheGone();
  tellPresenters(); // of the ones that went without a word
}, 1000);

// ---- pages -------------------------------------------------------------------------------

const PAGES = Object.fromEntries(
  Object.entries({ '/': 'index.html', '/presenter': 'presenter.html' }).map(([path, file]) => {
    const body = readFileSync(join(HERE, 'public', file), 'utf8').replaceAll('%PUBLIC_URL%', new URL(PUBLIC_URL).href);
    const hashes = (tag) =>
      [...body.matchAll(new RegExp(`<${tag}>([\\s\\S]*?)</${tag}>`, 'g'))]
        .map((m) => `'sha256-${createHash('sha256').update(m[1]).digest('base64')}'`)
        .join(' ');
    const csp =
      `default-src 'none'; script-src ${hashes('script')}; style-src ${hashes('style')}; ` +
      `connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'`;
    return [path, { body, csp }];
  }),
);

// ---- routes ------------------------------------------------------------------------------

const answer = (res, status, headers = {}) => res.writeHead(status, { 'Cache-Control': 'no-store', ...headers }).end();

function setMode(req, res, cors) {
  let body = '';
  let refused = false;
  req.setEncoding('utf8');
  req.on('data', (chunk) => {
    body += chunk;
    if (body.length > MAX_BODY && !refused) {
      refused = true;
      answer(res, 413, { Connection: 'close', ...cors });
      req.destroy();
    }
  });
  req.on('end', () => {
    if (refused) return;
    let wanted;
    try {
      wanted = JSON.parse(body)?.mode;
    } catch {}
    if (wanted !== 'night' && wanted !== 'day') return answer(res, 400, cors);
    if (mode !== wanted) {
      mode = wanted;
      for (const stream of listeners) send(stream, 'mode', mode);
      tellPresenters();
      console.log(`mode: ${mode}`);
    }
    answer(res, 204, cors);
  });
  req.on('error', () => {});
}

const server = createServer({ maxHeaderSize: 8192, headersTimeout: 10_000, requestTimeout: 10_000 }, (req, res) => {
  let url;
  try {
    url = new URL(req.url, 'http://localhost');
  } catch {
    return answer(res, 400);
  }
  const cors =
    PRESENTER_ORIGIN && req.headers.origin === PRESENTER_ORIGIN
      ? { 'Access-Control-Allow-Origin': PRESENTER_ORIGIN, Vary: 'Origin' }
      : {};
  const route = `${req.method} ${url.pathname}`;
  switch (route) {
    case 'GET /':
    case 'GET /presenter': {
      const page = PAGES[url.pathname];
      return res
        .writeHead(200, {
          'Content-Type': 'text/html; charset=utf-8',
          'Content-Security-Policy': page.csp,
          'X-Content-Type-Options': 'nosniff',
          'Referrer-Policy': 'no-referrer',
          'Cache-Control': 'no-cache',
        })
        .end(page.body);
    }
    case 'GET /events':
      return phoneStream(req, res, url.searchParams);
    case 'GET /here': {
      const p = phones.get(url.searchParams.get('t') || '');
      if (!p || p.streams === 0) return answer(res, 410); // the phone opens its stream again
      p.seen = Date.now();
      return answer(res, 204);
    }
    case 'GET /presenter/stream': { // open to read: seat numbers and a count, nothing of a person
      const known = req.headers.authorization !== undefined;
      if (known && !authorized(req)) return answer(res, 401, { Connection: 'close', ...cors });
      const set = known ? panels : presenters;
      if (!openStream(req, res, set, known ? MAX_PANELS : MAX_PRESENTERS, cors)) return;
      res.on('close', () => set.delete(res));
      return send(res, 'state', hall());
    }
    case 'POST /mode':
      if (!authorized(req)) return answer(res, 401, { Connection: 'close', ...cors });
      return setMode(req, res, cors);
    case 'OPTIONS /mode':
    case 'OPTIONS /presenter/stream':
      return answer(res, 204, {
        ...cors,
        'Access-Control-Allow-Headers': 'Authorization, Content-Type',
        'Access-Control-Allow-Methods': 'GET, POST',
      });
    default:
      return answer(res, 404);
  }
});
server.maxConnections = MAX_STREAMS * 3;
server.on('clientError', (_e, socket) => socket.destroy());
server.listen(PORT, HOST, () => console.log(`http://${HOST}:${PORT}/  presenter: /presenter  QR code: ${PUBLIC_URL}`));
