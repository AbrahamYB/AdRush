// Runs the built-in browser (the browser-engine program) and talks to it: one JSON request per line, one reply per line.
// It starts when first needed. Closing its input makes it quit, so it cannot outlive the app.
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{channel, Sender},
        Arc, Mutex, MutexGuard,
    },
    thread::sleep,
    time::{Duration, Instant},
};

const START: Duration = Duration::from_secs(40);
const ANSWER: Duration = Duration::from_secs(60);

type Reply = Result<Value, String>;
/// Requests still waiting for a reply, by number. None once the browser has ended.
type Waiting = Arc<Mutex<Option<HashMap<u64, Sender<Reply>>>>>;

pub struct Engine {
    child: Mutex<Child>,
    input: Mutex<Option<ChildStdin>>,
    waiting: Waiting,
    next: AtomicU64,
}

static ENGINE: Mutex<Option<Arc<Engine>>> = Mutex::new(None);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn exe() -> PathBuf {
    let folder = crate::root().join("browser-engine");
    let name = crate::program_name("adrush-browser");
    // a release; a source build leaves it under target. On a Mac Chromium only runs from inside its own app.
    let shipped = if cfg!(target_os = "macos") { folder.join("AdRush Browser.app/Contents/MacOS/AdRush Browser") } else { folder.join(&name) };
    if shipped.is_file() { shipped } else { folder.join("target/release").join(name) }
}

/// One line the browser wrote: a reply (number and outcome), or None for anything else.
fn reply(line: &str) -> Option<(u64, Reply)> {
    let message: Value = serde_json::from_str(line.strip_prefix("@adrush ")?).ok()?;
    let outcome = match message["error"].as_str() {
        Some(why) => Err(why.to_string()),
        None => Ok(message["ok"].clone()),
    };
    Some((message["id"].as_u64()?, outcome))
}

impl Engine {
    fn start() -> Result<Engine, String> {
        let exe = exe();
        if !exe.is_file() {
            return Err(format!("The built-in browser was not found. Expected it at {}.", exe.display()));
        }
        let mut child = Command::new(&exe)
            .current_dir(exe.parent().expect("its folder"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Could not start the built-in browser: {e}"))?;
        let input = child.stdin.take();
        let output = child.stdout.take().expect("piped");
        let waiting: Waiting = Arc::new(Mutex::new(Some(HashMap::new())));
        let (ready, started) = channel();
        let listeners = waiting.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if line.starts_with("@adrush ") && line.contains("\"ready\"") {
                    let _ = ready.send(());
                } else if let Some((id, outcome)) = reply(&line) {
                    if let Some(sender) = lock(&listeners).as_mut().and_then(|w| w.remove(&id)) {
                        let _ = sender.send(outcome);
                    }
                }
            }
            lock(&listeners).take(); // dropping the senders wakes everyone still waiting
        });
        let engine = Engine { child: Mutex::new(child), input: Mutex::new(input), waiting, next: AtomicU64::new(0) };
        if started.recv_timeout(START).is_err() {
            engine.end();
            return Err("The built-in browser did not start.".into());
        }
        Ok(engine)
    }

    fn alive(&self) -> bool {
        lock(&self.waiting).is_some() && matches!(lock(&self.child).try_wait(), Ok(None))
    }

    pub fn request(&self, mut message: Value) -> Reply {
        let gone = || "The built-in browser was closed or stopped responding.".to_string();
        let id = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        message["id"] = json!(id);
        let (sender, receiver) = channel();
        lock(&self.waiting).as_mut().ok_or_else(gone)?.insert(id, sender);
        let sent = lock(&self.input).as_mut().is_some_and(|i| writeln!(i, "{message}").and_then(|_| i.flush()).is_ok());
        let outcome = if sent { receiver.recv_timeout(ANSWER).map_err(|_| gone()) } else { Err(gone()) };
        if let Some(waiting) = lock(&self.waiting).as_mut() {
            waiting.remove(&id);
        }
        outcome?
    }

    /// Asks the browser to quit, so it can save the sign-in, and forces it only if it does not.
    fn end(&self) {
        lock(&self.input).take();
        let end = Instant::now() + Duration::from_secs(10);
        let mut child = lock(&self.child);
        while matches!(child.try_wait(), Ok(None)) && Instant::now() < end {
            sleep(Duration::from_millis(100));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// The running browser, started if needed.
pub fn get() -> Result<Arc<Engine>, String> {
    let mut current = lock(&ENGINE);
    if let Some(engine) = current.as_ref().filter(|e| e.alive()) {
        return Ok(engine.clone());
    }
    let engine = Arc::new(Engine::start()?);
    *current = Some(engine.clone());
    Ok(engine)
}

/// The running browser, if there is one; never starts it.
pub fn current() -> Option<Arc<Engine>> {
    lock(&ENGINE).as_ref().filter(|e| e.alive()).cloned()
}

/// Ends the browser, if one is running.
pub fn stop() {
    let engine = lock(&ENGINE).take();
    if let Some(engine) = engine {
        engine.end();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_its_replies() {
        assert_eq!(reply(r#"@adrush {"id":3,"ok":{"tab":"tab-0"}}"#), Some((3, Ok(json!({ "tab": "tab-0" })))));
        assert_eq!(reply(r#"@adrush {"id":4,"error":"no"}"#), Some((4, Err("no".into()))));
        for noise in ["[1126/log] something", r#"{"id":3,"ok":1}"#, r#"@adrush {"ready":true}"#, "@adrush junk"] {
            assert_eq!(reply(noise), None, "{noise}");
        }
    }
}
