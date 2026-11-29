// Makes images with OpenAI's Codex helper ("codex app-server") on the ChatGPT plan, with no browser.
// Each job starts the helper, talks to it over stdin/stdout, and ends it again. Every image is a conversation of its
// own that is not kept; the chat is one kept conversation, resumed until it is flushed or the day turns.
use crate::chrome::{cycle, now, JobError, Talk};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        mpsc::{channel, Receiver, RecvTimeoutError},
        Mutex, TryLockError,
    },
    time::{Duration, Instant},
};

const ANSWER: Duration = Duration::from_secs(60);
const SIGN_IN: Duration = Duration::from_secs(300);
const JOB: Duration = Duration::from_secs(600);
const REPLY: Duration = Duration::from_secs(180);

// Codex is a coding agent. Everything that lets it act on the PC or reach other services is switched off.
const OFF: &[&str] = &[
    "shell_tool", "unified_exec", "shell_snapshot", "view_image", "apps", "plugins", "remote_plugin", "hooks",
    "browser_use", "browser_use_external", "browser_use_full_cdp_access", "computer_use", "in_app_browser", "in_app_local_automation",
    "skill_search", "skill_mcp_dependency_install", "tool_suggest", "goals",
];
const RULES: &str = "You are an image generator. For every message, use the image generation tool exactly once to make or edit \
    the picture as asked, using the attached pictures as its input. Never run commands, change files, browse, or ask \
    questions. If you cannot make the image, say why in one sentence.";
pub const CHAT_RULES: &str = "You chat with the user of an image app. Reply with text only. Never run commands, change files, browse, \
    or make images.";

/// The helper kept in AdRush's codex folder.
// shortcut: Windows file name only; add Mac and Linux names when porting.
fn exe() -> PathBuf {
    crate::root().join("codex").join("codex.exe")
}

/// The app's own Codex folder (sign-in and made pictures), apart from any Codex the user already uses.
// shortcut: made pictures also stay in here; clear generated_images if it grows too large.
fn home() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("image-grid").join("codex-home")
}

struct Session {
    child: Child,
    input: Option<ChildStdin>, // taken away only to test that the helper then quits
    output: Receiver<Value>,
    early: VecDeque<Value>, // notifications that arrived while waiting for an answer
    next: u64,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Session {
    fn start(home: &Path, also_off: &[&str]) -> Result<Session, JobError> {
        Session::start_with(home, also_off, &[])
    }

    /// `config` holds extra "name=value" settings; only the offline tests use it.
    fn start_with(home: &Path, also_off: &[&str], config: &[String]) -> Result<Session, JobError> {
        let exe = exe();
        if !exe.is_file() {
            return Err(format!("Codex was not found. Expected it at {}.", exe.display()).into());
        }
        // image requests go through this second program; without it a job would spend limit and still fail
        let helper = exe.with_file_name("codex-code-mode-host.exe");
        if !helper.is_file() {
            return Err(format!("Codex's image helper is missing. Expected it at {}.", helper.display()).into());
        }
        let work = home.join("work");
        std::fs::create_dir_all(&work).map_err(|e| JobError::from(format!("Could not make the Codex folder: {e}")))?;
        let mut command = Command::new(exe);
        command.arg("app-server").args(["-c", "web_search=\"disabled\""]);
        for setting in config {
            command.args(["-c", setting]);
        }
        if !config.is_empty() {
            // an offline test: a dead proxy for everything but this PC, so nothing can leave it
            for name in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
                command.env(name, "http://127.0.0.1:9");
            }
            command.env("NO_PROXY", "127.0.0.1");
        }
        for feature in OFF.iter().chain(also_off) {
            command.args(["--disable", feature]);
        }
        // without these an API key on the PC could be used and billed instead of the plan
        command.env("CODEX_HOME", home).env_remove("OPENAI_API_KEY").env_remove("CODEX_API_KEY");
        command.current_dir(&work).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000); // no console window
        let mut child = command.spawn().map_err(|e| JobError::from(format!("Could not start Codex: {e}")))?;
        let input = child.stdin.take();
        let stdout = child.stdout.take().expect("piped");
        let (sender, output) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(message) = serde_json::from_str::<Value>(&line) {
                    if sender.send(message).is_err() {
                        break;
                    }
                }
            }
        });
        let mut session = Session { child, input, output, early: VecDeque::new(), next: 0 };
        session.call("initialize", json!({ "clientInfo": { "name": "image-grid", "title": "AdRush", "version": env!("CARGO_PKG_VERSION") } }))?;
        session.send(json!({ "method": "initialized" }))?;
        Ok(session)
    }

    fn send(&mut self, message: Value) -> Result<(), JobError> {
        let gone = || JobError::from("Codex stopped unexpectedly.");
        let input = self.input.as_mut().ok_or_else(gone)?;
        writeln!(input, "{message}").and_then(|_| input.flush()).map_err(|_| gone())
    }

    /// The next message from Codex, if one arrives in time. Any request for permission is refused.
    fn receive(&mut self, wait: Duration) -> Result<Option<Value>, JobError> {
        match self.output.recv_timeout(wait) {
            Ok(message) if !message["id"].is_null() && message["method"].is_string() => {
                self.send(json!({ "id": message["id"], "error": { "code": -32601, "message": "Not allowed." } }))?;
                Ok(None)
            }
            Ok(message) => Ok(Some(message)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err("Codex stopped unexpectedly.".into()),
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, JobError> {
        self.next += 1;
        let id = self.next;
        self.send(json!({ "id": id, "method": method, "params": params }))?;
        let end = Instant::now() + ANSWER;
        while Instant::now() < end {
            let Some(mut message) = self.receive(Duration::from_millis(200))? else { continue };
            if message["id"] != json!(id) {
                self.early.push_back(message);
            } else if message["error"].is_null() {
                return Ok(message["result"].take());
            } else {
                return Err(problem(&message["error"]));
            }
        }
        Err("Codex did not answer.".into())
    }

    fn event(&mut self, wait: Duration) -> Result<Option<Value>, JobError> {
        match self.early.pop_front() {
            Some(message) => Ok(Some(message)),
            None => self.receive(wait),
        }
    }

    /// Signed in with ChatGPT. An API key does not count, since that is billed separately.
    fn signed_in(&mut self) -> Result<bool, JobError> {
        Ok(self.call("account/read", json!({ "refreshToken": false }))?["account"]["type"] == "chatgpt")
    }
}

fn problem(error: &Value) -> JobError {
    let kind = error["codexErrorInfo"].as_str().unwrap_or("");
    let limit = ["usageLimitExceeded", "rateLimitExceeded"].contains(&kind);
    let message = error["message"].as_str().unwrap_or("unknown problem");
    JobError { error: format!("Codex{}: {message}", if limit { " limit" } else { "" }), limit }
}

/// What one message from Codex means for the job: nothing yet, the finished picture, or why there is none.
fn outcome(message: &Value, said: &mut String) -> Option<Result<PathBuf, JobError>> {
    let params = &message["params"];
    let item = &params["item"];
    match message["method"].as_str()? {
        "item/started" => ["commandExecution", "fileChange", "mcpToolCall", "dynamicToolCall", "webSearch", "collabAgentToolCall", "subAgentActivity"]
            .contains(&item["type"].as_str().unwrap_or(""))
            .then(|| Err("Codex tried to do something other than make an image, so the job was stopped.".into())),
        "item/completed" if item["type"] == "agentMessage" => {
            *said = item["text"].as_str().unwrap_or("").chars().take(300).collect();
            None
        }
        "item/completed" if item["type"] == "imageGeneration" => {
            if item["failure"]["type"] == "usageLimitExceeded" {
                return Some(Err(JobError { error: "Codex limit: your image allowance is used up for now.".into(), limit: true }));
            }
            item["savedPath"].as_str().map(|path| Ok(PathBuf::from(path)))
        }
        "error" if params["willRetry"] == false => Some(Err(problem(&params["error"]))),
        "turn/completed" => Some(Err(if params["turn"]["status"] == "failed" {
            problem(&params["turn"]["error"])
        } else if said.is_empty() {
            "Codex finished without an image.".into()
        } else {
            format!("Codex replied without an image: {said}").into()
        })),
        _ => None,
    }
}

pub fn image_kind(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG") {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("webp")
    } else {
        None
    }
}

/// The ChatGPT account the helper is signed in to (email and plan), or null.
pub fn account() -> Result<Value, JobError> {
    let mut reply = Session::start(&home(), &[])?.call("account/read", json!({ "refreshToken": false }))?;
    let account = reply["account"].take();
    Ok(if account["type"] == "chatgpt" { json!({ "email": account["email"], "plan": account["planType"] }) } else { Value::Null })
}

/// Forgets the app's own Codex sign-in; any other Codex on the PC stays signed in.
pub fn sign_out() -> Result<(), JobError> {
    Session::start(&home(), &[])?.call("account/logout", Value::Null).map(|_| ())
}

/// Opens OpenAI's sign-in page in the normal browser and waits until the user finishes there.
pub fn sign_in() -> Result<(), JobError> {
    let mut codex = Session::start(&home(), &[])?;
    let reply = codex.call("account/login/start", json!({ "type": "chatgpt" }))?;
    let url = reply["authUrl"].as_str().unwrap_or("");
    if !["https://auth.openai.com/", "https://chatgpt.com/"].iter().any(|start| url.starts_with(start)) {
        return Err("Codex gave an unexpected sign-in address, so it was not opened.".into());
    }
    open_page(url)?;
    let end = Instant::now() + SIGN_IN;
    while Instant::now() < end {
        let Some(message) = codex.event(Duration::from_millis(500))? else { continue };
        if message["method"] == "account/login/completed" {
            return match message["params"]["success"].as_bool() {
                Some(true) => Ok(()),
                _ => Err(format!("Sign-in failed: {}", message["params"]["error"].as_str().unwrap_or("unknown problem")).into()),
            };
        }
    }
    Err("Sign-in was not finished within 5 minutes. Press Sign in to try again.".into())
}

fn open_page(url: &str) -> Result<(), JobError> {
    // these take the address as one argument, so no shell reads the "&" in it
    let (program, args): (&str, &[&str]) = if cfg!(windows) {
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else if cfg!(target_os = "macos") {
        ("open", &[])
    } else {
        ("xdg-open", &[])
    };
    Command::new(program).args(args).arg(url).spawn().map(|_| ()).map_err(|e| JobError::from(format!("Could not open the sign-in page: {e}")))
}

/// Stops here if the user pressed Stop; otherwise a running helper that is signed in.
fn ready(open: &dyn Fn() -> Result<Session, JobError>, stop: &dyn Fn() -> bool) -> Result<Session, JobError> {
    if stop() {
        return Err("Stopped.".into());
    }
    let mut codex = open()?;
    if !codex.signed_in()? {
        return Err("Codex is not signed in. Press Sign in at the bottom, then Resend.".into());
    }
    Ok(codex)
}

/// What every conversation is held to, whether new or resumed: nothing on this PC can be changed or run.
fn terms(home: &Path, rules: &str) -> Value {
    json!({ "cwd": home.join("work"), "sandbox": "read-only", "approvalPolicy": "never", "developerInstructions": rules })
}

/// Opens a conversation. One that is not `kept` leaves nothing behind.
fn new_thread(codex: &mut Session, home: &Path, rules: &str, kept: bool) -> Result<String, JobError> {
    let mut params = terms(home, rules);
    params["ephemeral"] = json!(!kept);
    let thread = codex.call("thread/start", params)?;
    thread["thread"]["id"].as_str().map(String::from).ok_or_else(|| JobError::from("Codex did not open a conversation."))
}

/// Sends the prompt with its pictures. Returns the helper with the ids of the conversation and of the turn now running.
fn begin(mut codex: Session, thread: &str, prompt: &str, sources: &[PathBuf], stop: &dyn Fn() -> bool) -> Result<(Session, Value, Value), JobError> {
    let mut input = vec![json!({ "type": "text", "text": prompt })];
    input.extend(sources.iter().map(|path| json!({ "type": "localImage", "path": path })));
    if stop() {
        return Err("Stopped.".into());
    }
    // low effort: the model only has to call the image tool or answer, which spends less of the plan's limit
    let mut turn = codex.call("turn/start", json!({ "threadId": thread, "input": input, "effort": "low" }))?;
    Ok((codex, json!(thread), turn["turn"]["id"].take()))
}

/// Reads the helper's messages until `read` has a result, the user presses Stop, or time runs out.
fn finish<T>(
    (mut codex, thread, turn): (Session, Value, Value),
    limit: Duration,
    stop: &dyn Fn() -> bool,
    mut read: impl FnMut(&Value) -> Option<Result<T, JobError>>,
) -> Result<T, JobError> {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if stop() {
            let _ = codex.call("turn/interrupt", json!({ "threadId": thread, "turnId": turn }));
            return Err("Stopped.".into());
        }
        let Some(message) = codex.event(Duration::from_millis(500))? else { continue };
        if let Some(result) = read(&message) {
            return result;
        }
    }
    Err(format!("Codex gave no result within {} minutes.", limit.as_secs() / 60).into())
}

pub fn make_image(prompt: &str, sources: &[PathBuf], stop: &dyn Fn() -> bool) -> Result<(String, Vec<u8>), JobError> {
    let home = home();
    let mut codex = ready(&|| Session::start(&home, &[]), stop)?;
    let thread = new_thread(&mut codex, &home, RULES, false)?;
    let started = begin(codex, &thread, prompt, sources, stop)?;
    let mut said = String::new();
    let path = finish(started, JOB, stop, |message| outcome(message, &mut said))?;
    let bytes = std::fs::read(path).map_err(|e| JobError::from(format!("Could not read the finished image: {e}")))?;
    let kind = image_kind(&bytes).ok_or_else(|| JobError::from("Codex made a file that is not a picture."))?;
    Ok((kind.to_string(), bytes))
}

/// What one message from Codex means for a chat reply: nothing yet, the whole reply, or why there is none.
fn chat_outcome(message: &Value, said: &mut String) -> Option<Result<String, JobError>> {
    let params = &message["params"];
    let item = &params["item"];
    let kind = item["type"].as_str().unwrap_or("");
    match message["method"].as_str()? {
        "item/completed" if kind == "agentMessage" => {
            if !said.is_empty() {
                said.push_str("\n\n");
            }
            said.push_str(item["text"].as_str().unwrap_or(""));
            None
        }
        // anything that is not talking, an image included, ends the chat message
        "item/started" if !["userMessage", "agentMessage", "reasoning", "plan"].contains(&kind) => {
            Some(Err("Codex tried to do something other than reply, so it was stopped.".into()))
        }
        "error" if params["willRetry"] == false => Some(Err(problem(&params["error"]))),
        "turn/completed" => Some(if params["turn"]["status"] == "failed" {
            Err(problem(&params["turn"]["error"]))
        } else if said.trim().is_empty() {
            Err("Codex finished without a reply.".into())
        } else {
            Ok(said.trim().to_string())
        }),
        _ => None,
    }
}

/// The chat conversation kept in Codex: which one, what it holds of the app's chat, and the day it began.
#[derive(Serialize, Deserialize)]
struct Kept {
    thread: String,
    key: String, // empty while a reply is not in yet, so a failed turn is never built upon
    day: u64,
}

static CHAT: Mutex<()> = Mutex::new(()); // one user of the kept conversation at a time

fn kept(home: &Path) -> Option<Kept> {
    serde_json::from_str(&std::fs::read_to_string(home.join("chat.json")).ok()?).ok()
}

fn keep(home: &Path, chat: &Kept) -> Result<(), JobError> {
    let text = serde_json::to_string(chat).map_err(|e| JobError::from(e.to_string()))?;
    std::fs::write(home.join("chat.json"), text).map_err(|e| JobError::from(format!("Could not note the Codex chat: {e}")))
}

/// Archives a conversation and forgets it. It is forgotten even if Codex no longer knows it.
fn archive(codex: &mut Session, home: &Path, thread: &str) -> Result<(), JobError> {
    let archived = codex.call("thread/archive", json!({ "threadId": thread }));
    let _ = std::fs::remove_file(home.join("chat.json"));
    archived.map(|_| ())
}

/// A text reply. Image making is switched off, so a chat message cannot spend the image allowance.
pub fn chat(talk: &Talk, stop: &dyn Fn() -> bool) -> Result<String, JobError> {
    let home = home();
    let _one = CHAT.lock().unwrap_or_else(|e| e.into_inner());
    converse(&|| Session::start(&home, &["image_generation"]), &home, talk, stop)
}

/// Carries on the kept conversation if it holds this chat, sending only the new message. Otherwise (a new chat, a new
/// day, or one that cannot be resumed) the old one is archived and a new one gets everything.
fn converse(open: &dyn Fn() -> Result<Session, JobError>, home: &Path, talk: &Talk, stop: &dyn Fn() -> bool) -> Result<String, JobError> {
    let mut codex = ready(open, stop)?;
    let today = cycle(now());
    let mut resumed = None;
    if let Some(chat) = kept(home) {
        if !talk.key.is_empty() && chat.key == talk.key && chat.day == today {
            let mut params = terms(home, CHAT_RULES);
            params["threadId"] = json!(chat.thread);
            resumed = codex.call("thread/resume", params).ok().map(|_| chat.thread.clone());
        }
        if resumed.is_none() {
            let _ = archive(&mut codex, home, &chat.thread); // a chat that cannot be archived is only left behind
        }
    }
    let continuing = resumed.is_some();
    let thread = match resumed {
        Some(thread) => thread,
        None => new_thread(&mut codex, home, CHAT_RULES, true)?,
    };
    keep(home, &Kept { thread: thread.clone(), key: String::new(), day: today })?;
    let (prompt, pictures) = if continuing { (&talk.message, &talk.attached) } else { (&talk.full, &talk.pictures) };
    let started = begin(codex, &thread, prompt, pictures, stop)?;
    let mut said = String::new();
    let reply = finish(started, REPLY, stop, |message| chat_outcome(message, &mut said))?;
    keep(home, &Kept { thread, key: talk.key.clone(), day: today })?;
    Ok(reply)
}

/// Archives the kept chat: for Flush, or with `stale_only` just one from an earlier day. True if one was archived.
pub fn flush(stale_only: bool) -> Result<bool, JobError> {
    let home = home();
    let _one = match CHAT.try_lock() {
        Ok(free) => free,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => return Err("A Codex reply is still being written. Wait or press Stop, then flush.".into()),
    };
    forget(&|| Session::start(&home, &["image_generation"]), &home, stale_only)
}

fn forget(open: &dyn Fn() -> Result<Session, JobError>, home: &Path, stale_only: bool) -> Result<bool, JobError> {
    let Some(chat) = kept(home) else { return Ok(false) };
    if stale_only && chat.day == cycle(now()) {
        return Ok(false);
    }
    archive(&mut open()?, home, &chat.thread).map(|_| true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(method: &str, params: Value) -> Option<Result<PathBuf, JobError>> {
        outcome(&json!({ "method": method, "params": params }), &mut String::new())
    }

    #[test]
    fn reads_codex_messages() {
        let image = |item: Value| read("item/completed", json!({ "item": item }));
        let made = image(json!({ "type": "imageGeneration", "savedPath": "C:/a.png", "failure": null }));
        assert_eq!(made.unwrap().unwrap(), PathBuf::from("C:/a.png"));
        assert!(image(json!({ "type": "imageGeneration", "savedPath": null })).is_none());
        assert!(image(json!({ "type": "imageGeneration", "failure": { "type": "usageLimitExceeded" } })).unwrap().unwrap_err().limit);
        assert!(read("item/started", json!({ "item": { "type": "commandExecution" } })).unwrap().is_err());
        assert!(read("item/started", json!({ "item": { "type": "imageGeneration" } })).is_none());
        assert!(read("error", json!({ "willRetry": true, "error": { "message": "x" } })).is_none());
        let failed = json!({ "turn": { "status": "failed", "error": { "message": "x", "codexErrorInfo": "usageLimitExceeded" } } });
        assert!(read("turn/completed", failed).unwrap().unwrap_err().limit);
        let mut said = String::new();
        let reply = json!({ "method": "item/completed", "params": { "item": { "type": "agentMessage", "text": "No." } } });
        assert!(outcome(&reply, &mut said).is_none());
        let done = json!({ "method": "turn/completed", "params": { "turn": { "status": "completed" } } });
        assert_eq!(outcome(&done, &mut said).unwrap().unwrap_err().error, "Codex replied without an image: No.");
    }

    #[test]
    fn reads_a_chat_reply() {
        let mut said = String::new();
        let mut read = |method: &str, params: Value| chat_outcome(&json!({ "method": method, "params": params }), &mut said);
        assert!(read("item/started", json!({ "item": { "type": "reasoning" } })).is_none());
        for text in ["Idea 1: A", "Idea 2: B"] {
            assert!(read("item/completed", json!({ "item": { "type": "agentMessage", "text": text } })).is_none());
        }
        assert_eq!(read("turn/completed", json!({ "turn": { "status": "completed" } })).unwrap().unwrap(), "Idea 1: A\n\nIdea 2: B");
        for kind in ["imageGeneration", "commandExecution"] {
            assert!(read("item/started", json!({ "item": { "type": kind } })).unwrap().is_err(), "{kind}");
        }
    }

    #[test]
    fn knows_picture_files() {
        assert_eq!(image_kind(b"\x89PNG\r\n"), Some("png"));
        assert_eq!(image_kind(b"RIFF0000WEBPVP8 "), Some("webp"));
        assert_eq!(image_kind(b"<html>"), None);
    }

    // needs codex/codex.exe; uses an empty folder, so it is signed out and sends no prompt
    #[test]
    #[ignore]
    fn real_helper_answers_and_quits() {
        let folder = std::env::temp_dir().join(format!("image-grid-codex-test-{}", std::process::id()));
        let mut codex = Session::start(&folder, &["image_generation"]).unwrap();
        assert!(!codex.signed_in().unwrap());
        let rules = json!({ "cwd": folder.join("work"), "sandbox": "read-only", "approvalPolicy": "never", "ephemeral": true, "developerInstructions": RULES });
        assert!(codex.call("thread/start", rules).unwrap()["thread"]["id"].is_string());
        // closing its input is what happens if the app dies mid-job: the helper must end by itself
        codex.input = None;
        let end = Instant::now() + Duration::from_secs(20);
        while codex.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < end, "helper kept running");
            std::thread::sleep(Duration::from_millis(200));
        }
        let _ = std::fs::remove_dir_all(folder);
    }

    // A stand-in for OpenAI on 127.0.0.1: answers every model request with a short reply and hands the request back.
    fn stand_in() -> (String, Receiver<Value>) {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (seen, requests) = channel();
        // Codex first asks which servers the signed-in account belongs to
        let accounts = json!({ "accounts": [{ "id": "acct-test", "account_id": "acct-test", "plan_type": "plus", "structure": "personal",
            "workspace_backend_origin": "https://127.0.0.1:9", "account_routing_override": "NO_CONSTRAINT", "is_deactivated": false }] })
        .to_string();
        std::thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let (seen, accounts) = (seen.clone(), accounts.clone());
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream);
                    let (mut first, mut line, mut length) = (String::new(), String::new(), 0);
                    reader.read_line(&mut first).ok()?;
                    loop {
                        line.clear();
                        if reader.read_line(&mut line).ok()? <= 2 {
                            break;
                        }
                        if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                            length = n.trim().parse().ok()?;
                        }
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).ok()?;
                    let model = first.starts_with("POST") && first.split(' ').nth(1)?.split('?').next()?.ends_with("/responses");
                    let answer = if model {
                        let events = [
                            json!({ "type": "response.created", "response": { "id": "r" } }),
                            json!({ "type": "response.output_item.done", "item": { "type": "message", "role": "assistant", "id": "m", "content": [{ "type": "output_text", "text": "stand-in reply" }] } }),
                            json!({ "type": "response.completed", "response": { "id": "r", "usage": { "input_tokens": 0, "output_tokens": 0, "total_tokens": 0 } } }),
                        ];
                        let stream: String = events.iter().map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap())).collect();
                        seen.send(serde_json::from_slice(&body).ok()?).ok()?;
                        format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{stream}", stream.len())
                    } else if first.contains("/accounts/check") {
                        format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{accounts}", accounts.len())
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    };
                    reader.get_mut().write_all(answer.as_bytes()).ok()
                });
            }
        });
        (address, requests)
    }

    // how many of the messages in a request to the model contain these words
    fn times(request: &Value, words: &str) -> usize {
        request["input"].as_array().unwrap().iter().filter(|item| item.to_string().contains(words)).count()
    }

    // needs codex/codex.exe; a throwaway folder with a made-up sign-in, and a stand-in server, so nothing reaches OpenAI
    #[test]
    #[ignore]
    fn a_chat_stays_one_conversation_until_flushed_or_a_new_day() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        let folder = std::env::temp_dir().join(format!("image-grid-codex-chat-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let _ = std::fs::copy(home().join("models_cache.json"), folder.join("models_cache.json")); // model names only
        let part = |v: Value| URL_SAFE_NO_PAD.encode(v.to_string());
        let claims = json!({ "email": "test@example.com", "exp": 4102444800u64, "https://api.openai.com/auth": { "chatgpt_plan_type": "plus", "chatgpt_account_id": "acct-test", "chatgpt_user_id": "user-test" } });
        let token = format!("{}.{}.x", part(json!({ "alg": "none" })), part(claims));
        let fake = json!({ "OPENAI_API_KEY": null, "tokens": { "id_token": token, "access_token": token, "refresh_token": "made-up", "account_id": "acct-test" }, "last_refresh": "2099-01-01T00:00:00Z" });
        std::fs::write(folder.join("auth.json"), fake.to_string()).unwrap();
        let (address, requests) = stand_in();
        let settings = vec![format!("openai_base_url=\"{address}/v1\""), format!("chatgpt_base_url=\"{address}/backend-api/\"")];
        let open = || Session::start_with(&folder, &["image_generation", "enable_request_compression"], &settings);
        let say = |key: &str, message: &str, full: &str| {
            let talk = Talk { key: key.into(), message: message.into(), attached: vec![], full: full.into(), pictures: vec![] };
            assert_eq!(converse(&open, &folder, &talk, &|| false).map_err(|e| e.error).unwrap(), "stand-in reply");
            let request = requests.recv_timeout(Duration::from_secs(20)).unwrap();
            (request, kept(&folder).unwrap())
        };

        let (first, one) = say("chat-1", "MESSAGE-ONE", "SETUP-ONE MESSAGE-ONE");
        assert_eq!(times(&first, "SETUP-ONE"), 1);
        let (second, same) = say("chat-1", "MESSAGE-TWO", "SETUP-TWO MESSAGE-TWO");
        assert_eq!(same.thread, one.thread, "the same chat is resumed");
        assert_eq!((times(&second, "SETUP-ONE"), times(&second, "MESSAGE-TWO"), times(&second, "SETUP-TWO")), (1, 1, 0), "only the new message is added");
        assert_eq!(times(&second, "You chat with the user"), times(&first, "You chat with the user"), "the rules are not repeated");

        assert!(!forget(&open, &folder, true).map_err(|e| e.error).unwrap(), "today's chat is not stale");
        assert!(forget(&open, &folder, false).map_err(|e| e.error).unwrap(), "Flush archives it");
        assert!(kept(&folder).is_none());
        assert!(!forget(&open, &folder, false).map_err(|e| e.error).unwrap());

        let (third, two) = say("chat-1", "MESSAGE-THREE", "SETUP-THREE MESSAGE-THREE");
        assert_ne!(two.thread, one.thread);
        assert_eq!((times(&third, "SETUP-THREE"), times(&third, "SETUP-ONE")), (1, 0), "after a flush it starts over");
        let (fourth, three) = say("chat-2", "MESSAGE-FOUR", "SETUP-FOUR MESSAGE-FOUR");
        assert_ne!(three.thread, two.thread);
        assert_eq!((times(&fourth, "SETUP-FOUR"), times(&fourth, "SETUP-THREE")), (1, 0), "another chat gets its own setup");

        // yesterday's chat is archived, both by the next message and by the daily tidy
        keep(&folder, &Kept { day: three.day - 1, thread: three.thread.clone(), key: three.key.clone() }).map_err(|e| e.error).unwrap();
        let (fifth, four) = say("chat-2", "MESSAGE-FIVE", "SETUP-FIVE MESSAGE-FIVE");
        assert_ne!(four.thread, three.thread);
        assert_eq!(times(&fifth, "SETUP-FIVE"), 1);
        keep(&folder, &Kept { day: four.day - 1, ..four }).map_err(|e| e.error).unwrap();
        assert!(forget(&open, &folder, true).map_err(|e| e.error).unwrap());
        let archived = std::fs::read_dir(folder.join("archived_sessions")).map(|d| d.count()).unwrap_or(0);
        assert_eq!(archived, 4, "every finished chat is in Codex's archive");
        let _ = std::fs::remove_dir_all(folder);
    }
}
