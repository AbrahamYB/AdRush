// Drives chatgpt.com in the app's built-in browser (see engine.rs) with DevTools commands.
use crate::engine::{self, Engine};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread::sleep,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const GAP: Duration = Duration::from_secs(10); // between two sends, to stay well clear of "too many requests"
const WAIT: Duration = Duration::from_secs(600);

// shortcut: selectors match the English ChatGPT page as of Nov 2026; fix them here when the site changes.
const BOX: &str = "document.querySelector('form div.ProseMirror[contenteditable=true]')";
const SEND: &str = "document.querySelector('form button[type=submit][aria-label=Send]')";
const STOP: &str = "document.querySelector('form button[aria-label=Stop]')";
const UPLOAD: &str = "input[type=file][aria-label=\"Attach photos\"]";
const POPUPS: &str = "[...document.querySelectorAll('[role=dialog],[role=alert]')].map((e) => e.innerText).join(' ').trim().slice(0, 300)";
// the new-chat page leaves a hidden message box behind whose Stop button never clears, so only visible ones count
const STATE: &str = r#"(() => {
  const last = [...document.querySelectorAll('main [data-response-body]')].at(-1);
  const r = last && !last.dataset.adrushOld ? last : null;
  const i = r && [...r.querySelectorAll('img[alt^="Generated image"]')].filter((i) => !window.__adrushOld?.has(i.src)).at(-1);
  const stop = [...document.querySelectorAll('form button[aria-label=Stop]')].some((b) => b.getBoundingClientRect().width > 0);
  return { busy: stop || !!(i && !i.complete), image: i && i.naturalWidth ? i.src : '', text: r ? r.innerText.trim().slice(0, 300) : '' };
})()"#;

// Nobody sees a job's page, so while it waits the page is not drawn and its animations end at once. Everything stays
// in place for the app to read, and animations still report that they finished. Never used on the visible window.
const QUIET: &str = r#"(() => {
  if (document.getElementById('adrush-quiet')) return;
  const style = document.createElement('style');
  style.id = 'adrush-quiet';
  style.textContent = 'body{opacity:0!important;transition:none!important}*,*::before,*::after{animation-duration:1ms!important;animation-delay:0s!important;animation-iteration-count:1!important;transition-duration:1ms!important;transition-delay:0s!important}';
  document.head.append(style);
})()"#;

// the newest reply for chat, with any picture in it, turned back into the Markdown it was drawn from so the app can
// show the same formatting
const ANSWER: &str = r#"(() => {
  const last = [...document.querySelectorAll('main [data-response-body]')].at(-1);
  const r = last && !last.dataset.adrushOld ? last : null;
  const i = r && [...r.querySelectorAll('img[alt^="Generated image"]')].filter((i) => !window.__adrushOld?.has(i.src)).at(-1);
  const stop = [...document.querySelectorAll('form button[aria-label=Stop]')].some((b) => b.getBoundingClientRect().width > 0);
  const inside = (node) => [...node.childNodes].map(md).join('');
  const around = (mark, text) => text.trim() ? text.replace(/^(\s*)([\s\S]*?)(\s*)$/, (all, a, words, b) => a + mark + words + mark + b) : text;
  const md = (node) => {
    if (node.nodeType === 3) return node.textContent.replace(/\s+/g, ' ');
    if (node.nodeType !== 1 || node.matches('button, svg, style, script, img, [aria-hidden=true]')) return '';
    const tag = node.localName;
    if (tag === 'pre') return `\n\n\`\`\`\n${(node.querySelector('code') ?? node).textContent.replace(/\n$/, '')}\n\`\`\`\n\n`;
    if (tag === 'ul' || tag === 'ol') {
      const items = [...node.children].filter((c) => c.localName === 'li').map((item, n) => {
        const mark = tag === 'ol' ? `${(node.start || 1) + n}. ` : '- ';
        return mark + inside(item).trim().replace(/\n\s*\n/g, '\n').replace(/\n/g, `\n${' '.repeat(mark.length)}`);
      });
      return `\n\n${items.join('\n')}\n\n`;
    }
    if (tag === 'table') {
      const rows = [...node.querySelectorAll('tr')].map((row) => `| ${[...row.children].map((c) => inside(c).trim().replace(/\n+/g, ' ').replace(/\|/g, '/')).join(' | ')} |`);
      if (rows.length) rows.splice(1, 0, `|${' --- |'.repeat(node.querySelector('tr').children.length)}`);
      return `\n\n${rows.join('\n')}\n\n`;
    }
    if (tag === 'code') return `\`${node.textContent}\``;
    if (tag === 'br') return '\n';
    if (tag === 'hr') return '\n\n---\n\n';
    const text = inside(node);
    if (/^h[1-6]$/.test(tag)) return `\n\n${'#'.repeat(Number(tag[1]))} ${text.trim()}\n\n`;
    if (tag === 'strong' || tag === 'b') return around('**', text);
    if (tag === 'em' || tag === 'i') return around('*', text);
    if (tag === 'del' || tag === 's') return around('~~', text);
    if (tag === 'a') return /^https?:/.test(node.href) && text.trim() ? `[${text.trim()}](${node.href})` : text;
    if (tag === 'blockquote') return `\n\n${text.trim().replace(/^/gm, '> ')}\n\n`;
    return /^(p|div|section|article|figure|header|footer)$/.test(tag) ? `\n\n${text}\n\n` : text;
  };
  const text = r ? md(r).replace(/[ \t]+\n/g, '\n').replace(/\n{3,}/g, '\n\n').trim() : '';
  return { busy: stop || !!(i && !i.complete), image: i && i.naturalWidth ? i.src : '', text };
})()"#;
const REPLY: Duration = Duration::from_secs(300); // longest wait for a chat reply, which may turn out to be a picture

// run just before Send: everything already in the chat belongs to earlier jobs
const MARK: &str = r#"(() => {
  window.__adrushOld = new Set([...document.querySelectorAll('main img[alt^="Generated image"]')].map((i) => i.src));
  document.querySelectorAll('main [data-response-body]').forEach((r) => { r.dataset.adrushOld = '1'; });
})()"#;
const REPLIES: &str = "document.querySelectorAll('main [data-response-body]').length";
const HOME: &str = "https://chatgpt.com/";
// archiving goes through the chat's own menu; only an item reading exactly "Archive" is ever pressed, never Delete
const OPEN_MENU: &str = r#"(() => {
  const button = [...document.querySelectorAll('button[aria-label="Chat actions"]')]
    .find((b) => !b.closest('nav, aside') && b.getBoundingClientRect().width > 0);
  if (!button) return false;
  for (const type of ['pointerdown', 'pointerup']) button.dispatchEvent(new PointerEvent(type, { bubbles: true, button: 0, pointerType: 'mouse' }));
  if (button.getAttribute('aria-expanded') !== 'true') button.click();
  return true;
})()"#;
const PRESS_ARCHIVE: &str = r#"(() => {
  const item = [...document.querySelectorAll('[role=menuitem]')].find((e) => /^archive( chat)?$/i.test(e.textContent.trim()));
  item?.click();
  return !!item;
})()"#;
// named in the error if the menu has changed, so it can be fixed
const MENU_SEEN: &str = "[...document.querySelectorAll('[role=menuitem], main button[aria-label], header button[aria-label]')].map((e) => e.getAttribute('aria-label') || e.textContent.trim()).filter(Boolean).slice(0, 14).join(', ')";

const CLICK_STOP: &str = "[...document.querySelectorAll('form button[aria-label=Stop]')].find((b) => b.getBoundingClientRect().width > 0)?.click()";

#[derive(Serialize, Debug)]
pub struct JobError {
    pub error: String,
    pub limit: bool,
}
impl From<String> for JobError {
    fn from(error: String) -> Self {
        JobError { error, limit: false }
    }
}
impl From<&str> for JobError {
    fn from(error: &str) -> Self {
        error.to_string().into()
    }
}
fn stopped() -> JobError {
    "Stopped.".into()
}
fn limit_error(text: &str) -> JobError {
    JobError { error: format!("ChatGPT limit: {text}"), limit: true }
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_limit(text: &str) -> bool {
    let pattern = r"(?i)\b(reached|hit)\b.{0,60}\blimit\b|too many requests|(requests|images) too quickly|\brate limit";
    Regex::new(pattern).expect("valid pattern").is_match(text)
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Wait,
    Done,
    Limit,
    Refused,
}

/// quiet = how many polls in a row the reply has not changed
fn verdict(busy: bool, image: &str, text: &str, popup: &str, quiet: u32) -> Verdict {
    if is_limit(popup) {
        Verdict::Limit
    } else if busy {
        Verdict::Wait
    } else if !image.is_empty() {
        if quiet >= 2 { Verdict::Done } else { Verdict::Wait }
    } else if quiet >= 2 && is_limit(text) {
        Verdict::Limit
    } else if !text.is_empty() && quiet >= 15 {
        Verdict::Refused
    } else {
        Verdict::Wait
    }
}

/// Ends the built-in browser; also used when the app quits.
pub fn close() {
    engine::stop();
    drop_kept(); // after the stop, so closing them does not wait for anything
}

/// Opens the one visible browser window, for signing in to ChatGPT or seeing what it shows.
pub fn show() -> Result<(), JobError> {
    engine::get()?.request(json!({ "do": "show" }))?;
    Ok(())
}

/// True if the built-in browser holds a ChatGPT sign-in. It only reads the browser's own cookies from a blank page,
/// so nothing is asked of ChatGPT.
// shortcut: goes by the name of ChatGPT's session cookie; a sign-in that expired on their side still counts until a job.
pub fn signed_in() -> Result<bool, JobError> {
    let mut tab = open_tab("about:blank")?;
    tab.until("document.readyState === 'complete'", 10, "The browser did not open a page.")?;
    Ok(has_session(&tab.call("Network.getCookies", json!({ "urls": [HOME] }))?))
}

fn has_session(reply: &Value) -> bool {
    reply["cookies"].as_array().into_iter().flatten().any(|cookie| {
        // a long one is split into parts ending .0, .1
        cookie["name"].as_str().is_some_and(|name| name.starts_with("__Secure-next-auth.session-token"))
            && cookie["value"].as_str().is_some_and(|value| !value.is_empty())
    })
}

/// Closes the browser once the user is back on Codex, unless an image or a flush is still using it.
/// True if no browser is left running.
pub fn close_idle() -> bool {
    // holding the lock keeps a new job from starting on a browser that is on its way out
    let busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    if busy.contains(&true) {
        return false;
    }
    close();
    true
}

/// One hidden window in the browser. It closes itself when it is dropped, for example when a job fails.
struct Tab {
    engine: Arc<Engine>,
    id: String,
}

impl Drop for Tab {
    fn drop(&mut self) {
        let _ = self.engine.request(json!({ "do": "close", "tab": self.id })); // a leftover window goes with the browser
    }
}

impl Tab {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, JobError> {
        Ok(self.engine.request(json!({ "do": "cdp", "tab": self.id, "method": method, "params": params }))?)
    }

    fn js(&mut self, expression: &str) -> Result<Value, JobError> {
        let mut r = self.call("Runtime.evaluate", json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }))?;
        Ok(r["result"]["value"].take())
    }

    fn popup(&mut self) -> String {
        self.js(POPUPS).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
    }

    /// "frozen" stops the page's scripts while the browser sleeps; "active" starts them again.
    fn lifecycle(&mut self, state: &str) -> Result<(), JobError> {
        self.call("Emulation.setFocusEmulationEnabled", json!({ "enabled": state == "active" }))?;
        self.call("Page.setWebLifecycleState", json!({ "state": state }))?;
        Ok(())
    }

    /// Archives the chat open in this tab. A chat that no longer exists counts as done.
    fn archive(&mut self, link: &str) -> Result<(), JobError> {
        self.until(&format!("!!{BOX}"), 45, "ChatGPT did not show the chat. Press Open ChatGPT and check that you are signed in.")?;
        if !chat_loaded(self, link) {
            let here = self.js("location.href")?.as_str().and_then(chat_link);
            return if here.as_deref() == Some(link) { Err("The chat did not finish loading.".into()) } else { Ok(()) };
        }
        let pressed = self.until(OPEN_MENU, 10, "The chat's menu button was not found.").and_then(|_| self.until(PRESS_ARCHIVE, 10, "Archive was not in the chat's menu."));
        if let Err(e) = pressed {
            let seen = self.js(MENU_SEEN).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
            return Err(format!("{} Buttons seen: {seen}", e.error).into());
        }
        // ChatGPT leaves an archived chat, which is the sign it worked
        let left = format!("!location.href.startsWith({})", json!(link));
        self.until(&left, 15, "ChatGPT did not confirm the archive.")
    }

    fn until(&mut self, expression: &str, seconds: u64, error: &str) -> Result<(), JobError> {
        let end = Instant::now() + Duration::from_secs(seconds);
        while Instant::now() < end {
            // errors are ignored because the page may still be navigating
            if self.js(expression).is_ok_and(|v| v == Value::Bool(true)) {
                return Ok(());
            }
            sleep(Duration::from_millis(500));
        }
        let popup = self.popup();
        Err(if is_limit(&popup) { limit_error(&popup) } else { error.into() })
    }
}

// The account gets two chats, one per slot, each in a tab that stays open. Slot 1 (index 0) is for talking and slot 2
// for images; an image borrows slot 1 only while slot 2 is busy. A message always waits for slot 1.
// When a new 24-hour cycle begins (00:00 UTC) a slot's chat is archived and it starts a new one; Flush does that on demand.
static BUSY: Mutex<[bool; 2]> = Mutex::new([false; 2]);
static CHATS: Mutex<()> = Mutex::new(()); // one writer of the saved links at a time
const DAY: u64 = 24 * 60 * 60;
// shortcut: a tab gone stale after hours fails once and Resend opens a fresh one; reload it first if that happens often.
static KEPT: Mutex<[Option<Tab>; 2]> = Mutex::new([None, None]);
const IDLE: Duration = Duration::from_secs(60); // this long with no job and the browser sleeps
static RELEASES: AtomicU64 = AtomicU64::new(0); // tells a waiting sleep that another job has come and gone

fn take_kept(slot: usize) -> Option<Tab> {
    KEPT.lock().unwrap_or_else(|e| e.into_inner())[slot].take()
}

fn keep(slot: usize, tab: Tab) {
    let old = KEPT.lock().unwrap_or_else(|e| e.into_inner())[slot].replace(tab);
    drop(old); // closed outside the lock
}

fn drop_kept() {
    let tabs = std::mem::take(&mut *KEPT.lock().unwrap_or_else(|e| e.into_inner()));
    drop(tabs);
}

/// Puts an idle browser to sleep: the kept pages stop running and, on Windows, the memory is taken back until it is used.
fn rest() {
    // holding the lock keeps a job from starting halfway through
    let busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    if busy.contains(&true) {
        return;
    }
    let Some(engine) = engine::current() else { return };
    for tab in KEPT.lock().unwrap_or_else(|e| e.into_inner()).iter_mut().flatten() {
        let _ = tab.lifecycle("frozen"); // a tab that will not freeze just uses more memory
    }
    let _ = engine.request(json!({ "do": "sleep" }));
}

const NAP: Duration = Duration::from_secs(20); // between two trims while jobs wait
static LAST_TRIM: Mutex<Option<Instant>> = Mutex::new(None);

/// While a job only waits for ChatGPT, hands the browser's memory back to Windows now and then. The page keeps running
/// and pulls back what it uses.
fn trim_while_waiting(engine: &Engine) {
    let mut last = LAST_TRIM.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|at| at.elapsed() < NAP) {
        return; // the other job did it a moment ago
    }
    *last = Some(Instant::now());
    let _ = engine.request(json!({ "do": "sleep" })); // if it fails the job just uses more memory
}

/// Wakes a kept tab and takes it where this job needs it. None if it no longer answers; it is then closed.
fn reuse(mut tab: Tab, address: &str) -> Option<Tab> {
    tab.lifecycle("active").ok()?;
    let here = tab.js("location.href").ok()?;
    let here = here.as_str()?;
    if here != address && chat_link(here).as_deref() != Some(address) {
        tab.call("Page.navigate", json!({ "url": address })).ok()?;
        sleep(Duration::from_secs(2));
    }
    Some(tab)
}

const TALKING: &[usize] = &[0]; // the slots a chat message may use
const DRAWING: &[usize] = &[1, 0]; // the slots an image may use, best first

fn free_slot(busy: &mut [bool; 2], wanted: &[usize]) -> Option<usize> {
    let slot = wanted.iter().copied().find(|&slot| !busy[slot])?;
    busy[slot] = true;
    Some(slot)
}

struct Slot(usize);

impl Slot {
    fn free() -> Option<Slot> {
        Slot::free_of(&[0, 1])
    }

    fn free_of(wanted: &[usize]) -> Option<Slot> {
        free_slot(&mut BUSY.lock().unwrap_or_else(|e| e.into_inner()), wanted).map(Slot)
    }

    fn take(wanted: &[usize], stop: &dyn Fn() -> bool) -> Result<Slot, JobError> {
        loop {
            if stop() {
                return Err(stopped());
            }
            if let Some(slot) = Slot::free_of(wanted) {
                return Ok(slot);
            }
            sleep(Duration::from_millis(300));
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        BUSY.lock().unwrap_or_else(|e| e.into_inner())[self.0] = false;
        let release = RELEASES.fetch_add(1, Ordering::SeqCst) + 1;
        std::thread::spawn(move || {
            sleep(IDLE);
            if RELEASES.load(Ordering::SeqCst) == release {
                rest();
            }
        });
    }
}

/// The address of a saved conversation, without any extras; None for every other page.
fn chat_link(address: &str) -> Option<String> {
    let address = address.split(['?', '#']).next()?;
    let id = address.strip_prefix(HOME)?.rsplit_once("c/")?.1;
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).then(|| address.to_string())
}

fn chats_file() -> Option<PathBuf> {
    let folder = crate::data_dir();
    std::fs::create_dir_all(&folder).ok()?;
    Some(folder.join("chats.json"))
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Chat {
    link: String,
    since: u64, // UTC seconds; when the chat was started, or when archiving it was last tried
    /// Some once the app's conversation has been in this chat: the one it holds, empty if it can no longer be built on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    talk: Option<String>,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Which 24-hour cycle a moment falls in. Counted in UTC, so it never shifts with time zones or daylight saving.
pub fn cycle(seconds: u64) -> u64 {
    seconds / DAY
}

fn read_chats(file: &Path) -> [Option<Chat>; 2] {
    let saved: [Option<Chat>; 2] = std::fs::read_to_string(file).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    saved.map(|chat| chat.filter(|c| chat_link(&c.link).as_ref() == Some(&c.link)))
}

fn set_chat(file: &Path, slot: usize, chat: Option<Chat>) {
    let _writer = CHATS.lock().unwrap_or_else(|e| e.into_inner());
    let mut chats = read_chats(file);
    chats[slot] = chat;
    let _ = std::fs::write(file, json!(chats).to_string()); // if lost, the next job just starts a new chat
}

/// Archives, using `archive`, the chats of these held slots that belong to an earlier cycle, or all of them for a flush.
/// A chat that cannot be archived is kept until the next cycle, or dropped at once in a flush.
/// Returns how many were archived and why any others were not.
fn tidy(file: &Path, slots: &[Slot], flush: bool, archive: &dyn Fn(&str) -> Result<(), JobError>) -> (usize, Vec<String>) {
    let (mut done, mut problems) = (0, Vec::new());
    for slot in slots {
        let Some(chat) = read_chats(file)[slot.0].clone() else { continue };
        if !flush && cycle(chat.since) == cycle(now()) {
            continue;
        }
        match archive(&chat.link) {
            Ok(()) => {
                done += 1;
                set_chat(file, slot.0, None);
            }
            Err(e) => {
                problems.push(e.error);
                set_chat(file, slot.0, (!flush).then(|| Chat { since: now(), ..chat }));
            }
        }
    }
    (done, problems)
}

/// The Flush button: archives both slot chats so the next images start fresh.
pub fn flush() -> Result<String, JobError> {
    let slots: Vec<Slot> = std::iter::from_fn(Slot::free).collect();
    if slots.len() < 2 {
        return Err("Images are still running. Wait for them or press Stop, then flush.".into());
    }
    let file = chats_file().ok_or("No user folder.")?;
    drop_kept(); // fresh tabs as well as fresh chats
    let (done, problems) = tidy(&file, &slots, true, &archive);
    Ok(match problems.first() {
        Some(why) => format!("Slots cleared and {done} chat(s) archived, but {} stayed in your ChatGPT list: {why}", problems.len()),
        None if done == 0 => "The slots were already empty.".to_string(),
        None => format!("Slots cleared and {done} chat(s) archived."),
    })
}

fn archive(link: &str) -> Result<(), JobError> {
    open_tab(link)?.archive(link)
}

/// An old picture from a reused chat is byte for byte one that was already saved.
fn already_saved(folder: &Path, bytes: &[u8]) -> bool {
    [folder.to_path_buf(), folder.join("removed")].iter().flat_map(std::fs::read_dir).flatten().flatten().any(|entry| {
        entry.metadata().is_ok_and(|m| m.len() == bytes.len() as u64) && std::fs::read(entry.path()).is_ok_and(|old| old == bytes)
    })
}

// ChatGPT shares the unsent message-box draft between tabs, so only one job types and sends at a time.
static LAST_SEND: Mutex<Option<Instant>> = Mutex::new(None);

/// Opens a hidden window on the address.
fn open_tab(address: &str) -> Result<Tab, JobError> {
    let engine = engine::get()?;
    let opened = engine.request(json!({ "do": "open", "url": address }))?;
    let id = opened["tab"].as_str().ok_or("The browser did not open a page.")?.to_string();
    let mut tab = Tab { engine, id };
    tab.call("Emulation.setFocusEmulationEnabled", json!({ "enabled": true }))?;
    Ok(tab)
}

/// True once the saved chat is on screen with its earlier replies loaded. False if it is gone or does not load.
fn chat_loaded(tab: &mut Tab, link: &str) -> bool {
    let (mut last, mut quiet) = (0, 0);
    for _ in 0..40 {
        sleep(Duration::from_millis(500));
        let here = tab.js("location.href").ok().and_then(|v| v.as_str().and_then(chat_link));
        let replies = tab.js(REPLIES).ok().and_then(|v| v.as_u64()).unwrap_or(0);
        quiet = if replies > 0 && replies == last && here.as_deref() == Some(link) { quiet + 1 } else { 0 };
        last = replies;
        if quiet >= 4 {
            return true;
        }
    }
    false
}

/// Brings up the slot's chat (or a new one) in its tab and sends one prompt, plus any images to attach. `follow` is what
/// to send instead when that saved chat is on screen and already holds the conversation.
fn send_prompt(prompt: &str, sources: &[PathBuf], follow: Option<(&str, &[PathBuf])>, stop: &dyn Fn() -> bool, saved: Option<String>, kept: Option<Tab>) -> Result<Tab, JobError> {
    let mut last = LAST_SEND.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(sent) = *last {
        sleep(GAP.saturating_sub(sent.elapsed()));
    }

    if stop() {
        return Err(stopped());
    }

    let address = saved.as_deref().unwrap_or(HOME);
    let mut tab = match kept.and_then(|tab| reuse(tab, address)) {
        Some(tab) => tab,
        None => open_tab(address)?,
    };

    let box_text = format!("{BOX}.innerText.replace(/\\s+/g, ' ').trim()");

    let no_box = "ChatGPT did not show its chat box. Press Open ChatGPT and look for a sign-in or verification screen, then Resend.";
    tab.until(&format!("!!{BOX}"), 45, no_box)?;
    sleep(Duration::from_millis(1500)); // let the page finish wiring up the box and restoring any draft
    if tab.js("[...document.querySelectorAll('button,a')].some((e) => /^log in$/i.test(e.textContent.trim()))")? == Value::Bool(true) {
        return Err("Not signed in. Press Open ChatGPT, sign in, then press Resend.".into());
    }
    let (mut text, mut sources) = (one_line(prompt), sources);
    if let Some(link) = saved.as_deref() {
        if chat_loaded(&mut tab, link) {
            match follow {
                Some((message, attached)) => (text, sources) = (one_line(message), attached),
                None => text = format!("This is a new task, separate from everything earlier in this chat. {text}"),
            }
        } else {
            tab.call("Page.navigate", json!({ "url": HOME }))?; // the chat was deleted or will not load
            sleep(Duration::from_secs(2));
            tab.until(&format!("!!{BOX}"), 45, no_box)?;
            sleep(Duration::from_millis(1500));
        }
    }
    tab.js(&format!("{BOX}.focus(); document.execCommand('selectAll'); document.execCommand('delete')"))?;
    // a leftover attachment would be sent along with this prompt
    if tab.js("!!document.querySelector('form img')")? == Value::Bool(true) {
        return Err("The ChatGPT message box already has an attachment. Press Open ChatGPT, remove it, then Resend.".into());
    }
    if !sources.is_empty() {
        let root = tab.call("DOM.getDocument", json!({}))?;
        let node = tab.call("DOM.querySelector", json!({ "nodeId": root["root"]["nodeId"], "selector": UPLOAD }))?;
        if node["nodeId"].as_u64().unwrap_or(0) == 0 {
            return Err("Could not find the photo upload on the ChatGPT page.".into());
        }
        let files: Vec<String> = sources.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        tab.call("DOM.setFileInputFiles", json!({ "nodeId": node["nodeId"], "files": files }))?;
        let all = format!("document.querySelectorAll('form img').length >= {}", sources.len());
        tab.until(&all, 30, "The images did not all attach.")?;
    }
    tab.js(&format!("{BOX}.focus()"))?;
    tab.call("Input.insertText", json!({ "text": text }))?;
    // Send stays disabled while an attachment is still uploading
    let ready = format!("((b) => !!b && !b.disabled && b.getAttribute('aria-disabled') !== 'true')({SEND})");
    tab.until(&ready, 60, "The Send button never became ready.")?;
    if tab.js(&box_text)?.as_str() != Some(text.as_str()) {
        return Err("The message box did not contain exactly your prompt, so nothing was sent. Press Resend.".into());
    }
    if stop() {
        return Err(stopped()); // last chance before anything is sent
    }
    *last = Some(Instant::now());
    tab.js(MARK)?;
    tab.js(&format!("{SEND}.click()"))?;
    tab.until(&format!("!!{STOP} && {box_text} === ''"), 30, "ChatGPT did not accept the message.")?;
    Ok(tab)
}

/// Records what a slot's chat now holds of the conversation, and that no other slot's chat holds any of it.
fn set_talk(file: &Path, slot: usize, key: &str) {
    let _writer = CHATS.lock().unwrap_or_else(|e| e.into_inner());
    let mut chats = read_chats(file);
    for (n, chat) in chats.iter_mut().enumerate() {
        if let Some(chat) = chat {
            chat.talk = (n == slot).then(|| key.to_string());
        }
    }
    let _ = std::fs::write(file, json!(chats).to_string()); // if lost, the next message just sends everything again
}

/// Takes a slot, waiting for one if needed, and returns it with the file of saved chats and this slot's chat.
fn claim(wanted: &[usize], stop: &dyn Fn() -> bool) -> Result<(Slot, PathBuf, Option<Chat>), JobError> {
    let file = chats_file().ok_or("No user folder.")?;
    let slot = Slot::take(wanted, stop)?; // held until the job ends, one way or another
    // a new cycle: archive this slot's chat, and the other one's if it is idle
    let mut held = vec![slot];
    held.extend(Slot::free());
    tidy(&file, &held, false, &archive);
    held.truncate(1);
    let slot = held.pop().expect("own slot");
    let saved = read_chats(&file)[slot.0].clone();
    // whatever is sent next, this chat no longer ends where it did until a reply says so
    if let Some(mut chat) = saved.clone().filter(|c| c.talk.is_some()) {
        chat.talk = Some(String::new());
        set_chat(&file, slot.0, Some(chat));
    }
    Ok((slot, file, saved))
}

/// Saves the address of the slot's chat. False until the page has one: a new chat gets it a moment after the first message.
fn remember(tab: &mut Tab, file: &Path, slot: usize) -> Result<bool, JobError> {
    let Some(link) = tab.js("location.href")?.as_str().and_then(chat_link) else { return Ok(false) };
    let old = read_chats(file)[slot].clone().filter(|c| c.link == link);
    let (since, talk) = old.map_or_else(|| (now(), None), |c| (c.since, c.talk));
    set_chat(file, slot, Some(Chat { link, since, talk }));
    Ok(true)
}

/// One chat message, in the two forms an engine may need.
pub struct Talk {
    /// Names the conversation on screen: a chat that already holds it needs only the new message.
    pub key: String,
    pub message: String,
    pub attached: Vec<PathBuf>, // pictures new with this message
    /// Everything, for a chat that is new to this conversation: the instructions, what was said, and the message.
    pub full: String,
    pub pictures: Vec<PathBuf>,
}

pub enum Reply {
    Text(String),
    Picture(String, Vec<u8>), // extension and bytes
}

/// Reads a finished picture out of the page.
fn download(tab: &mut Tab, image: &str) -> Result<(String, Vec<u8>), JobError> {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let url = tab.js(&format!(
        "fetch({}).then((r) => r.blob()).then((b) => new Promise((ok) => {{ const f = new FileReader(); f.onload = () => ok(f.result); f.readAsDataURL(b); }}))",
        json!(image)
    ))?;
    let failed = || JobError::from("Could not download the finished image.");
    let (ext, data) = url.as_str().and_then(|u| u.strip_prefix("data:image/")).and_then(|u| u.split_once(";base64,")).ok_or_else(failed)?;
    if !["png", "jpeg", "webp"].contains(&ext) {
        return Err(failed());
    }
    Ok((ext.to_string(), STANDARD.decode(data).map_err(|_| failed())?))
}

/// Sends a message and returns ChatGPT's reply: text, or the picture if it drew one there and then. It always goes to slot 1.
pub fn chat(talk: &Talk, stop: &dyn Fn() -> bool) -> Result<Reply, JobError> {
    let (slot, file, saved) = claim(TALKING, stop)?;
    let holds = !talk.key.is_empty() && saved.as_ref().and_then(|c| c.talk.as_deref()) == Some(talk.key.as_str());
    let follow = holds.then_some((talk.message.as_str(), talk.attached.as_slice()));
    let mut tab = send_prompt(&talk.full, &talk.pictures, follow, stop, saved.map(|c| c.link), take_kept(slot.0))?;
    let (mut linked, mut last, mut quiet) = (false, String::new(), 0);
    let end = Instant::now() + REPLY;
    while Instant::now() < end {
        if !linked {
            linked = remember(&mut tab, &file, slot.0)?;
        }
        if stop() {
            tab.js(CLICK_STOP)?;
            sleep(Duration::from_millis(1000));
            return Err(stopped());
        }
        let state = tab.js(ANSWER)?;
        let popup = tab.popup();
        if is_limit(&popup) {
            return Err(limit_error(&popup));
        }
        let text = state["text"].as_str().unwrap_or("");
        let image = state["image"].as_str().unwrap_or("");
        // a reply being typed can pause, so it has to stay unchanged for a few looks
        let key = format!("{image}{text}");
        quiet = if key == last { quiet + 1 } else { 0 };
        last = key;
        if state["busy"] == false && !last.is_empty() && quiet >= 3 {
            let reply = if image.is_empty() {
                Reply::Text(text.to_string())
            } else {
                let (ext, bytes) = download(&mut tab, image)?;
                Reply::Picture(ext, bytes)
            };
            set_talk(&file, slot.0, &talk.key);
            keep(slot.0, tab);
            return Ok(reply);
        }
        let _ = tab.js(QUIET);
        trim_while_waiting(&tab.engine);
        sleep(Duration::from_millis(500)); // often, so a finished reply shows within about a second and a half
    }
    Err("No reply after 3 minutes. Press Open ChatGPT to see why.".into())
}

/// Returns the generated image as (extension, bytes).
pub fn make_image(prompt: &str, sources: &[PathBuf], stop: &dyn Fn() -> bool) -> Result<(String, Vec<u8>), JobError> {
    let (slot, file, saved) = claim(DRAWING, stop)?; // the slot is held until the picture is in, or the job ends some other way
    let mut tab = send_prompt(prompt, sources, None, stop, saved.map(|c| c.link), take_kept(slot.0))?;
    let (folder, mut linked) = (crate::out_dir(), false);
    let (mut last, mut quiet) = (String::new(), 0);
    let end = Instant::now() + WAIT;
    while Instant::now() < end {
        if !linked {
            linked = remember(&mut tab, &file, slot.0)?;
        }
        if stop() {
            // press ChatGPT's own Stop button, then give it a moment before the tab goes
            tab.js(CLICK_STOP)?;
            sleep(Duration::from_millis(1000));
            return Err(stopped());
        }
        let state = tab.js(STATE)?;
        let popup = tab.popup();
        let key = format!("{state}{popup}");
        quiet = if key == last { quiet + 1 } else { 0 };
        last = key;
        let image = state["image"].as_str().unwrap_or("");
        let text = state["text"].as_str().unwrap_or("");
        // a missing state means the page is mid-navigation, which counts as busy
        match verdict(state["busy"].as_bool().unwrap_or(true), image, text, &popup, quiet) {
            Verdict::Wait => {
                let _ = tab.js(QUIET); // if it fails the page is just drawn as usual
                trim_while_waiting(&tab.engine);
                sleep(Duration::from_millis(1500));
            }
            Verdict::Limit => return Err(limit_error(if is_limit(&popup) { &popup } else { text })),
            Verdict::Refused => return Err(format!("ChatGPT replied without an image: {text}").into()),
            Verdict::Done => {
                let (ext, bytes) = download(&mut tab, image)?;
                if already_saved(&folder, &bytes) {
                    sleep(Duration::from_millis(1500));
                    continue; // an earlier picture drawn again; wait for the new one
                }
                keep(slot.0, tab); // only a tab that worked is used again
                return Ok((ext, bytes));
            }
        }
    }
    Err("No image after 10 minutes. Press Open ChatGPT to see why (for example an image limit).".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    // starts the real built-in browser, so it only runs on request: cargo test --release -- --ignored
    // it opens a blank page and sends nothing to ChatGPT
    #[test]
    #[ignore]
    fn built_in_browser_runs_hidden_and_closes() {
        let mut tab = open_tab("about:blank").unwrap();
        // a new window may still be swapping in its first page; the app waits the same way
        tab.until("1 + 1 === 2", 10, "no page").unwrap();
        sleep(Duration::from_millis(500));
        assert_eq!(tab.js("1 + 1").unwrap(), json!(2));
        tab.call("Input.insertText", json!({ "text": "x" })).unwrap();
        assert!(tab.call("No.suchMethod", json!({})).is_err());
        assert!(open_tab("https://example.com/").is_err(), "other sites are refused");
        signed_in().expect("the cookies can be read");
        trim_while_waiting(&tab.engine);
        assert_eq!(tab.js("2 + 2").unwrap(), json!(4), "a trimmed page keeps working");
        tab.js(QUIET).unwrap();
        tab.js(QUIET).unwrap();
        let quiet = "getComputedStyle(document.body).opacity + document.querySelectorAll('#adrush-quiet').length";
        assert_eq!(tab.js(quiet).unwrap(), json!("01"), "not drawn, and added only once");
        // a kept tab sleeps with the browser and wakes where it was left
        keep(0, tab);
        rest();
        let mut tab = reuse(take_kept(0).expect("kept"), "about:blank").expect("wakes");
        assert_eq!(tab.js("new Promise((ok) => setTimeout(() => ok(3), 50))").unwrap(), json!(3));
        keep(0, tab);
        let held = Slot::free().unwrap();
        assert!(!close_idle(), "a browser in use stays open");
        assert!(engine::current().is_some());
        drop(held);
        assert!(close_idle(), "an idle browser closes");
        assert!(engine::current().is_none());
        assert!(take_kept(0).is_none(), "its tabs go with it");
    }

    #[test]
    fn knows_a_signed_in_browser() {
        let with = |name: &str, value: &str| has_session(&json!({ "cookies": [{ "name": "other", "value": "x" }, { "name": name, "value": value }] }));
        assert!(with("__Secure-next-auth.session-token", "a"));
        assert!(with("__Secure-next-auth.session-token.0", "a"));
        assert!(!with("__Secure-next-auth.session-token", ""));
        assert!(!with("__Secure-next-auth.callback-url", "a"));
        assert!(!has_session(&json!({})));
    }

    #[test]
    fn talking_stays_in_slot_one_and_images_take_slot_two_first() {
        let mut busy = [false; 2];
        assert_eq!(free_slot(&mut busy, DRAWING), Some(1), "the first image");
        assert_eq!(free_slot(&mut busy, DRAWING), Some(0), "a second one borrows the talking slot");
        assert_eq!((free_slot(&mut busy, DRAWING), free_slot(&mut busy, TALKING)), (None, None));
        busy[1] = false;
        assert_eq!(free_slot(&mut busy, TALKING), None, "a message waits for slot 1 and never takes slot 2");
        busy = [false, true];
        assert_eq!(free_slot(&mut busy, TALKING), Some(0));
        assert_eq!(free_slot(&mut [false; 2], TALKING), Some(0));
    }

    #[test]
    fn only_one_chat_holds_the_conversation() {
        let file = std::env::temp_dir().join(format!("adrush-talk-{}.json", std::process::id()));
        std::fs::write(&file, format!(r#"[{{"link":"{HOME}c/old","since":7}},{{"link":"{HOME}c/new","since":7,"talk":"a"}}]"#)).unwrap();
        assert_eq!(read_chats(&file)[0].as_ref().unwrap().talk, None, "a file from before still reads");
        set_talk(&file, 0, "b");
        let now = read_chats(&file);
        assert_eq!((now[0].as_ref().unwrap().talk.as_deref(), now[1].as_ref().unwrap().talk.as_deref()), (Some("b"), None));
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn remembers_only_chat_links() {
        let link = "https://chatgpt.com/c/ab12-cd";
        assert_eq!(chat_link(&format!("{link}?model=x#y")).as_deref(), Some(link));
        for bad in ["https://chatgpt.com/", "https://chatgpt.com/c/", "https://evil.test/c/ab", "https://chatgpt.com/c/a/../b"] {
            assert_eq!(chat_link(bad), None, "{bad}");
        }
        let file = std::env::temp_dir().join(format!("adrush-chats-{}.json", std::process::id()));
        let chat = Chat { link: link.to_string(), since: 7, talk: None };
        set_chat(&file, 1, Some(chat.clone()));
        assert_eq!(read_chats(&file), [None, Some(chat)]);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn archives_old_chats_only_and_survives_failures() {
        let file = std::env::temp_dir().join(format!("adrush-tidy-{}.json", std::process::id()));
        let chat = |id: &str, since| Chat { link: format!("{HOME}c/{id}"), since, talk: None };
        let slots = [Slot(0), Slot(1)];
        let works = |_: &str| Ok(());
        let fails = |_: &str| Err(JobError::from("menu changed"));
        let reset = || {
            set_chat(&file, 0, Some(chat("old", now() - DAY)));
            set_chat(&file, 1, Some(chat("new", now())));
        };
        reset();
        assert_eq!((cycle(DAY - 1), cycle(DAY)), (0, 1), "a cycle ends at midnight UTC");
        assert_eq!(tidy(&file, &slots, false, &works), (1, vec![]));
        assert!(read_chats(&file)[0].is_none() && read_chats(&file)[1].is_some());
        reset(); // a daily failure keeps the chat until the next cycle
        assert_eq!(tidy(&file, &slots, false, &fails).1.len(), 1);
        assert!(read_chats(&file)[0].as_ref().is_some_and(|c| cycle(c.since) == cycle(now())));
        reset(); // flushing empties the slots even if archiving fails
        assert_eq!(tidy(&file, &slots, true, &fails).1.len(), 2);
        assert_eq!(read_chats(&file), [None, None]);
        std::mem::forget(slots); // these stand-ins never took a real slot
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn spots_a_picture_saved_before() {
        let folder = std::env::temp_dir().join(format!("adrush-old-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("removed")).unwrap();
        std::fs::write(folder.join("removed").join("a.png"), b"old").unwrap();
        assert!(already_saved(&folder, b"old"));
        assert!(!already_saved(&folder, b"new"));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn keeps_every_letter() {
        assert_eq!(one_line("  glass  vases,\nsass "), "glass vases, sass");
    }

    #[test]
    fn reads_reply_state() {
        assert_eq!(verdict(true, "x", "", "", 99), Verdict::Wait);
        assert_eq!(verdict(false, "x", "", "", 1), Verdict::Wait);
        assert_eq!(verdict(false, "x", "Edit", "", 2), Verdict::Done);
        assert_eq!(verdict(false, "", "I cannot", "", 14), Verdict::Wait);
        assert_eq!(verdict(false, "", "I cannot", "", 15), Verdict::Refused);
        assert_eq!(verdict(false, "", "", "", 99), Verdict::Wait);
        assert_eq!(verdict(false, "", "You've hit the image generation limit", "", 2), Verdict::Limit);
        assert_eq!(verdict(true, "", "", "Too many requests", 0), Verdict::Limit);
        assert!(!is_limit("I cannot create that image."));
    }
}
