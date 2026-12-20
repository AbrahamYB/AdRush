// AdRush's built-in browser: its own Chromium (CEF) with hidden windows, driven by the app over stdin and stdout.
// One JSON request per line in, one "@adrush {...}" reply per line out. It ends when the app closes its input.
// There is no network debugging port. shortcut: CEF has no sandbox on Windows yet; turn it on when tauri-runtime-cef can.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    time::Duration,
};
use tauri::{webview::NewWindowResponse, AppHandle, Manager, RunEvent, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tauri_runtime_cef::{allocate_devtools_message_id, Cef, DevToolsProtocol, WebviewCefExt};

// the only places this unsandboxed browser may go: ChatGPT, its files, and the sign-in services it offers
const ALLOWED: &[&str] = &[
    "chatgpt.com", "openai.com", "oaistatic.com", "oaiusercontent.com", "auth0.com", "challenges.cloudflare.com",
    "google.com", "accounts.youtube.com", "appleid.apple.com", "login.microsoftonline.com", "login.live.com",
];
const HOME: &str = "https://chatgpt.com/";

/// Google finishes a sign-in on its country addresses too, such as accounts.google.de or accounts.google.com.mx.
fn google_country_site(host: &str) -> bool {
    let Some(rest) = host.strip_prefix("accounts.google.") else { return false };
    let country = rest.strip_prefix("com.").or_else(|| rest.strip_prefix("co.")).unwrap_or(rest);
    country.len() == 2 && country.chars().all(|c| c.is_ascii_lowercase())
}

fn allowed(url: &Url) -> bool {
    if url.as_str() == "about:blank" {
        return true;
    }
    url.scheme() == "https"
        && url.host_str().is_some_and(|host| {
            google_country_site(host) || ALLOWED.iter().any(|a| host == *a || host.ends_with(&format!(".{a}")))
        })
}

type Replies = Arc<Mutex<HashMap<i32, mpsc::Sender<(bool, Vec<u8>)>>>>;
#[derive(Default)]
struct Shared {
    replies: Replies,
}

fn open_window(app: &AppHandle, label: &str, address: &str, shown: bool) -> Result<WebviewWindow, String> {
    let url: Url = address.parse().map_err(|_| "Not a web address.".to_string())?;
    if !allowed(&url) {
        return Err("That address is not allowed in the built-in browser.".into());
    }
    let window = WebviewWindowBuilder::new(app, label, WebviewUrl::External(url))
        .title("ChatGPT (AdRush)")
        .inner_size(1100.0, 800.0)
        .visible(shown)
        .on_navigation(allowed)
        .on_new_window(|url, _| if allowed(&url) { NewWindowResponse::Allow } else { NewWindowResponse::Deny })
        .build()
        .map_err(|e| e.to_string())?;
    let replies = app.state::<Shared>().replies.clone();
    window
        .on_dev_tools_protocol(move |message| {
            if let DevToolsProtocol::MethodResult { message_id, success, result } = message {
                if let Some(sender) = replies.lock().unwrap_or_else(|e| e.into_inner()).get(&message_id) {
                    let _ = sender.send((success, result));
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(window)
}

/// Sends one DevTools command to a window's page, inside this process.
fn devtools(app: &AppHandle, window: &WebviewWindow, method: &str, params: &Value) -> Result<Value, String> {
    let shared = app.state::<Shared>();
    let lock = || shared.replies.lock().unwrap_or_else(|e| e.into_inner());
    let id = allocate_devtools_message_id().map_err(|e| e.to_string())?;
    let (sender, receiver) = mpsc::channel();
    lock().insert(id, sender);
    let message = json!({ "id": id, "method": method, "params": params }).to_string();
    let sent = window.send_dev_tools_message(message.as_bytes()).map_err(|e| e.to_string());
    let reply = sent.and_then(|_| receiver.recv_timeout(Duration::from_secs(55)).map_err(|_| "The page did not answer.".to_string()));
    lock().remove(&id);
    let (success, bytes) = reply?;
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    match value["message"].as_str() {
        _ if success => Ok(value),
        Some(why) => Err(why.to_string()),
        None => Err(value.to_string()),
    }
}

fn handle(app: &AppHandle, request: &Value) -> Result<Value, String> {
    static TABS: AtomicU64 = AtomicU64::new(0);
    let text = |key: &str| request[key].as_str().ok_or_else(|| format!("Missing {key}."));
    let tab = || {
        let label = text("tab")?;
        app.get_webview_window(label).ok_or_else(|| "The browser tab is gone.".to_string())
    };
    match text("do")? {
        "open" => {
            let label = format!("tab-{}", TABS.fetch_add(1, Ordering::SeqCst));
            open_window(app, &label, text("url")?, false)?;
            Ok(json!({ "tab": label }))
        }
        "cdp" => devtools(app, &tab()?, text("method")?, &request["params"]),
        "close" => tab()?.destroy().map(|_| Value::Null).map_err(|e| e.to_string()),
        "sleep" => Ok(json!({ "processes": trim_memory() })),
        // the one window you ever see: for signing in, or for looking at what ChatGPT is showing
        "show" => {
            let window = match app.get_webview_window("signin") {
                Some(window) => window,
                None => open_window(app, "signin", HOME, true)?,
            };
            window.show().and_then(|_| window.unminimize()).and_then(|_| window.set_focus()).map_err(|e| e.to_string())?;
            Ok(Value::Null)
        }
        _ => Err("Unknown request.".into()),
    }
}

/// A process and everything started by it, from (process, parent) pairs.
fn family(root: u32, all: &[(u32, u32)]) -> Vec<u32> {
    let mut found = vec![root];
    let mut next = 0;
    while next < found.len() {
        for &(id, parent) in all {
            if parent == found[next] && !found.contains(&id) {
                found.push(id);
            }
        }
        next += 1;
    }
    found
}

/// Sleep: asks Windows to move the memory of this browser's processes out of RAM. It comes back as it is used.
#[cfg(windows)]
fn trim_memory() -> usize {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS},
            ProcessStatus::K32EmptyWorkingSet,
            Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA},
        },
    };
    let mut all = Vec::new();
    // SAFETY: plain Win32 calls on a snapshot and process handles that are checked and closed here
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return 0;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry);
        while more != 0 {
            all.push((entry.th32ProcessID, entry.th32ParentProcessID));
            more = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
    }
    family(std::process::id(), &all)
        .into_iter()
        .filter(|&id| unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA, 0, id);
            if handle.is_null() {
                return false;
            }
            let done = K32EmptyWorkingSet(handle) != 0;
            CloseHandle(handle);
            done
        })
        .count()
}

// shortcut: Windows only; on Mac and Linux a sleeping browser keeps its memory until they get their own version.
#[cfg(not(windows))]
fn trim_memory() -> usize {
    0
}

fn say(message: Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "@adrush {message}").and_then(|_| out.flush());
}

/// Reads requests until the app closes the input (or is gone), then quits. Each request gets its own thread.
fn serve(app: AppHandle) {
    say(json!({ "ready": true }));
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let Ok(request) = serde_json::from_str::<Value>(&line) else { continue };
        let app = app.clone();
        std::thread::spawn(move || {
            say(match handle(&app, &request) {
                Ok(result) => json!({ "id": request["id"], "ok": result }),
                Err(error) => json!({ "id": request["id"], "error": error }),
            });
        });
    }
    app.exit(0);
}

fn copy_folder(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_folder(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Chromium writes into an extension's folder and crashes if it cannot, as inside an AppImage. Gives back a folder it
/// can write to: the shipped one, or a copy in the user's data folder that is renewed when the shipped version changes.
fn writable_copy(shipped: &Path, data: &Path) -> Option<PathBuf> {
    let probe = shipped.join(".writable");
    // on a Mac, writing inside the app would break its signature
    if !cfg!(target_os = "macos") && fs::write(&probe, []).is_ok() {
        let _ = fs::remove_file(probe);
        return Some(shipped.to_path_buf());
    }
    let copy = data.join("ublock");
    let manifest = |folder: &Path| fs::read(folder.join("manifest.json")).ok();
    if manifest(&copy) != manifest(shipped) {
        let half = data.join("ublock.new"); // a copy cut short is never loaded
        let _ = fs::remove_dir_all(&half);
        copy_folder(shipped, &half).ok()?;
        let _ = fs::remove_dir_all(&copy);
        fs::rename(half, &copy).ok()?;
    }
    Some(copy)
}

fn data_dir() -> Option<PathBuf> {
    let set = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let share = if cfg!(target_os = "macos") { "Library/Application Support" } else { ".local/share" };
    let base = set("LOCALAPPDATA").or_else(|| set("XDG_DATA_HOME")).or_else(|| set("HOME").map(|home| home.join(share)));
    base.map(|base| base.join("adrush"))
}

/// Moves a folder kept under the app's earlier name, so sign-ins, chats and settings carry over. A folder under the new
/// name is only replaced if it is empty.
// shortcut: if the old folder is in use (an older copy still open) it stays put, and the new one starts empty.
fn adopt(base: &Path, old: &str, new: &str) {
    let (from, to) = (base.join(old), base.join(new));
    if from.is_dir() {
        let _ = fs::remove_dir(&to); // removes it only if there is nothing in it
        if !to.exists() {
            let _ = fs::rename(from, to);
        }
    }
}

/// Chromium keeps the ChatGPT sign-in in the user's cache folder (LOCALAPPDATA on Windows) under the app's identifier,
/// which used to be that of a test app.
fn adopt_old_profile() {
    let set = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    if let Some(base) = set("LOCALAPPDATA").or_else(|| set("XDG_CACHE_HOME")).or_else(|| set("HOME").map(|home| home.join(".cache"))) {
        adopt(&base, "local.cef-test", "local.adrush-browser");
    }
}

/// Stays signed in between starts. The only extension allowed is the uBlock Origin Lite in the `ublock` folder beside
/// this program, or a couple of levels up in a source build (GPL-3.0, its LICENSE.txt stays with it); extensions other
/// programs registered on this PC stay off.
fn engine() -> Cef {
    // the page's scripts favour small memory: measured about 150 MB less while ChatGPT loads, at about the same speed
    let engine = Cef::default()
        .persist_session_cookies(true)
        .command_line_arg("js-flags", Some("--optimize-for-size --max-semi-space-size=1"));
    let program = std::env::current_exe().unwrap_or_default();
    // beside the program; a Mac app keeps it in Contents/Resources
    let folders = program.ancestors().skip(1).take(3).flat_map(|dir| [dir.join("ublock"), dir.join("Resources/ublock")]);
    let found = { folders }.find(|dir| dir.join("manifest.json").is_file());
    let Some(ublock) = found.and_then(|shipped| writable_copy(&shipped, &data_dir()?)) else {
        return engine.command_line_arg("disable-extensions", None::<String>);
    };
    let folder = ublock.to_string_lossy().into_owned();
    engine
        .command_line_arg("disable-extensions-except", Some(folder.clone()))
        .command_line_arg("load-extension", Some(folder))
}

#[tauri_runtime_cef::cef_entry_point]
fn main() {
    // checked on every start: a wrong rule here would open this browser to other sites
    for good in ["https://auth.openai.com/x", "https://accounts.google.com.mx/x", "about:blank"] {
        assert!(allowed(&good.parse().expect("address")), "{good}");
    }
    assert_eq!(family(1, &[(2, 1), (3, 2), (4, 9), (1, 3)]), [1, 2, 3]);
    for bad in ["https://chatgpt.com.evil.example/", "http://chatgpt.com/", "https://accounts.google.evil.com/", "file:///c:/"] {
        assert!(!allowed(&bad.parse().expect("address")), "{bad}");
    }
    adopt_old_profile(); // before Chromium opens it
    tauri::Builder::default()
        .runtime(engine())
        .manage(Shared::default())
        .setup(|app| {
            let handle = app.handle().clone();
            std::thread::spawn(move || serve(handle));
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("failed to start the built-in browser")
        .run(|_, event| {
            // it stays up with no windows open; only the app ending the input (an exit with a code) stops it
            if let RunEvent::ExitRequested { code: None, api, .. } = event {
                api.prevent_exit();
            }
        });
}
