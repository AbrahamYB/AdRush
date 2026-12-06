// Editing tools in the picture viewer. They do not use ChatGPT's own buttons: each tool writes an instruction
// (plus, when a spot matters, a marked copy of the picture) and sends it as a normal job.

const ICONS = {
  markup: 'M3 17c3-6 6-9 8-7s-3 8 0 8 4-5 6-5 1 4 4 3',
  comment: 'M4 8V6a2 2 0 0 1 2-2h2M11 4h2M16 4h2a2 2 0 0 1 2 2v2M4 11v2M4 16v2a2 2 0 0 0 2 2h2M12 12l9 3.5-4 1.5-1.5 4z',
  removebg: 'M4 4h16v16H4zM4 13l9-9M4 20L20 4M11 20l9-9',
  erase: 'M9.5 19.5l-5-5a2 2 0 0 1 0-2.8l7.2-7.2a2 2 0 0 1 2.8 0l5 5a2 2 0 0 1 0 2.8l-7.2 7.2a2 2 0 0 1-2.8 0zM8 8.2l7.8 7.8',
  resize: 'M4 5h16v14H4zM4 12h7v7',
  select: 'M5 4l14 7-6 2-2 6z',
  text: 'M6 6h12M12 6v13',
  rect: 'M5 6h14v12H5z',
  ellipse: 'M12 4a8 8 0 1 0 0 16 8 8 0 1 0 0-16',
  arrow: 'M5 19L19 5M10 5h9v9',
  undo: 'M9 6l-5 5 5 5M4 11h10a6 6 0 0 1 6 6',
  redo: 'M15 6l5 5-5 5M20 11H10a6 6 0 0 0-6 6',
  close: 'M6 6l12 12M18 6L6 18',
  send: 'M12 19V5M6 11l6-6 6 6',
};
ICONS.eraser = ICONS.erase; // the mark eraser inside Markup
// the Resize menu: name, ratio, and the little outline of that shape
const SIZES = [
  ['Square', '1:1', 'M8 6h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2z'],
  ['Portrait', '3:4', 'M9 5h6a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H9a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2z'],
  ['Story', '9:16', 'M10 4h4a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2h-4a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2z'],
  ['Landscape', '4:3', 'M7 7h10a2 2 0 0 1 2 2v6a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V9a2 2 0 0 1 2-2z'],
  ['Widescreen', '16:9', 'M6 8h12a2 2 0 0 1 2 2v4a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2v-4a2 2 0 0 1 2-2z'],
];
for (const [name, , outline] of SIZES) ICONS[name] = outline;
const layer = $('layer'), ink = layer.getContext('2d'), bar = $('tools');

let mode = null, tool = 'pen', color = '#e02424', brush = 50, ratio = '', note = '';
let marks = [], past = [], future = [];
let live = null, hover = null, popup = null, menu = null, sendButton = null, undoButton = null, redoButton = null;

// ---------- what gets sent ----------

// What each marking tool tells the AI about its markings. Settings > Instructions can replace any of these with the
// user's own words; an empty box means the wording here.
const TOOL_WORDS = {
  markup: 'The markings only show where and what to change, so none of them may appear in the result.',
  comment: 'Each numbered pin on the copy picks out a thing in the picture, not just the point it touches. A pin on part of a group, set or serving means all of it: every item in that container, tray or pile, including pieces that look different from the one under the pin. A pin on anything else means that whole object, person or area, with every matching piece grouped with it. Apply each change to all of it, unless the words ask for just one piece or something smaller.',
  erase: 'Remove everything under the see-through coloured highlight on the copy and fill that area with matching background. No highlight in the result. Change nothing else.',
};
const MAX_TOOL_WORDS = 1000;
const toolWords = (tool) => (prefs[`tool-${tool}`] || '').trim().slice(0, MAX_TOOL_WORDS) || TOOL_WORDS[tool];

// shortcut: the marked copy is guidance only, so ChatGPT can change a little more than the marked spot.
function instruction() {
  const texts = marks.filter((m) => m.type === 'text').map((m) => `"${m.text}"`);
  const pins = marks.filter((m) => m.type === 'pin');
  const percent = (value, of) => Math.round((value / of) * 100);
  if (mode === 'markup') {
    return [`${GUIDE}${toolWords('markup')}`,
      note || 'Do what the markings ask for.', texts.length ? `Notes written in the markings: ${texts.join(', ')}.` : '',
      'Change nothing else.'].filter(Boolean).join(' ');
  }
  if (mode === 'comment') {
    const list = pins.map((p, i) => `${i + 1}) ${p.text} (pin ${percent(p.at[0], layer.width)}% from the left, ${percent(p.at[1], layer.height)}% from the top).`);
    // a pin is one point, so say it stands for the whole thing under it, or only that point gets changed
    return `${GUIDE}${toolWords('comment')} Make these changes: ${list.join(' ')} No pins in the result. Keep the rest of the picture as it is.`;
  }
  if (mode === 'erase') return `${GUIDE}${toolWords('erase')}`;
  if (mode === 'removebg') return 'Remove the background completely so only the main subject remains, on a transparent background. Keep the subject exactly as it is.';
  return `Recreate this picture in a ${ratio} aspect ratio. Extend the scene naturally to fill the new shape. Do not stretch, squash or crop the subject.`;
}

function label() {
  const said = note || marks.filter((m) => m.text).map((m) => m.text).join(', ');
  if (mode === 'erase') return 'Erase';
  if (mode === 'removebg') return 'Remove background';
  if (mode === 'resize') return `Resize to ${ratio}`;
  return `${mode === 'markup' ? 'Markup' : 'Comment'}${said ? `: ${said}` : ''}`;
}

// the picture with the marks painted on it, as the AI will see them
async function markedCopy(file) {
  const picture = new Image();
  // the app reads the file as data so the canvas is allowed to export it
  picture.src = app ? await app.core.invoke('read_image', { file }) : url(file);
  await picture.decode();
  const canvas = el('canvas', { width: layer.width, height: layer.height }), g = canvas.getContext('2d');
  g.drawImage(picture, 0, 0, layer.width, layer.height);
  draw(false);
  g.globalAlpha = mode === 'erase' ? 0.6 : 1;
  g.drawImage(layer, 0, 0);
  draw();
  return canvas.toDataURL('image/jpeg', 0.92);
}

async function sendTool() {
  if (!ready()) return;
  const file = source.dataset.file, prompt = instruction(), name = label(), refs = [file];
  if (sendButton) sendButton.disabled = true;
  try {
    if (layer.classList.contains('on')) refs.push((await call('/api/upload', { data: await markedCopy(file) })).file);
  } catch (e) {
    $('status').textContent = e.message; if (sendButton) sendButton.disabled = false; return;
  }
  addJob(name, { prompt, refs, edit: true, label: name });
  shutViewer();
  scrollTo({ top: 0, behavior: 'smooth' });
}

function ready() {
  if (mode === 'markup') return marks.length > 0;
  if (mode === 'comment' || mode === 'erase') return marks.length > 0;
  return mode === 'removebg' || !!ratio;
}

// ---------- drawing ----------

function shape(m) {
  const p = new Path2D();
  if (m.points) {
    p.moveTo(...m.points[0]);
    for (const [x, y] of m.points) p.lineTo(x + 0.01, y); // the nudge makes a single click leave a dot
    return p;
  }
  const [x1, y1] = m.a, [x2, y2] = m.b;
  if (m.type === 'rect') p.rect(Math.min(x1, x2), Math.min(y1, y2), Math.abs(x2 - x1), Math.abs(y2 - y1));
  else if (m.type === 'ellipse') p.ellipse((x1 + x2) / 2, (y1 + y2) / 2, Math.abs(x2 - x1) / 2, Math.abs(y2 - y1) / 2, 0, 0, 2 * Math.PI);
  else {
    const angle = Math.atan2(y2 - y1, x2 - x1), head = m.size * 4;
    p.moveTo(x1, y1); p.lineTo(x2, y2);
    for (const side of [-0.5, 0.5]) { p.moveTo(x2, y2); p.lineTo(x2 - head * Math.cos(angle + side), y2 - head * Math.sin(angle + side)); }
  }
  return p;
}

const font = (size) => `600 ${size}px system-ui, sans-serif`;
function textBox(m) {
  ink.font = font(m.size * 6);
  return [m.at[0], m.at[1] - m.size * 3.6, ink.measureText(m.text).width, m.size * 7.2];
}
function bubble(text, x, y, size, fill) {
  ink.font = font(size); ink.textBaseline = 'middle'; ink.lineJoin = 'round';
  ink.lineWidth = size / 4; ink.strokeStyle = 'rgba(0,0,0,.75)'; ink.strokeText(text, x, y);
  ink.fillStyle = fill; ink.fillText(text, x, y);
}

// preview adds what only the person needs to see: the brush outline and the comment text beside each pin
function draw(preview = true) {
  ink.clearRect(0, 0, layer.width, layer.height);
  const accent = getComputedStyle(document.documentElement).getPropertyValue('--accent').trim();
  const unit = Math.max(4, layer.width / 200);
  let pin = 0;
  for (const m of live?.mark ? [...marks, live.mark] : marks) {
    if (m.type === 'text') bubble(m.text, m.at[0], m.at[1], m.size * 6, m.color);
    else if (m.type === 'pin') {
      ink.beginPath(); ink.arc(...m.at, unit * 4.55, 0, 2 * Math.PI);
      ink.fillStyle = accent; ink.fill(); ink.lineWidth = unit * 0.65; ink.strokeStyle = '#fff'; ink.stroke();
      ink.textAlign = 'center'; bubble(String(++pin), m.at[0], m.at[1], unit * 5.2, '#fff'); ink.textAlign = 'left';
      if (preview) bubble(m.text, m.at[0] + unit * 6.1, m.at[1], unit * 4, '#fff');
    } else {
      ink.lineCap = ink.lineJoin = 'round'; ink.lineWidth = m.size;
      ink.strokeStyle = m.type === 'brush' ? accent : m.color;
      ink.stroke(shape(m));
    }
  }
  if (preview) { drawBrush(); sync(); }
}

// for the brush tools a dot of the brush's own size is the cursor, in place of the crosshair
function drawBrush() {
  const px = layer.width / (layer.getBoundingClientRect().width || layer.width); // picture pixels per screen pixel
  const size = mode === 'erase' ? brush : tool === 'pen' ? Math.max(4, layer.width / 200) : tool === 'eraser' ? 24 * px : 0;
  layer.classList.toggle('brushing', size > 0);
  if (!size || !hover) return;
  ink.beginPath(); ink.arc(...hover, Math.max(size / 2, 3 * px), 0, 2 * Math.PI); // never too small to find
  ink.fillStyle = tool === 'pen' ? color : 'rgba(160,160,160,.75)'; ink.fill();
  if (tool) { ink.lineWidth = px; ink.strokeStyle = 'rgba(255,255,255,.9)'; ink.stroke(); } // Markup tools get a rim
}

// greys out the toolbar buttons that would do nothing right now
function sync() {
  if (sendButton) sendButton.disabled = !ready();
  if (undoButton) { undoButton.disabled = !past.length; redoButton.disabled = !future.length; }
}

// topmost mark under a point
function markAt([x, y]) {
  const reach = (24 * layer.width) / layer.getBoundingClientRect().width;
  return marks.findLastIndex((m) => {
    if (m.type === 'text') { const [bx, by, w, h] = textBox(m); return x >= bx && x <= bx + w && y >= by && y <= by + h; }
    if (m.type === 'pin') return Math.hypot(x - m.at[0], y - m.at[1]) <= reach;
    ink.lineWidth = Math.max(m.size, reach);
    return ink.isPointInStroke(shape(m), x, y);
  });
}
function shift(m, dx, dy) {
  const by = ([x, y]) => [x + dx, y + dy];
  if (m.points) return { ...m, points: m.points.map(by) };
  return m.at ? { ...m, at: by(m.at) } : { ...m, a: by(m.a), b: by(m.b) };
}

function commit(next) { past.push(marks); marks = next; future = []; draw(); }
function undo() { if (past.length) { future.push(marks); marks = past.pop(); draw(); } }
function redo() { if (future.length) { past.push(marks); marks = future.pop(); draw(); } }

// a small text field at the clicked spot, for comments and text marks
function ask(clientX, clientY, placeholder, done) {
  const input = el('input', { className: 'popup', placeholder });
  input.setAttribute('aria-label', placeholder);
  let finished = false;
  const finish = (keep) => {
    if (finished) return;
    finished = true;
    const text = input.value.trim();
    input.remove(); popup = null;
    if (keep && text) done(text);
  };
  input.onkeydown = (e) => {
    if (e.key !== 'Enter' && e.key !== 'Escape') return;
    e.preventDefault(); e.stopPropagation(); finish(e.key === 'Enter');
  };
  input.onblur = () => finish(true);
  Object.assign(input.style, { left: Math.min(clientX, innerWidth - 256) + 'px', top: Math.min(clientY, innerHeight - 56) + 'px' });
  popup = { finish };
  viewer.append(input);
  input.focus();
}

const pointOf = (e) => {
  const box = layer.getBoundingClientRect();
  return [((e.clientX - box.x) * layer.width) / box.width, ((e.clientY - box.y) * layer.height) / box.height];
};

layer.onpointerdown = (e) => {
  if (e.button !== 0) return;
  e.preventDefault(); // keeps focus where we put it
  if (popup) return popup.finish(true);
  const at = pointOf(e), size = Math.max(4, layer.width / 200);
  if (mode === 'comment') return ask(e.clientX, e.clientY, 'What should change here?', (text) => commit([...marks, { type: 'pin', at, text }]));
  if (tool === 'text') return ask(e.clientX, e.clientY, 'Type, then press Enter', (text) => commit([...marks, { type: 'text', at, text, size, color }]));
  layer.setPointerCapture(e.pointerId);
  if (tool === 'select') live = { from: at, index: markAt(at), before: marks };
  else if (tool === 'eraser') { live = { before: marks }; marks = marks.filter((_, i) => i !== markAt(at)); }
  else if (mode === 'erase') live = { mark: { type: 'brush', size: brush, points: [at] } };
  else if (tool === 'pen') live = { mark: { type: 'pen', size, color, points: [at] } };
  else live = { mark: { type: tool, size, color, a: at, b: at } };
  draw();
};
layer.onpointermove = (e) => {
  hover = pointOf(e);
  if (live?.mark?.points) live.mark.points.push(hover);
  else if (live?.mark) live.mark.b = hover;
  else if (live && tool === 'eraser') { const i = markAt(hover); if (i >= 0) marks = marks.filter((_, k) => k !== i); }
  else if (live && live.index >= 0) marks = live.before.map((m, i) => (i === live.index ? shift(m, hover[0] - live.from[0], hover[1] - live.from[1]) : m));
  draw();
};
layer.onpointerup = layer.onpointercancel = () => {
  if (!live) return;
  const { mark, before } = live;
  live = null;
  if (mark) {
    if (mark.points || Math.hypot(mark.b[0] - mark.a[0], mark.b[1] - mark.a[1]) > mark.size) return commit([...marks, mark]);
  } else if (marks !== before) { past.push(before); future = []; }
  draw();
};
layer.onpointerleave = () => { hover = null; draw(); };

// ---------- toolbar ----------

function icon(name) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 24 24'); svg.setAttribute('aria-hidden', 'true');
  const path = document.createElementNS(svg.namespaceURI, 'path');
  path.setAttribute('d', ICONS[name]); svg.append(path);
  return svg;
}
function button(name, title, onclick, { text = false, pressed } = {}) {
  const b = el('button', { className: 'tb', title, onclick }, ...(name ? [icon(name)] : []), ...(text ? [title] : []));
  b.setAttribute('aria-label', title);
  if (pressed !== undefined) b.setAttribute('aria-pressed', pressed);
  return b;
}
const divider = () => el('span', { className: 'divider' });

function renderBar() {
  undoButton = button('undo', 'Undo', undo); redoButton = button('redo', 'Redo', redo);
  const history = [undoButton, redoButton];
  const close = button('close', 'Close tool', () => setMode(null));
  sendButton = null;
  let items;
  if (!mode) {
    items = [
      button('markup', 'Markup', () => setMode('markup'), { text: true }),
      button('comment', 'Comment', () => setMode('comment'), { text: true }),
      button('removebg', 'Remove BG', () => { setMode('removebg'); sendTool(); }, { text: true }),
      button('erase', 'Erase', () => setMode('erase'), { text: true }),
      button('resize', 'Resize', (e) => toggleSizes(e.currentTarget), { text: true }),
    ];
    items.at(-1).setAttribute('aria-haspopup', 'menu');
  } else if (mode === 'markup') {
    const pick = (name, title) => button(name, title, () => { tool = name === 'markup' ? 'pen' : name; renderBar(); draw(); },
      { pressed: tool === (name === 'markup' ? 'pen' : name) });
    const swatch = el('input', { type: 'color', className: 'swatch', value: color, title: 'Mark colour', oninput: (e) => { color = e.target.value; } });
    swatch.setAttribute('aria-label', 'Mark colour');
    items = [pick('select', 'Move a mark'), pick('markup', 'Pen'), pick('text', 'Text'), pick('rect', 'Box'), pick('ellipse', 'Circle'), pick('arrow', 'Arrow'),
      swatch, pick('eraser', 'Erase marks'), divider(), ...history, divider(), close];
  } else if (mode === 'erase') {
    items = []; // laid out below, once the Send button exists
  } else if (mode === 'comment') {
    items = [el('span', { textContent: 'Click a spot to comment' }), divider(), ...history, divider(), close];
  } else {
    items = [el('span', { textContent: 'Removing background' }), close];
  }
  const extra = [];
  if (mode && mode !== 'removebg') {
    sendButton = mode === 'erase' ? button('', 'Send', sendTool, { text: true }) : button('send', 'Send', sendTool);
    sendButton.classList.add('go');
    if (mode === 'markup') {
      const input = el('input', { className: 'say', placeholder: 'Describe the change (optional)', value: note, oninput: (e) => { note = e.target.value.trim(); } });
      input.setAttribute('aria-label', 'Describe the change');
      input.onkeydown = (e) => { if (e.key === 'Enter') sendTool(); };
      extra.push(el('div', { className: 'sendline' }, input, sendButton));
    } else if (mode === 'erase') {
      items = [el('div', { className: 'head' }, el('strong', { textContent: 'Erase' }), divider(), ...history, divider(), sendButton, close),
        el('hr'), brushSize()];
    }
    else items.push(sendButton);
  }
  bar.classList.toggle('panel', mode === 'erase');
  bar.replaceChildren(...items, ...extra, el('span', { id: 'status', role: 'status' }));
  sync();
}

function brushSize() {
  const slider = el('input', { type: 'range', min: 5, max: 150, value: brush });
  slider.setAttribute('aria-label', 'Brush size');
  const value = el('output', { textContent: `${brush} px` });
  // --fill colours the track up to the thumb
  const fill = () => slider.style.setProperty('--fill', `${((brush - slider.min) / (slider.max - slider.min)) * 100}%`);
  slider.oninput = () => { brush = Number(slider.value); value.textContent = `${brush} px`; fill(); };
  fill();
  return el('div', { className: 'size' }, el('span', { textContent: 'Brush Size' }), slider, value);
}

// a menu that floats above the Resize button; picking a shape sends it straight away
function toggleSizes(opener) {
  if (menu) return closeSizes();
  menu = el('div', { id: 'sizes', role: 'menu' }, ...SIZES.map(([name, shape]) => {
    const item = el('button', { onclick: () => { mode = 'resize'; ratio = shape; sendTool(); } },
      icon(name), name, el('span', { textContent: shape }));
    item.setAttribute('role', 'menuitem');
    return item;
  }));
  menu.setAttribute('aria-label', 'Resize to');
  viewer.append(menu);
  const at = opener.getBoundingClientRect();
  Object.assign(menu.style, {
    left: Math.min(innerWidth - menu.offsetWidth - 8, Math.max(8, at.x + at.width / 2 - menu.offsetWidth / 2)) + 'px',
    bottom: innerHeight - at.y + 14 + 'px',
  });
  opener.setAttribute('aria-expanded', 'true');
  menu.firstChild.focus();
}
function closeSizes() {
  const closing = menu;
  menu = null;
  bar.querySelector('[aria-haspopup]')?.setAttribute('aria-expanded', 'false');
  if (!closing) return;
  closing.inert = true; // on its way out: no more clicks or focus
  // the opening animation played backwards
  const duration = matchMedia('(prefers-reduced-motion: reduce)').matches ? 0 : 180;
  closing.animate({ opacity: [1, 0], transform: ['none', 'translateY(6px)'] }, { duration, easing: 'ease-in', fill: 'forwards' });
  setTimeout(() => closing.remove(), duration); // a timer still fires if the window is not drawing frames
}
// a click elsewhere only closes the menu; on the dark backdrop it must not close the whole viewer too
viewer.addEventListener('click', (e) => {
  if (!menu || menu.contains(e.target) || e.target.closest('[aria-haspopup]')) return;
  closeSizes();
  if (e.target === viewer) e.stopImmediatePropagation();
}, true);
viewer.addEventListener('keydown', (e) => {
  if (!menu) return;
  if (e.key === 'Escape') { e.preventDefault(); closeSizes(); bar.querySelector('[aria-haspopup]').focus(); }
  const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
  if (step) { e.preventDefault(); const all = [...menu.children]; all.at((all.indexOf(document.activeElement) + step) % all.length).focus(); }
});

function setMode(next) {
  closeSizes();
  popup?.finish(false);
  mode = next; tool = next === 'markup' ? 'pen' : ''; ratio = ''; note = '';
  marks = []; past = []; future = []; live = null; hover = null;
  const drawing = ['markup', 'comment', 'erase'].includes(next);
  if (drawing) Object.assign(layer, { width: source.naturalWidth, height: source.naturalHeight });
  layer.classList.toggle('on', drawing);
  layer.classList.toggle('see-through', next === 'erase'); // overlapping strokes stay one even tone
  if (drawing) place(at);
  renderBar();
}

viewer.addEventListener('keydown', (e) => {
  if (!mode || e.target.tagName === 'INPUT' || !(e.ctrlKey || e.metaKey)) return;
  if (e.key === 'z') { e.preventDefault(); undo(); }
  if (e.key === 'y') { e.preventDefault(); redo(); }
});
