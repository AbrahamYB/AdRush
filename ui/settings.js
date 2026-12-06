// The Settings window (desktop app only): accounts, the OpenAI API key, and standing instructions.
// It shares the page's globals; what it saves is read back by setupFor() in index.html.
if (app) {
  const panel = $('settings'), search = $('set-search');
  const pages = [...panel.querySelectorAll('section')];
  const tabs = [...panel.querySelectorAll('nav button')];
  const said = (e) => e.error || String(e);
  let current = 'account', openedBrowser = false;

  // makes a change inside the window, which then glides from the height it had to the height it needs now
  let growing;
  function morph(change) {
    const from = panel.getBoundingClientRect().height; // part way through a glide, that is where the next one starts
    growing?.cancel();
    panel.classList.remove('growing');
    change();
    const to = panel.getBoundingClientRect().height;
    if (!panel.open || calm.matches || Math.abs(to - from) < 1) return;
    panel.classList.add('growing');
    growing = panel.animate([{ height: `${from}px` }, { height: `${to}px` }], { duration: 350, easing: 'cubic-bezier(.25,.8,.25,1)' });
    growing.onfinish = () => panel.classList.remove('growing');
  }

  function reveal(name) {
    current = name;
    for (const page of pages) {
      const arriving = page.hidden && page.dataset.page === name;
      page.hidden = page.dataset.page !== name;
      if (arriving && panel.open && !calm.matches) {
        page.animate([{ opacity: 0, transform: 'translateY(8px)' }, { opacity: 1, transform: 'none' }], { duration: 250, delay: 70, easing: 'ease-out', fill: 'backwards' });
      }
    }
    for (const tab of tabs) {
      if (tab.dataset.page === name) tab.setAttribute('aria-current', 'page');
      else tab.removeAttribute('aria-current');
    }
  }
  const open = (name) => morph(() => reveal(name));
  for (const tab of tabs) tab.onclick = () => open(tab.dataset.page);

  // keeps the rows that mention the words, and the pages that have any such row
  search.oninput = () => morph(() => {
    const words = search.value.trim().toLowerCase();
    const has = (text) => text.toLowerCase().includes(words);
    const found = pages.filter((page) => {
      const whole = has(page.querySelector('h3').textContent);
      let any = false;
      for (const item of page.querySelectorAll('.item')) { item.hidden = !whole && !has(item.textContent); any ||= !item.hidden; }
      tabs.find((tab) => tab.dataset.page === page.dataset.page).hidden = !any;
      return any;
    }).map((page) => page.dataset.page);
    $('set-none').hidden = found.length > 0;
    reveal(found.includes(current) || !found.length ? current : found[0]);
    if (!found.length) for (const page of pages) page.hidden = true;
  });

  // a button that changes something hard to undo asks first: one press arms it, the next does it
  function armed(button, question) {
    if (button.dataset.armed) { delete button.dataset.armed; return true; }
    button.dataset.armed = button.textContent;
    button.textContent = question;
    button.onblur = () => { if (button.dataset.armed) { button.textContent = button.dataset.armed; delete button.dataset.armed; } };
    return false;
  }

  // ---------- account ----------

  let account = null, reading = 0;
  async function readCodex(problem = '') {
    const text = $('codex-who'), button = $('codex-act'), mine = ++reading;
    button.disabled = true; delete button.dataset.armed;
    if (signingIn) { text.textContent = 'Finish signing in in your web browser…'; button.textContent = 'Sign in'; return; }
    text.textContent = 'Checking…';
    let found = null;
    try { found = await app.core.invoke('codex_status'); }
    catch (e) { problem ||= said(e); }
    if (mine !== reading) return; // a newer check is on its way
    account = found;
    const plan = account?.plan ? `${account.plan[0].toUpperCase()}${account.plan.slice(1).replaceAll('_', ' ')} plan` : 'ChatGPT plan';
    text.textContent = problem || (account ? `Signed in as ${account.email || 'your ChatGPT account'}, ${plan}.` : 'Not signed in.');
    button.textContent = account ? 'Sign out' : 'Sign in';
    button.disabled = false;
  }
  codexChanged = readCodex;

  $('codex-act').onclick = async () => {
    const button = $('codex-act');
    if (!account) {
      const waiting = signInCodex();
      readCodex();
      await waiting;
      return;
    }
    if (!armed(button, 'Confirm sign out')) return;
    button.disabled = true;
    let problem = '';
    try { await app.core.invoke('codex_logout'); }
    catch (e) { problem = said(e); }
    await readCodex(problem);
    checkCodex();
  };

  $('browser-open').onclick = async () => {
    const button = $('browser-open');
    button.disabled = true; $('browser-note').textContent = 'Opening…';
    try { await app.core.invoke('browser_show'); openedBrowser = true; $('browser-note').textContent = ''; }
    catch (e) { $('browser-note').textContent = said(e); }
    button.disabled = false;
  };

  // ---------- API ----------

  const showKey = (ending, note = '') => morph(() => {
    $('key-state').textContent = note || (ending ? `Saved, ends in ${ending}.` : 'Not saved. Kept in your system keyring once you do.');
    $('key-form').hidden = !!ending;
    $('key-test').hidden = $('key-remove').hidden = !ending;
    delete $('key-remove').dataset.armed; $('key-remove').textContent = 'Remove';
    offerApi(ending);
  });
  async function readKey() {
    try { showKey(await app.core.invoke('api_key_status')); }
    catch (e) { $('key-state').textContent = said(e); }
  }
  $('key-form').onsubmit = async (e) => {
    e.preventDefault();
    const key = $('key').value;
    if (!key.trim()) return $('key').focus();
    try {
      const ending = await app.core.invoke('api_key_save', { key });
      $('key').value = '';
      showKey(ending, `Saved, ends in ${ending}. Pick API by the prompt bar to use it.`);
    } catch (err) { $('key-state').textContent = said(err); }
  };
  $('key-remove').onclick = async () => {
    if (!armed($('key-remove'), 'Confirm remove')) return;
    try { await app.core.invoke('api_key_remove'); showKey(null); }
    catch (e) { $('key-state').textContent = said(e); }
  };
  $('key-test').onclick = async () => {
    $('key-test').disabled = true; $('key-state').textContent = 'Asking OpenAI (free)…';
    try { await app.core.invoke('api_key_check'); $('key-state').textContent = 'The key works.'; }
    catch (e) { $('key-state').textContent = said(e); }
    $('key-test').disabled = false;
  };

  for (const select of panel.querySelectorAll('select[data-pref]')) {
    select.value = prefs[select.dataset.pref] || select.options[0].value;
    if (!select.value) select.selectedIndex = 0; // a saved model that is no longer offered
    select.onchange = () => savePref(select.dataset.pref, select.value);
  }
  const quality = [...$('quality').children];
  const showQuality = () => { for (const b of quality) b.setAttribute('aria-pressed', String(b.value === (prefs.quality || 'auto'))); };
  for (const b of quality) b.onclick = () => { savePref('quality', b.value); showQuality(); };
  showQuality();

  // ---------- instructions: saved as they are typed ----------

  for (const box of panel.querySelectorAll('textarea[data-pref]')) {
    box.value = prefs[box.dataset.pref] || '';
    if (box.dataset.tool) box.placeholder = TOOL_WORDS[box.dataset.tool]; // the wording used while the box is empty
    box.oninput = () => savePref(box.dataset.pref, box.value);
  }

  // ---------- the window ----------

  // the glass bends what is behind the rim; redrawn once the window stops changing size
  let due;
  new ResizeObserver(() => {
    panel.classList.add('moving');
    clearTimeout(due);
    due = setTimeout(() => { drawLens(panel, $('setmap'), 28); panel.classList.remove('moving'); }, 150);
  }).observe(panel, { box: 'border-box' });

  $('gear').hidden = false;
  $('gear').onclick = () => {
    search.value = ''; search.oninput();
    open('account');
    panel.showModal();
    $('browser-note').textContent = '';
    readCodex();
    readKey();
  };
  $('set-close').onclick = () => panel.close();
  panel.onclick = (e) => { if (e.target === panel) panel.close(); }; // a click outside it
  panel.onclose = () => {
    $('key').value = ''; // a typed key does not linger in the page
    if (openedBrowser) { openedBrowser = false; closeUnusedBrowser(); }
    if (engine === 'browser') checkBrowser(); // the sign-in may have changed meanwhile
  };
}
