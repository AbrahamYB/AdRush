// AdRush, the web version: sends prompts to ChatGPT through Chrome, saves every result to ./out
import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';
import { createHash } from 'node:crypto';
import { fileURLToPath } from 'node:url';
import { makeImage } from './chatgpt.mjs';

const dir = path.dirname(fileURLToPath(import.meta.url));
const PORT = Number(process.env.PORT || 5180);
const HOST = `127.0.0.1:${PORT}`;
const out = process.env.OUT_DIR || path.join(dir, 'out');
const IMAGE = /\.(png|jpe?g|webp)$/i;
const MAX_REFS = 4;
const cancelled = new Set(); // jobs the user asked to stop, by the id the page gave them
fs.mkdirSync(out, { recursive: true });

const readBody = (req) => new Promise((ok, no) => {
  const b = []; let size = 0;
  req.on('data', (c) => { if ((size += c.length) <= 30e6) b.push(c); });
  req.on('end', () => (size > 30e6 ? no(new Error('Image is too large (20 MB max).')) : ok(Buffer.concat(b))));
  req.on('error', no);
});
const json = (res, code, obj) => { res.writeHead(code, { 'content-type': 'application/json' }); res.end(JSON.stringify(obj)); };

// out/ holds sent results (the cards), removed/ the discarded ones, attachments/ pictures sent along with a prompt
const removed = path.join(out, 'removed'), attachments = path.join(out, 'attachments');
for (const d of [removed, attachments]) fs.mkdirSync(d, { recursive: true });

// each result has a <name>.json next to it recording what produced it
function save(name, bytes, info) {
  fs.writeFileSync(path.join(out, name), bytes);
  fs.writeFileSync(path.join(out, name + '.json'), JSON.stringify(info));
  return name;
}

// on start, forget attached pictures that never became part of a result.
// Recent ones are left alone: the desktop app shares this folder and may be sending them right now.
function forgetUnsent() {
  const used = new Set([out, removed].flatMap((d) => fs.readdirSync(d).filter((f) => f.endsWith('.json')).flatMap((f) => {
    try { return JSON.parse(fs.readFileSync(path.join(d, f), 'utf8')).refs ?? []; } catch { return []; }
  })));
  for (const f of fs.readdirSync(attachments)) {
    const file = path.join(attachments, f);
    if (!used.has(f) && Date.now() - fs.statSync(file).mtimeMs > 3600e3) fs.rmSync(file);
  }
}
forgetUnsent();

function history() {
  return fs.readdirSync(out).filter((f) => IMAGE.test(f)).map((file) => {
    let info = {};
    try { info = JSON.parse(fs.readFileSync(path.join(out, file + '.json'), 'utf8')); } catch {} // older images have none
    return { ...info, file, at: fs.statSync(path.join(out, file)).mtimeMs };
  }).sort((a, b) => a.at - b.at);
}

// full path of a saved image, or null; removed ones still resolve so cards made from them keep working
function saved(name) {
  const base = path.basename(String(name || ''));
  if (!IMAGE.test(base)) return null;
  return [out, removed, attachments].map((d) => path.join(d, base)).find((f) => fs.existsSync(f)) ?? null;
}

// takes a card off the grid by moving its files to out/removed, so nothing is lost for good
function discard(name) {
  const base = path.basename(String(name || ''));
  if (!IMAGE.test(base) || !fs.existsSync(path.join(out, base))) return false;
  for (const f of [base, base + '.json']) {
    if (fs.existsSync(path.join(out, f))) fs.renameSync(path.join(out, f), path.join(removed, f));
  }
  return true;
}

// attached images are named by content, so attaching the same one twice stores it once
function upload(data) {
  const m = /^data:image\/(png|jpeg|webp);base64,([A-Za-z0-9+/=]+)$/.exec(String(data || ''));
  if (!m) return null;
  const bytes = Buffer.from(m[2], 'base64');
  const name = `pasted-${createHash('sha1').update(bytes).digest('hex').slice(0, 16)}.${m[1]}`;
  fs.writeFileSync(path.join(attachments, name), bytes); // rewriting also makes it recent again
  return name;
}

http.createServer(async (req, res) => {
  try {
    // Host check + JSON-only POSTs stop other websites from sending prompts through your ChatGPT
    if (req.headers.host !== HOST) return json(res, 403, { error: 'forbidden' });
    if (req.method === 'GET' && req.url === '/') {
      res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
      return res.end(fs.readFileSync(path.join(dir, 'ui', 'index.html')));
    }
    if (req.method === 'GET' && ['/tools.js', '/settings.js'].includes(req.url)) {
      res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8' });
      return res.end(fs.readFileSync(path.join(dir, 'ui', req.url.slice(1))));
    }
    if (req.method === 'GET' && req.url === '/api/history') return json(res, 200, history());
    if (req.method === 'GET' && req.url.startsWith('/out/')) {
      const f = saved(decodeURIComponent(req.url.slice(5)));
      if (!f) return json(res, 404, { error: 'not found' });
      res.writeHead(200, { 'content-type': `image/${path.extname(f).slice(1)}` });
      return res.end(fs.readFileSync(f));
    }
    if (req.method === 'POST' && ['/api/generate', '/api/upload', '/api/discard', '/api/cancel'].includes(req.url)) {
      if (!req.headers['content-type']?.startsWith('application/json')) return json(res, 415, { error: 'JSON only' });
      const p = JSON.parse(await readBody(req));
      if (req.url === '/api/cancel') {
        cancelled.add(String(p.job));
        return json(res, 200, {});
      }
      if (req.url === '/api/discard') return discard(p.file) ? json(res, 200, {}) : json(res, 404, { error: 'image not found' });
      if (req.url === '/api/upload') {
        const file = upload(p.data);
        return file ? json(res, 200, { file }) : json(res, 400, { error: 'Only PNG, JPEG or WebP images can be pasted.' });
      }
      if (!p.prompt || typeof p.prompt !== 'string') return json(res, 400, { error: 'prompt required' });
      const refs = p.refs ?? [];
      if (!Array.isArray(refs) || refs.length > MAX_REFS) return json(res, 400, { error: `up to ${MAX_REFS} images can be attached` });
      const sources = refs.map(saved);
      if (sources.includes(null) || (p.edit && !sources.length)) return json(res, 400, { error: 'source image not found' });
      // every job is a new chat with its images attached, so an older version is edited exactly as it was
      const lead = p.edit ? 'Edit this image: ' : sources.length ? 'Using the attached image as the reference for the product, create an image: ' : 'Create an image: ';
      const job = String(p.job);
      const { ext, bytes } = await makeImage(lead + p.prompt, sources, () => cancelled.has(job)).finally(() => cancelled.delete(job));
      const name = `${new Date().toISOString().replace(/[:.]/g, '-')}-${Math.random().toString(36).slice(2, 6)}.${ext}`;
      const info = { prompt: p.prompt, edit: !!p.edit, refs: sources.map((s) => path.basename(s)) };
      if (typeof p.label === 'string') info.label = p.label; // short card text for the editing tools
      return json(res, 200, { file: save(name, bytes, info), ...info });
    }
    json(res, 404, { error: 'not found' });
  } catch (e) { json(res, e.limit ? 429 : 500, { error: e.message, limit: e.limit }); }
}).listen(PORT, '127.0.0.1', () => console.log(`AdRush on http://127.0.0.1:${PORT}`));
