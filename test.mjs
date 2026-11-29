// node test.mjs  (no Chrome or ChatGPT needed)
import assert from 'node:assert/strict';
import http from 'node:http';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { verdict, oneLine, isLimit } from './chatgpt.mjs';

assert.equal(oneLine('  glass  vases,\nsass '), 'glass vases, sass');

// the card title comes from "name — description"; anything else stays whole
const page = fs.readFileSync(new URL('./ui/index.html', import.meta.url), 'utf8').replace(/\r\n/g, '\n');
const heading = new Function(`${page.match(/function heading\(label\) \{[\s\S]*?\n\}/)[0]}; return heading;`)();
assert.deepEqual(heading('2. Sunset by the sea — On a terrace.'), ['Sunset by the sea', 'On a terrace.']);
assert.deepEqual(heading('. The first harvest — A couple.'), ['The first harvest', 'A couple.']);
assert.deepEqual(heading('Remove background'), ['', 'Remove background']);
const long = 'A very long sentence that goes on and on well past any sensible title length — then more';
assert.deepEqual(heading(long), ['', long]);

// a card from a tool alone shows its name as a centered title; anything with words stays a normal prompt
const toolOnly = new Function(`${page.match(/function toolOnly\(text\) \{[\s\S]*?\n\}/)[0]}; return toolOnly;`)();
for (const name of ['Erase', 'Remove background', 'Resize to 16:9', 'Markup', 'Comment']) assert.ok(toolOnly(name), name);
for (const text of ['Erase the logo', 'Comment: bigger', 'Edit: Erase', '']) assert.ok(!toolOnly(text), text);

// a marking tool's card shows only the marked copy; every other card shows all its pictures
const cardPictures = new Function(`${page.match(/const GUIDE = .*\nfunction cardPictures[\s\S]*?\n\}/)[0]}; return cardPictures;`)();
const marked = 'Two pictures are attached: the original, and a copy of it with my markings. Edit the original. Remove it.';
assert.deepEqual(cardPictures(marked, ['original.png', 'marked.jpg']), ['marked.jpg']);
assert.deepEqual(cardPictures('Erase the logo', ['a.png', 'b.png']), ['a.png', 'b.png']);
assert.deepEqual(cardPictures(undefined, undefined), []);

// chat: numbered ideas are read from a reply, and a message of numbers alone picks them
const part = (name) => new Function(`${page.match(new RegExp(`function ${name}\\([a-z]+\\) \\{[\\s\\S]*?\\n\\}`))[0]}; return ${name};`)();
const ideas = part('ideas'), picks = part('picks');
assert.deepEqual(ideas('Sure:\n\nIdea 1: Beach — A waiter.\n\n**2.** Garden — Two friends\nwith plants.\n\nWhich one?'),
  { 1: 'Beach — A waiter.', 2: 'Garden — Two friends with plants.' });
assert.deepEqual(ideas('3) Grill — Smoke.\n[4] - Morning — Coffee.')[3], 'Grill — Smoke.');
assert.deepEqual(ideas('I have 2 options and 10% more.'), {});
assert.deepEqual(picks('2'), ['2']);
assert.deepEqual(picks('1, 3 y 4.'), ['1', '3', '4']);
assert.deepEqual(picks('1 1 2'), ['1', '2']);
for (const text of ['make 2 more', 'idea 1', '2 beach scenes', '']) assert.deepEqual(picks(text), [], text);

// only "IMAGE:" lines order pictures; everything else is shown as chat, and one reply cannot order more than 8
const orders = part('orders');
assert.deepEqual(orders('IMAGE: A bottle on a beach\n**IMAGE:** A garden'), { prompts: ['A bottle on a beach', 'A garden'], rest: '' });
assert.deepEqual(orders('Claro.\nIMAGE: Tacos'), { prompts: ['Tacos'], rest: 'Claro.' });
for (const text of ['Hi! What now?', 'Image: a format', 'Idea 1: Beach — IMAGE: no', 'IMAGE:  ']) assert.deepEqual(orders(text).prompts, [], text);
assert.equal(orders('IMAGE: x\n'.repeat(20)).prompts.length, 8);

// a reply's formatting becomes elements, never HTML; the stand-in elements are written out as plain tags to compare
const make = (localName, props = {}, ...childNodes) => ({ localName, ...props, childNodes, append(...more) { this.childNodes.push(...more); } });
const source = ['inline', 'markdown'].map((name) => page.match(new RegExp(`function ${name}\\(text\\) \\{[\\s\\S]*?\\n\\}`))[0]).join('\n');
const markdown = new Function('el', `${source}; return markdown;`)(make);
const flat = (n) => (typeof n === 'string' ? n : `<${n.localName}>${n.textContent ?? n.childNodes.map(flat).join('')}</${n.localName}>`);
const shown = (text) => markdown(text).map(flat).join('');
assert.equal(shown('## Title\nSome **bold** and *slanted* `code`.'), '<h2>Title</h2><p>Some <strong>bold</strong> and <em>slanted</em> <code>code</code>.</p>');
assert.equal(shown('- one\n- two\n  - inner\n\n3. three\n\n4. four'), '<ul><li>one</li><li>two<ul><li>inner</li></ul></li></ul><ol><li>three</li><li>four</li></ol>');
assert.equal(markdown('3. three')[0].start, 3);
assert.equal(shown('| a | b |\n| --- | --- |\n| 1 | 2 |'), '<table><tr><th>a</th><th>b</th></tr><tr><td>1</td><td>2</td></tr></table>');
assert.equal(shown('```js\nx * y * z\n```\n---\n> quoted'), '<pre><code>x * y * z</code></pre><hr></hr><blockquote><p>quoted</p></blockquote>');
assert.equal(shown('<img src=x onerror=alert(1)> 5 * 3 * 2 snake_case_name'), '<p><img src=x onerror=alert(1)> 5 * 3 * 2 snake_case_name</p>'); // stays text
assert.equal(shown('[run](javascript:alert(1))'), '<p>[run](javascript:alert(1))</p>');
assert.equal(shown('[site](https://a.test)'), '<p><span>site (https://a.test)</span></p>');
assert.deepEqual(ideas('### Idea 1: Beach — A waiter.'), { 1: 'Beach — A waiter.' });

assert.equal(verdict({ busy: true, image: 'x', text: '' }, 99), 'wait');
assert.equal(verdict({ busy: false, image: 'x', text: '' }, 1), 'wait');
assert.equal(verdict({ busy: false, image: 'x', text: 'Edit' }, 2), 'done');
assert.equal(verdict({ busy: false, image: '', text: 'I cannot' }, 14), 'wait');
assert.equal(verdict({ busy: false, image: '', text: 'I cannot' }, 15), 'refused');
assert.equal(verdict({ busy: false, image: '', text: '' }, 99), 'wait');
assert.equal(verdict({ busy: false, image: '', text: "You've hit the image generation limit" }, 2), 'limit');
assert.equal(verdict({ busy: true, image: '', text: '', popup: 'Too many requests' }, 0), 'limit');
assert.ok(isLimit("You're generating images too quickly."));
assert.ok(!isLimit('I cannot create that image.'));

const PORT = 5199;
const OUT_DIR = fs.mkdtempSync(path.join(os.tmpdir(), 'grid-test-'));
async function start() {
  const s = spawn(process.execPath, ['server.mjs'], { cwd: import.meta.dirname, env: { ...process.env, PORT, OUT_DIR } });
  await new Promise((ok) => s.stdout.once('data', ok));
  return s;
}
let srv = await start();
const request = (url, { method = 'GET', headers = {}, body } = {}) => new Promise((ok, no) => {
  http.request({ port: PORT, host: '127.0.0.1', path: url, method, headers }, (r) => {
    let text = ''; r.on('data', (c) => { text += c; }); r.on('end', () => ok({ status: r.statusCode, text }));
  }).on('error', no).end(body);
});
const status = async (...a) => (await request(...a)).status;
const post = (url, body) => request(url, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
try {
  assert.equal(await status('/'), 200);
  assert.equal(await status('/', { headers: { host: 'evil.example' } }), 403);
  assert.equal(await status('/', { headers: { host: `localhost:${PORT}` } }), 403); // 127.0.0.1 only
  assert.equal(await status('/api/generate', { method: 'POST', headers: { 'content-type': 'text/plain' }, body: '{"prompt":"x"}' }), 415);
  assert.equal((await post('/api/generate', {})).status, 400);
  assert.equal((await post('/api/generate', { prompt: 'x', refs: ['nope.png'] })).status, 400);
  assert.equal((await post('/api/generate', { prompt: 'x', edit: true })).status, 400);
  assert.equal((await post('/api/upload', { data: 'data:text/html;base64,aGk=' })).status, 400);
  // a job stopped before it starts never reaches Chrome
  assert.equal((await post('/api/cancel', { job: 'j1' })).status, 200);
  assert.match((await post('/api/generate', { prompt: 'x', job: 'j1' })).text, /Stopped/);
  assert.equal(await status('/out/..%2Fserver.mjs'), 404);
  const data = 'data:image/png;base64,iVBORw0KGgo=';
  const first = JSON.parse((await post('/api/upload', { data })).text).file;
  assert.equal(JSON.parse((await post('/api/upload', { data })).text).file, first);
  assert.equal(await status(`/out/${first}`), 200);
  assert.equal(await status('/tools.js'), 200);
  assert.equal(await status('/settings.js'), 200);
  assert.deepEqual(JSON.parse((await request('/api/history')).text), []); // attaching alone makes no card
  assert.equal((await post('/api/discard', { file: first })).status, 404);

  // a sent result made from one attachment, then a restart: that one stays, the unsent one is forgotten
  const unsent = JSON.parse((await post('/api/upload', { data: 'data:image/png;base64,iVBORw0KGgoA' })).text).file;
  fs.writeFileSync(path.join(OUT_DIR, 'result.png'), 'x');
  fs.writeFileSync(path.join(OUT_DIR, 'result.png.json'), JSON.stringify({ prompt: 'x', refs: [first] }));
  const recent = JSON.parse((await post('/api/upload', { data: 'data:image/png;base64,iVBORw0KGgoB' })).text).file;
  const old = new Date(Date.now() - 2 * 3600e3);
  for (const f of [first, unsent]) fs.utimesSync(path.join(OUT_DIR, 'attachments', f), old, old);
  srv.kill();
  srv = await start();
  assert.equal(await status(`/out/${first}`), 200);
  assert.equal(await status(`/out/${unsent}`), 404);
  assert.equal(await status(`/out/${recent}`), 200); // may belong to a job still running in the app
  assert.deepEqual(JSON.parse((await request('/api/history')).text).map((i) => i.file), ['result.png']);
  assert.equal(await status('/out/result.png.json'), 404);
  assert.equal((await post('/api/discard', { file: '../server.mjs' })).status, 404);
  assert.equal((await post('/api/discard', { file: 'result.png' })).status, 200);
  assert.deepEqual(JSON.parse((await request('/api/history')).text), []);
  assert.equal(await status('/out/result.png'), 200); // kept in removed/, so cards made from it still work
  assert.equal((await post('/api/discard', { file: 'result.png' })).status, 404);
  console.log('all checks passed');
} finally { srv.kill(); fs.rmSync(OUT_DIR, { recursive: true, force: true }); }
