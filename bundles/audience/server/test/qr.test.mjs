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

// Reads the presenter's QR code back with a decoder of its own: format, mask, blocks, text,
// and the Reed-Solomon syndromes, which are all 0 only when the check words are right.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
const page = readFileSync(new URL('../public/presenter.html', import.meta.url), 'utf8');
const qrCode = new Function(`${page.slice(page.indexOf('function qrCode'), page.indexOf("\n{\n  const grid"))}; return qrCode;`)();

const EXP = [1];
for (let i = 1; i < 255; i++) EXP[i] = EXP[i - 1] & 128 ? ((EXP[i - 1] << 1) ^ 0x11d) & 255 : EXP[i - 1] << 1;
const LOG = Object.fromEntries(EXP.map((v, i) => [v, i]));
const mul = (a, b) => (a && b ? EXP[(LOG[a] + LOG[b]) % 255] : 0);
// from the tables of ISO/IEC 18004: level M, [data words of each block], check words, alignment
const TABLE = {
  1: [[16], 10, []], 2: [[28], 16, [6, 18]], 3: [[44], 26, [6, 22]], 4: [[32, 32], 18, [6, 26]], 5: [[43, 43], 24, [6, 30]],
  6: [[27, 27, 27, 27], 16, [6, 34]], 7: [[31, 31, 31, 31], 18, [6, 22, 38]], 8: [[38, 38, 39, 39], 22, [6, 24, 42]],
  9: [[36, 36, 36, 37, 37], 22, [6, 26, 46]], 10: [[43, 43, 43, 43, 44], 26, [6, 28, 50]],
};
const FORMAT = ['101010000010010', '101000100100101', '101111001111100', '101101101001011', '100010111111001', '100000011001110', '100111110010111', '100101010100000'];
const MASK = [(i, j) => (i + j) % 2, (i) => i % 2, (_, j) => j % 3, (i, j) => (i + j) % 3, (i, j) => ((i >> 1) + ((j / 3) | 0)) % 2,
  (i, j) => ((i * j) % 2) + ((i * j) % 3), (i, j) => (((i * j) % 2) + ((i * j) % 3)) % 2, (i, j) => (((i + j) % 2) + ((i * j) % 3)) % 2];

function read(g) {
  const n = g.length, v = (n - 17) / 4;
  const [sizes, ec, spots] = TABLE[v];
  const row8 = [0, 1, 2, 3, 4, 5, 7, 8].map((x) => g[8][x]).concat([7, 5, 4, 3, 2, 1, 0].map((y) => g[y][8])).join('');
  const other = [1, 2, 3, 4, 5, 6, 7].map((k) => g[n - k][8]).concat([8, 7, 6, 5, 4, 3, 2, 1].map((k) => g[8][n - k])).join('');
  assert.equal(row8, other, 'both copies of the format');
  const m = FORMAT.indexOf(row8);
  assert.ok(m >= 0, `format ${row8} is no level M`);
  const reserved = (i, j) => (i < 9 && j < 9) || (i < 9 && j >= n - 8) || (i >= n - 8 && j < 9) || i === 6 || j === 6 ||
    (v >= 7 && ((i < 6 && j >= n - 11) || (j < 6 && i >= n - 11))) ||
    spots.some((a) => spots.some((b) => Math.abs(i - a) < 3 && Math.abs(j - b) < 3 && !((a === 6 && b === 6) || (a === 6 && b === n - 7) || (a === n - 7 && b === 6))));
  const bits = [];
  let up = true;
  for (let c = n - 1; c > 0; c -= 2, up = !up) {
    if (c === 6) c--;
    for (let k = 0; k < n; k++) for (const j of [c, c - 1]) { const i = up ? n - 1 - k : k; if (!reserved(i, j)) bits.push(g[i][j] ^ (MASK[m](i, j) === 0 ? 1 : 0)); }
  }
  const words = [];
  for (let i = 0; i + 8 <= bits.length; i += 8) words.push(parseInt(bits.slice(i, i + 8).join(''), 2));
  const blocks = sizes.map(() => []);
  let k = 0;
  for (let i = 0; i < Math.max(...sizes); i++) sizes.forEach((s, b) => i < s && blocks[b].push(words[k++]));
  for (let i = 0; i < ec; i++) blocks.forEach((b) => b.push(words[k++]));
  assert.equal(k, words.length, 'every word used');
  for (const b of blocks) for (let s = 0; s < ec; s++) assert.equal(b.reduce((a, w) => mul(a, EXP[s]) ^ w, 0), 0, 'syndrome');
  const all = blocks.flatMap((b, i) => b.slice(0, sizes[i])).map((w) => w.toString(2).padStart(8, '0')).join('');
  assert.equal(all.slice(0, 4), '0100');
  const cc = v < 10 ? 8 : 16, len = parseInt(all.slice(4, 4 + cc), 2);
  return [v, new TextDecoder().decode(Uint8Array.from({ length: len }, (_, i) => parseInt(all.substr(4 + cc + i * 8, 8), 2)))];
}

test('the QR code says the address, in every version', () => {
  const seen = new Set();
  for (let len = 1; len <= 210; len += 1) {
    const text = `https://light.example/${'aZ9-_'.repeat(50)}`.slice(0, len);
    const [v, back] = read(qrCode(text));
    assert.equal(back, text);
    seen.add(v);
  }
  assert.deepEqual([...seen].sort((a, b) => a - b), [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
  assert.throws(() => qrCode('x'.repeat(300)));
});
