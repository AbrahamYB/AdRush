// Drives chatgpt.com in a separate, signed-in browser profile over the DevTools protocol.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { fileURLToPath } from 'node:url';

// the copy in ./browser if there is one, else the installed Chrome; each has its own profile and port
function pickBrowser() {
  const folder = path.join(path.dirname(fileURLToPath(import.meta.url)), 'browser');
  const bundled = fs.existsSync(folder) && fs.readdirSync(folder).map((d) => path.join(folder, d, 'chrome.exe')).find((f) => fs.existsSync(f));
  if (bundled) return { exe: bundled, profile: path.join(os.homedir(), 'ungoogled-chatgpt'), port: 9224 };
  const exe = [process.env.ProgramFiles, process.env['ProgramFiles(x86)'], process.env.LOCALAPPDATA]
    .filter(Boolean).map((d) => path.join(d, 'Google/Chrome/Application/chrome.exe')).find((f) => fs.existsSync(f));
  return { exe, profile: path.join(os.homedir(), 'chrome-debug'), port: 9222 };
}
const { exe, profile, port: PORT } = pickBrowser();
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// shortcut: selectors match the English ChatGPT page as of Nov 2026; fix them here when the site changes.
const BOX = 'form div.ProseMirror[contenteditable=true]';
const SEND = 'form button[type=submit][aria-label=Send]';
const STOP = 'form button[aria-label=Stop]';
const UPLOAD = 'input[type=file][aria-label="Attach photos"]';
const q = (s) => `document.querySelector(${JSON.stringify(s)})`;
const POPUPS = `[...document.querySelectorAll('[role=dialog],[role=alert]')].map((e) => e.innerText).join(' ').trim().slice(0, 300)`;
const GAP = 10000; // ms between two sends, to stay well clear of "too many requests"

export const oneLine = (s) => s.replace(/\s+/g, ' ').trim();
export const isLimit = (t) => /\b(reached|hit)\b.{0,60}\blimit\b|too many requests|(requests|images) too quickly|\brate limit/i.test(t);
const stopped = () => new Error('Stopped.');
const limitError = (t) => Object.assign(new Error(`ChatGPT limit: ${t}`), { limit: true });

// quiet = how many polls in a row the reply has not changed
export function verdict({ busy, image, text, popup = '' }, quiet) {
  if (isLimit(popup)) return 'limit';
  if (busy) return 'wait';
  if (image) return quiet >= 2 ? 'done' : 'wait';
  if (quiet >= 2 && isLimit(text)) return 'limit';
  return text && quiet >= 15 ? 'refused' : 'wait';
}

async function version() {
  try { return await (await fetch(`http://127.0.0.1:${PORT}/json/version`, { signal: AbortSignal.timeout(2000) })).json(); } catch { return null; }
}

function launch() {
  if (!exe) throw new Error('No browser was found. Put ungoogled-chromium in the browser folder, or install Google Chrome.');
  spawn(exe, [`--remote-debugging-port=${PORT}`, `--user-data-dir=${profile}`, '--start-minimized', '--no-first-run', '--no-default-browser-check',
    '--disable-background-timer-throttling', '--disable-backgrounding-occluded-windows', '--disable-renderer-backgrounding',
    'https://chatgpt.com/'], { detached: true, stdio: 'ignore' }).unref();
}

let browser = null; // shared by all jobs so Chrome is only launched once
export const connect = () => (browser ??= open().catch((e) => { browser = null; throw e; }));

async function open() {
  let v = await version();
  const launched = !v;
  if (launched) {
    launch();
    for (let i = 0; i < 40 && !v; i++) { await sleep(500); v = await version(); }
  }
  if (!v) throw new Error('Could not reach the browser. Close the ChatGPT browser window, then press Retry.');
  const ws = new WebSocket(v.webSocketDebuggerUrl);
  await new Promise((ok, no) => { ws.onopen = ok; ws.onerror = () => no(new Error('Could not connect to the browser.')); });
  let n = 0;
  const pending = new Map();
  ws.onmessage = (e) => {
    const m = JSON.parse(e.data), p = pending.get(m.id);
    if (!p) return;
    pending.delete(m.id);
    if (m.error) p.no(new Error(m.error.message)); else p.ok(m.result);
  };
  ws.onclose = () => {
    browser = null;
    for (const p of pending.values()) p.no(new Error('The browser was closed.'));
    pending.clear();
  };
  const cdp = (method, params = {}, sessionId) => new Promise((ok, no) => {
    if (ws.readyState !== WebSocket.OPEN) return no(new Error('The browser was closed.'));
    pending.set(++n, { ok, no });
    ws.send(JSON.stringify({ id: n, method, params, sessionId }));
  });
  if (launched) await minimize(cdp);
  return cdp;
}

// --start-minimized is ignored when the profile was last closed maximized. Only done at launch,
// so a window you open yourself (to sign in) stays open.
async function minimize(cdp) {
  for (let i = 0; i < 20; i++, await sleep(500)) {
    const page = (await cdp('Target.getTargets')).targetInfos.find((t) => t.type === 'page');
    if (!page) continue;
    await sleep(2000); // minimizing while the window is still opening gets undone
    const { windowId } = await cdp('Browser.getWindowForTarget', { targetId: page.targetId });
    return cdp('Browser.setWindowBounds', { windowId, bounds: { windowState: 'minimized' } });
  }
}

// ChatGPT shares the unsent message-box draft between tabs, so only one job types and sends at a time.
let turn = Promise.resolve();
function oneAtATime(fn) {
  const result = turn.then(fn);
  turn = result.catch(() => {});
  return result;
}

let lastSend = 0;

// Opens a new chat tab and sends one prompt, plus any images to attach.
async function sendPrompt(cdp, prompt, sources, stop) {
  await sleep(Math.max(0, lastSend + GAP - Date.now()));
  if (stop()) throw stopped();
  const { targetId } = await cdp('Target.createTarget', { url: 'https://chatgpt.com/', background: true });
  const { sessionId } = await cdp('Target.attachToTarget', { targetId, flatten: true });
  const s = (method, params) => cdp(method, params, sessionId);
  await s('Emulation.setFocusEmulationEnabled', { enabled: true });
  const js = async (expression) => (await s('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true })).result.value;
  const until = async (expression, ms, error) => {
    for (const end = Date.now() + ms; Date.now() < end; await sleep(500)) {
      if (await js(expression).catch(() => false)) return; // the page may still be navigating
    }
    const popup = await js(POPUPS).catch(() => '');
    throw isLimit(popup) ? limitError(popup) : new Error(error);
  };
  const text = oneLine(prompt);
  const boxText = `${q(BOX)}.innerText.replace(/\\s+/g, ' ').trim()`;

  await until(`!!${q(BOX)}`, 45000, 'ChatGPT did not show its chat box. Open the ChatGPT browser window from the taskbar and look for a sign-in or verification screen.');
  await sleep(1500); // let the page finish wiring up the box and restoring any draft
  if (await js(`[...document.querySelectorAll('button,a')].some((e) => /^log in$/i.test(e.textContent.trim()))`)) {
    throw new Error('Not signed in. Open the ChatGPT browser window from the taskbar, sign in to ChatGPT, then press Retry.');
  }
  await js(`${q(BOX)}.focus(); document.execCommand('selectAll'); document.execCommand('delete')`);
  // a leftover attachment would be sent along with this prompt
  if (await js(`!!${q('form img')}`)) throw new Error('The ChatGPT message box already has an attachment. Remove it in the ChatGPT browser window, then press Retry.');
  if (sources.length) {
    const { root } = await s('DOM.getDocument');
    const { nodeId } = await s('DOM.querySelector', { nodeId: root.nodeId, selector: UPLOAD });
    if (!nodeId) throw new Error('Could not find the photo upload on the ChatGPT page.');
    await s('DOM.setFileInputFiles', { nodeId, files: sources });
    await until(`document.querySelectorAll('form img').length >= ${sources.length}`, 30000, 'The images did not all attach.');
  }
  await js(`${q(BOX)}.focus()`);
  await s('Input.insertText', { text });
  // Send stays disabled while an attachment is still uploading
  await until(`((b) => !!b && !b.disabled && b.getAttribute('aria-disabled') !== 'true')(${q(SEND)})`, 60000, 'The Send button never became ready.');
  if (await js(boxText) !== text) throw new Error('The message box did not contain exactly your prompt, so nothing was sent. Press Retry.');
  if (stop()) { // last chance before anything is sent
    await cdp('Target.closeTarget', { targetId });
    throw stopped();
  }
  lastSend = Date.now();
  await js(`${q(SEND)}.click()`);
  await until(`!!${q(STOP)} && ${boxText} === ''`, 30000, 'ChatGPT did not accept the message.');
  return { targetId, js };
}

// Returns the generated image. The tab is closed on success and left open on failure so the reason can be seen.
export async function makeImage(prompt, sources = [], stop = () => false) {
  if (stop()) throw stopped();
  const cdp = await connect();
  const { targetId, js } = await oneAtATime(() => sendPrompt(cdp, prompt, sources, stop));

  let last = '', quiet = 0;
  // shortcut: the grid page's request gives up at 5 minutes including send time; switch to polled jobs if images get slower
  for (const end = Date.now() + 230000; Date.now() < end; await sleep(1500)) {
    if (stop()) {
      // press ChatGPT's own Stop button, then give it a moment before the tab goes
      await js(`[...document.querySelectorAll(${JSON.stringify(STOP)})].find((b) => b.getBoundingClientRect().width > 0)?.click()`);
      await sleep(1000);
      await cdp('Target.closeTarget', { targetId });
      throw stopped();
    }
    const state = await js(`(() => {
      const r = [...document.querySelectorAll('main [data-response-body]')].at(-1);
      const i = r && [...r.querySelectorAll('img[alt^="Generated image"]')].at(-1);
      // the new-chat page leaves a hidden message box behind whose Stop button never clears, so count visible ones only
      const stop = [...document.querySelectorAll(${JSON.stringify(STOP)})].some((b) => b.getBoundingClientRect().width > 0);
      return { busy: stop || !!(i && !i.complete), image: i && i.naturalWidth ? i.src : '', text: r ? r.innerText.trim().slice(0, 300) : '', popup: ${POPUPS} };
    })()`);
    const key = JSON.stringify(state);
    quiet = key === last ? quiet + 1 : 0;
    last = key;
    const v = verdict(state, quiet);
    if (v === 'limit') throw limitError(isLimit(state.popup) ? state.popup : state.text);
    if (v === 'refused') throw new Error(`ChatGPT replied without an image: ${state.text}`);
    if (v !== 'done') continue;
    const url = await js(`fetch(${JSON.stringify(state.image)}).then((r) => r.blob()).then((b) => new Promise((ok) => { const f = new FileReader(); f.onload = () => ok(f.result); f.readAsDataURL(b); }))`);
    const m = /^data:image\/(png|jpeg|webp);base64,(.+)$/.exec(url || '');
    if (!m) throw new Error('Could not download the finished image.');
    await cdp('Target.closeTarget', { targetId });
    return { ext: m[1], bytes: Buffer.from(m[2], 'base64') };
  }
  throw new Error('No image after about 4 minutes. Open the ChatGPT browser window from the taskbar to see why (for example an image limit).');
}
