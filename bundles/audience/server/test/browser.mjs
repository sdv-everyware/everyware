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

// Drives the real pages in a headless Chrome with a profile of its own: pictures, a film, checks.
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
const out = process.argv[2];
const PORT = 8614, SECRET = 'only-for-the-browser-test-0123', BASE = `http://127.0.0.1:${PORT}`;
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const dir = mkdtempSync(join(tmpdir(), 'audience-'));
const startServer = async () => {
  const s = spawn(process.execPath, [fileURLToPath(new URL('../server.mjs', import.meta.url))], { env: { PATH: '', PORT, AUDIENCE_SECRET: SECRET, PUBLIC_URL: 'https://light.example/' } });
  await new Promise((r) => s.stdout.on('data', (d) => String(d).includes('presenter:') && r()));
  return s;
};
let server = await startServer();
const chrome = spawn('google-chrome', ['--headless=new', '--disable-gpu', '--no-first-run', '--remote-debugging-port=0', `--user-data-dir=${dir}`, 'about:blank'], { stdio: ['ignore', 'ignore', 'pipe'] });
const wsUrl = await new Promise((r) => { let t = ''; chrome.stderr.on('data', (d) => { t += d; const m = /ws:\/\/\S+/.exec(t); if (m) r(m[0]); }); });
const ws = new WebSocket(wsUrl);
await new Promise((r) => (ws.onopen = r));
let id = 0; const waiting = new Map(); const errors = []; const frames = [];
ws.onmessage = ({ data }) => {
  const m = JSON.parse(data);
  if (m.id) { const [ok, no] = waiting.get(m.id); m.error ? no(new Error(m.error.message)) : ok(m.result); }
  if (m.method === 'Runtime.exceptionThrown') errors.push(m.params.exceptionDetails.exception?.description);
  if (m.method === 'Log.entryAdded' && m.params.entry.level === 'error') errors.push(m.params.entry.text);
  if (m.method === 'Page.screencastFrame') { frames.push([m.params.metadata.timestamp, m.params.data]); cdp('Page.screencastFrameAck', { sessionId: m.params.sessionId }, m.sessionId); }
};
const cdp = (method, params = {}, sessionId) => new Promise((ok, no) => { waiting.set(++id, [ok, no]); ws.send(JSON.stringify({ id, method, params, sessionId })); });
async function open(url, width = 390, height = 844, mobile = true) {
  const { targetId } = await cdp('Target.createTarget', { url: 'about:blank', newWindow: true });
  const { sessionId } = await cdp('Target.attachToTarget', { targetId, flatten: true });
  const c = (m, p) => cdp(m, p, sessionId);
  await Promise.all([c('Page.enable'), c('Runtime.enable'), c('Log.enable')]);
  await c('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: mobile ? 2 : 1, mobile });
  const page = {
    c, size: (w, h) => c('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 2, mobile: true }),
    js: async (e) => { const r = await c('Runtime.evaluate', { expression: e, awaitPromise: true, returnByValue: true, userGesture: true }); if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception.description); return r.result.value; },
    shot: async (name) => writeFileSync(join(out, `${name}.png`), Buffer.from((await c('Page.captureScreenshot')).data, 'base64')),
    until: async (e, ms = 5000) => { for (const end = Date.now() + ms; Date.now() < end; await wait(50)) if (await page.js(e)) return; throw new Error(`not in ${ms} ms: ${e}`); },
    close: () => cdp('Target.closeTarget', { targetId }),
  };
  await c('Page.navigate', { url });
  await page.until(`document.readyState === 'complete' && location.href !== 'about:blank'`);
  return page;
}
const fits = `(() => { const v = [innerWidth, innerHeight]; return [...document.querySelectorAll('h1, a, button, main p')].filter(e => e.offsetParent && !e.closest('[inert]')).every(e => { const r = e.getBoundingClientRect(); return r.left >= 0 && r.top >= 0 && r.right <= v[0] && r.bottom <= v[1]; }); })()`;
// the words and the part of the ring that is seen never meet: beside each other, or the land lies between
const apart = `(() => { const s = $('stage').getBoundingClientRect(), g = $('sun').getBoundingClientRect(), f = $('fx').getBoundingClientRect(), land = $('land').getBoundingClientRect().top;
  return [...document.querySelectorAll('main h1, main p, main a, main button')].filter(e => e.offsetParent).every(e => { const r = e.getBoundingClientRect(); return (r.left >= g.right && r.left >= f.right - 1) || (r.top >= land && r.top >= s.bottom); }); })()`;
const say = (mode) => fetch(`${BASE}/mode`, { method: 'POST', headers: { Authorization: `Bearer ${SECRET}` }, body: JSON.stringify({ mode }) });
try {
  const p = await open(`${BASE}/`);
  await p.until(`!first`);
  await wait(2400);
  await p.shot('1-night');
  await p.js(`$('join').click()`);
  await p.until(`$('number').textContent === 'You are light 1'`);
  await wait(2600);
  const wake = await p.js(`!!lock && !lock.released`);
  await p.shot('2-joined');

  mkdirSync(join(dir, 'f'));
  await p.c('Page.startScreencast', { format: 'png', everyNthFrame: 1 });
  await wait(700);
  await say('day');
  await wait(1900);
  await p.c('Page.stopScreencast');
  await say('day');
  await p.until(`at === 1`, 8000);
  await p.shot('4-day');
  assert.equal(await p.js(`getComputedStyle(document.querySelector('.d')).opacity`), '1');

  // the film and the picture in between: the sky set by hand, a frame each 1/30 s
  const film = join(dir, 'f'); let n = 0;
  // breath and z z z are set by hand too, or they would run at the speed of the camera
  const put = async (at) => { await p.js(`document.getAnimations().forEach((a) => { a.pause(); a.currentTime = ${6000 + n * 1000 / 30}; }); at = to = ${at}; draw()`); const d = (await p.c('Page.captureScreenshot', { format: 'jpeg', quality: 92 })).data; writeFileSync(join(film, `${String(n++).padStart(4, '0')}.jpg`), Buffer.from(d, 'base64')); return d; };
  const hold = (d, k) => { for (let i = 0; i < k; i++) writeFileSync(join(film, `${String(n++).padStart(4, '0')}.jpg`), Buffer.from(d, 'base64')); };
  for (let i = 0; i < 60; i++) await put(0);
  for (let i = 1; i <= 114; i++) { const d = await put(i / 114); if (i === 50) await p.shot('3-sunrise');
    if (i === 62) await p.shot('3-settling'); if (i === 114) hold(d, 45); }
  for (let i = 1; i <= 84; i++) await put(1 - i / 84);
  for (let i = 0; i < 30; i++) await put(0);
  await p.js(`document.getAnimations().forEach((a) => a.play()); at = to = 1; draw()`);
  const ff = spawnSync('ffmpeg', ['-v', 'error', '-y', '-framerate', '30', '-i', join(film, '%04d.jpg'), '-vf', 'scale=780:-2', '-c:v', 'libx264', '-crf', '20', '-pix_fmt', 'yuv420p', '-movflags', '+faststart', '-threads', '4', join(out, 'sunrise.mp4')]);
  assert.equal(ff.status, 0, String(ff.stderr));

  await say('night');
  await p.until(`at === 0`, 8000);

  // nothing moves: nothing is drawn
  const drawn = `(async () => { let n = 0; const old = g.clearRect; g.clearRect = function (...a) { n++; old.apply(g, a); }; const f = frame; let k = 0; frame = (t) => { k++; f(t); };
    await new Promise((r) => setTimeout(r, 1200)); g.clearRect = old; frame = f; return [n, k, fx.style.visibility, running]; })()`;
  assert.deepEqual(await p.js(drawn), [0, 0, 'hidden', false], 'night: at rest');

  // day, night, day while the lights still fly
  const watch = `new Promise((done) => { const a = []; const t = performance.now(); (function look() { a.push(at); if (at === to && !running) return done([a, performance.now() - t]); requestAnimationFrame(look); })(); })`;
  await say('day'); await p.until(`at > 0.3`); await say('night'); await p.until(`to === 0`); await p.until(`at < 0.24`);
  await say('day'); await p.until(`to === 1`);
  const [way, took] = await p.js(watch);
  assert.ok(way.every((v, i) => !i || v >= way[i - 1]) && way.at(-1) === 1, 'on to the day without a step back');
  assert.ok(took < 3900, `took ${took} ms`);
  assert.deepEqual(await p.js(drawn), [0, 0, 'hidden', false], 'day: at rest');
  assert.equal(await p.js(`$('sun').style.opacity`), '1');
  await say('night'); await p.until(`at === 0`, 8000);

  // the page in the background while the morning comes
  const { targetId: front } = await cdp('Target.createTarget', { url: 'about:blank' });
  await p.c('Emulation.setFocusEmulationEnabled', { enabled: false });
  const { windowId } = await p.c('Browser.getWindowForTarget');
  await cdp('Browser.setWindowBounds', { windowId, bounds: { windowState: 'minimized' } });
  await wait(300);
  const asleep = await p.js(`document.visibilityState`);
  await say('day'); await wait(5000);
  const behind = await p.js(`[at, to]`);
  await cdp('Browser.setWindowBounds', { windowId, bounds: { windowState: 'normal' } });
  await p.c('Page.bringToFront');
  await p.until(`at === 1 && !running`, 1500);
  await cdp('Target.closeTarget', { targetId: front });
  console.log('in the background the page was', asleep, 'at', behind, '; back in front: day');
  await say('night'); await p.until(`at === 0`, 8000);

  // a phone that needs 45 ms for each frame: fewer lights, the same time
  await p.js(`window.quick = draw; draw = () => { quick(); const t = performance.now(); while (performance.now() - t < 45); }; 1`);
  await say('day'); await p.until(`to === 1`);
  const [, slow] = await p.js(watch);
  const crowdLeft = await p.js(`[crowd, points.filter((x) => x.here > 0).length]`);
  assert.ok(slow < 4000 && crowdLeft[0] === 1 && crowdLeft[1] === 28, `slow phone: ${slow} ms, ${crowdLeft}`);
  await p.js(`draw = quick; crowd = 3; for (const x of points) x.here = 1; 1`);
  console.log('quick change:', Math.round(took), 'ms to the day; slow phone:', Math.round(slow), 'ms with', crowdLeft[1], 'lights');
  await say('night'); await p.until(`at === 0`, 8000);

  // a whole server gone and back, with the mode changed meanwhile
  server.kill();
  await p.until(`$('hint').textContent.startsWith('Connecting')`, 12000);
  server = await startServer();
  await say('day');
  await p.until(`at === 1 && $('hint').textContent.startsWith('Keep')`, 20000);

  // late, not joined; every size, night and day
  const late = await open(`${BASE}/`);
  await late.until(`!first`);
  assert.deepEqual(await late.js(`[at, running, $('fx').style.visibility, $('sun').style.opacity]`), [1, false, 'hidden', '1'], 'late: the day at once, no lights');
  for (const [w, h, d] of [[412, 915, 3.5], [1280, 800, 3], [320, 568, 2]]) {
    await late.c('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: d, mobile: true }); await wait(150);
    const px = await late.js(`fx.width * fx.height`);
    assert.ok(px <= 1.21e6, `canvas ${px}`); console.log(`canvas at ${w}x${h}, ratio ${d}:`, px, 'pixels');
  }
  for (const [w, h] of [[390, 844], [320, 568], [360, 640], [844, 390], [568, 320], [820, 1180]]) for (const at of [0, 1]) {
    await late.size(w, h); await late.js(`at = to = ${at}; draw()`); await wait(120);
    for (let x = 0; x <= 1; x += 0.05) if (!(await late.js(`at = to = ${x}; draw(); ${apart}`))) { errors.push(`${w}x${h} at ${x}: words over the ring`); break; }
    await late.js(`at = to = ${at}; draw()`);
    if (!(await late.js(fits))) { errors.push(`${w}x${h} at ${at}: something is cut`); await late.shot(`cut-${w}x${h}-${at}`); }
  }
  await late.size(568, 320); await late.js(`at = to = 0.45; draw()`); await wait(150); await late.shot('landscape-middle');
  await late.js(`at = to = 1; draw()`); await wait(150); await late.shot('landscape-day');
  await late.size(320, 568); await wait(150); await late.shot('small-day');

  // less motion: the ring only fades in
  await late.c('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
  await late.js(`at = to = 0.5; draw()`);
  assert.equal(await late.js(`$('fx').style.visibility`), 'hidden', 'no lights fly');
  const half = +(await late.js(`$('sun').style.opacity`)); assert.ok(half > 0.4 && half < 0.6, 'a plain fade');
  assert.equal(await late.js(`document.getAnimations().length`), 0, 'no breath, no z z z');
  await late.size(390, 844);
  for (const [x, open] of [[0, '0'], [1, '1']]) assert.equal(await late.js(`at = to = ${x}; draw(); $('eye-left').style.opacity`), open);

  // the page alone, from a file: Join, a tap to the day, a tap back
  const alone = join(dir, 'preview.html');
  assert.equal(spawnSync(process.execPath, [fileURLToPath(new URL('build-preview.mjs', import.meta.url)), alone]).status, 0);
  const pv = await open(`file://${alone}`);
  await pv.js(`$('join').click()`);
  await pv.until(`$('number').textContent === 'You are light 42' && glow === 1 && at === 0`);
  await pv.js(`document.body.click()`);
  await pv.until(`at === 1 && getComputedStyle(document.querySelector('.d')).opacity === '1'`, 9000);
  await pv.js(`document.body.click()`);
  await pv.until(`at === 0`, 9000);

  const pre = await open(`${BASE}/presenter`, 1280, 720, false);
  await pre.until(`$('count').textContent === '1'`);
  const enter = (s) => pre.js(`$('secret').value = ${JSON.stringify(s)}; $('ask').requestSubmit()`);
  await enter('wrong wrong wrong wrong');
  await pre.until(`$('state').textContent === 'This is not the secret.'`);
  errors.splice(errors.findIndex((e) => /401/.test(e)), 1);
  await enter(SECRET);
  await pre.until(`!$('keys').hidden`);
  await pre.js(`$('night').click()`);
  await pre.until(`$('night').getAttribute('aria-pressed') === 'true'`);
  await p.until(`to === 0`);
  await pre.shot('presenter');
  const expected = /ERR_CONNECTION_REFUSED|ERR_INCOMPLETE_CHUNKED|ERR_EMPTY_RESPONSE|ERR_CONNECTION_RESET/;
  console.log('wake lock held in Chrome:', wake, '| live frames in 1.9 s of sunrise:', frames.length, '| unexpected errors:', errors.filter((e) => !expected.test(e)));
} finally {
  server.kill(); chrome.kill(); await wait(500); rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
  process.exit();
}
