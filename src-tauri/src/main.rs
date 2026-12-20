// AdRush desktop app: the grid page in a window, images saved in the project's out folder.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod chrome;
mod codex;
mod engine;
mod key;

use base64::{engine::general_purpose::STANDARD, Engine};
use chrome::JobError;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{hash_map::DefaultHasher, HashSet},
    fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::{http::Response, Manager};

const MAX_REFS: usize = 4;
// jobs the user asked to stop, by the id the page gave them
static CANCELLED: Mutex<Vec<String>> = Mutex::new(Vec::new());
const MAX_UPLOAD: usize = 20_000_000;
const MAX_CHAT: usize = 52_000; // the conversation so far plus any chat instructions
const MAX_INSTRUCTIONS: usize = 4_000;

/// The folder AdRush keeps its parts and pictures in: the nearest one around this program that holds the Codex
/// helper (beside it in a release, up to eight levels up in a source build and its tests), or else the program's own. A Mac app
/// keeps its parts in Contents/Resources. Nothing about the PC that built it is compiled in.
fn root() -> PathBuf {
    let program = std::env::current_exe().unwrap_or_default();
    let holds_codex = |dir: &Path| dir.join("codex").join(program_name("codex")).is_file();
    if cfg!(target_os = "macos") {
        let resources = program.parent().and_then(Path::parent).map(|contents| contents.join("Resources"));
        if let Some(resources) = resources.filter(|dir| holds_codex(dir)) {
            return resources;
        }
    }
    let found = program.ancestors().skip(1).take(8).find(|dir| holds_codex(dir));
    found.or_else(|| program.parent()).map(Path::to_path_buf).unwrap_or_default()
}

/// A program's file name on this system: "codex.exe" on Windows, "codex" elsewhere.
fn program_name(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// Where this user's app data lives: LOCALAPPDATA on Windows, Application Support on a Mac, and the XDG data folder
/// (~/.local/share) elsewhere.
fn data_base() -> PathBuf {
    let set = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let share = if cfg!(target_os = "macos") { "Library/Application Support" } else { ".local/share" };
    let base = set("LOCALAPPDATA").or_else(|| set("XDG_DATA_HOME")).or_else(|| set("HOME").map(|home| home.join(share)));
    base.unwrap_or_else(std::env::temp_dir)
}

/// The folder for AdRush's sign-ins and chat links.
fn data_dir() -> PathBuf {
    data_base().join("adrush")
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

/// The data folder and the window's saved settings, from when the app was called Image Grid.
fn adopt_old_names(base: &Path) {
    adopt(base, "image-grid", "adrush");
    adopt(base, "local.imagegrid", "local.adrush");
}

/// Where pictures go: the `out` folder in the app's own folder, or in the user's data folder when the app runs from an
/// AppImage or a Mac app, which are not written to. `image` is the folder an AppImage is mounted on.
fn pictures(root: &Path, image: Option<&Path>, data: &Path) -> PathBuf {
    // another AppImage's APPDIR can be inherited, so it only counts if the app really is inside it
    let sealed = image.is_some_and(|image| image.is_absolute() && root.starts_with(image)) || root.ends_with("Contents/Resources");
    if sealed { data } else { root }.join("out")
}

// shortcut: a folder build keeps pictures beside it (shared with the web version), so that folder must be writable.
fn out_dir() -> PathBuf {
    let image = std::env::var_os("APPDIR").map(PathBuf::from);
    let dir = pictures(&root(), image.as_deref(), &data_dir());
    let _ = fs::create_dir_all(&dir); // a real problem shows up on the first write
    dir
}

fn image_ext(name: &str) -> Option<&str> {
    let ext = name.rsplit_once('.')?.1;
    ["png", "jpg", "jpeg", "webp"].contains(&ext).then_some(ext)
}

/// Full path of a saved image. Only plain file names are accepted.
/// Removed images still resolve, so cards made from them keep working.
fn saved(name: &str) -> Option<PathBuf> {
    if name.contains(['/', '\\', ':']) || image_ext(name).is_none() {
        return None;
    }
    // out/ holds sent results (the cards), removed/ the discarded ones, attachments/ pictures sent along with a prompt
    let dir = out_dir();
    [dir.join(name), dir.join("removed").join(name), dir.join("attachments").join(name)].into_iter().find(|p| p.is_file())
}

fn save_error(e: std::io::Error) -> JobError {
    JobError::from(format!("Could not save the image: {e}"))
}

/// Saves a finished picture under a new name and returns its card details.
fn keep_result(ext: &str, bytes: &[u8], mut info: Value) -> Result<Value, JobError> {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let name = format!("{nanos}.{ext}");
    save(&name, bytes, &info)?;
    info["file"] = json!(name);
    Ok(info)
}

// each result has a <name>.json next to it recording what produced it
fn save(name: &str, bytes: &[u8], info: &Value) -> Result<(), JobError> {
    let dir = out_dir();
    fs::write(dir.join(name), bytes).and_then(|_| fs::write(dir.join(format!("{name}.json")), info.to_string())).map_err(save_error)
}

/// On start, forgets attached pictures that never became part of a result.
fn forget_unsent(dir: &Path) {
    let mut used = HashSet::new();
    for folder in [dir.to_path_buf(), dir.join("removed")] {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            if entry.path().extension().is_some_and(|e| e == "json") {
                let info = fs::read_to_string(entry.path()).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok());
                let refs = info.as_ref().and_then(|v| v["refs"].as_array());
                used.extend(refs.into_iter().flatten().filter_map(|r| r.as_str().map(String::from)));
            }
        }
    }
    for entry in fs::read_dir(dir.join("attachments")).into_iter().flatten().flatten() {
        if !used.contains(&*entry.file_name().to_string_lossy()) {
            let _ = fs::remove_file(entry.path()); // a leftover file is harmless and goes next time
        }
    }
}

fn millis(t: SystemTime) -> u128 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

#[tauri::command(async)]
fn history() -> Result<Vec<Value>, String> {
    let mut items: Vec<(u128, Value)> = Vec::new();
    for entry in fs::read_dir(out_dir()).map_err(|e| e.to_string())?.flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        if image_ext(&file).is_none() {
            continue;
        }
        let at = entry.metadata().and_then(|m| m.modified()).map(millis).unwrap_or(0);
        let mut info = fs::read_to_string(out_dir().join(format!("{file}.json")))
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({})); // older images have none
        info["file"] = json!(file);
        info["at"] = json!(at as u64);
        items.push((at, info));
    }
    items.sort_by_key(|(at, _)| *at);
    Ok(items.into_iter().map(|(_, v)| v).collect())
}

// the editing tools paint marks on a copy of a picture; as data the canvas is allowed to export it
#[tauri::command(async)]
fn read_image(file: String) -> Result<String, String> {
    let path = saved(&file).ok_or("image not found")?;
    let kind = image_ext(&file).map(|e| if e == "jpg" { "jpeg" } else { e }).ok_or("image not found")?;
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    Ok(format!("data:image/{kind};base64,{}", STANDARD.encode(bytes)))
}

// attached images are named by content, so attaching the same one twice stores it once
#[tauri::command(async)]
fn upload(data: String) -> Result<Value, JobError> {
    let bad = || JobError::from("Only PNG, JPEG or WebP images can be pasted.");
    let (ext, b64) = data.strip_prefix("data:image/").and_then(|d| d.split_once(";base64,")).ok_or_else(bad)?;
    if !["png", "jpeg", "webp"].contains(&ext) {
        return Err(bad());
    }
    let bytes = STANDARD.decode(b64).map_err(|_| bad())?;
    if bytes.len() > MAX_UPLOAD {
        return Err("Image is too large (20 MB max).".into());
    }
    let mut hash = DefaultHasher::new();
    bytes.hash(&mut hash);
    let name = format!("pasted-{:016x}.{ext}", hash.finish());
    let dir = out_dir().join("attachments");
    fs::create_dir_all(&dir).and_then(|_| fs::write(dir.join(&name), &bytes)).map_err(save_error)?;
    Ok(json!({ "file": name }))
}

fn cancelled() -> std::sync::MutexGuard<'static, Vec<String>> {
    CANCELLED.lock().unwrap_or_else(|e| e.into_inner())
}

#[tauri::command(async)]
fn cancel(job: String) {
    cancelled().push(job);
}

/// What the user chose for a job: the engine, the instructions added to images, and the API settings.
#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct Setup {
    engine: Option<String>, // "codex" for the Codex helper, "api" for the user's key, anything else for the browser
    instructions: String,
    api: api::Options,
}

/// What is sent to make a picture. The editing tools (they set a label) word their own requests exactly,
/// so standing instructions stay out of those.
fn image_prompt(lead: &str, prompt: &str, instructions: &str, tool: bool) -> String {
    match instructions.trim() {
        // first, ahead of the request itself; the full stop keeps them apart where line breaks are lost
        first if !tool && !first.is_empty() => {
            let stop = if first.ends_with(['.', '!', '?', ':']) { "" } else { "." };
            format!("{first}{stop}\n\n{lead}{prompt}")
        }
        _ => format!("{lead}{prompt}"),
    }
}

fn run_job(prompt: String, refs: Vec<String>, edit: bool, label: Option<String>, job: Option<String>, setup: Setup) -> Result<Value, JobError> {
    if prompt.trim().is_empty() {
        return Err("prompt required".into());
    }
    if refs.len() > MAX_REFS {
        return Err(format!("up to {MAX_REFS} images can be attached").into());
    }
    if setup.instructions.chars().count() > MAX_INSTRUCTIONS {
        return Err("The image instructions in Settings are too long.".into());
    }
    let sources: Vec<PathBuf> = refs.iter().filter_map(|r| saved(r)).collect();
    if sources.len() != refs.len() || (edit && sources.is_empty()) {
        return Err("source image not found".into());
    }
    // every job is a new chat with its images attached, so an older version is edited exactly as it was
    let lead = if edit {
        "Edit this image: "
    } else if !sources.is_empty() {
        "Using the attached image as the reference for the product, create an image: "
    } else {
        "Create an image: "
    };
    let stop = || job.as_ref().is_some_and(|j| cancelled().contains(j));
    let sent = image_prompt(lead, &prompt, &setup.instructions, label.is_some());
    let made = match setup.engine.as_deref() {
        Some("codex") => codex::make_image(&sent, &sources, &stop),
        Some("api") => api::make_image(&sent, &sources, &setup.api, &stop),
        _ => chrome::make_image(&sent, &sources, &stop),
    };
    cancelled().retain(|j| Some(j) != job.as_ref());
    let (ext, bytes) = made?;
    let mut info = json!({ "prompt": prompt, "edit": edit, "refs": refs });
    if let Some(label) = label {
        info["label"] = json!(label); // short card text for the editing tools
    }
    keep_result(&ext, &bytes, info)
}

/// The new message by itself, for an engine whose chat already holds the rest of the conversation.
#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct Say {
    key: String, // names the conversation on screen
    message: String,
    attached: Vec<String>,
}

// one chat message. `prompt` and `refs` carry everything, for a chat new to this conversation; `say` is all that a
// chat which already holds it needs; `label` is what the user typed
fn run_chat(prompt: String, label: String, refs: Vec<String>, job: Option<String>, setup: Setup, say: Say) -> Result<Value, JobError> {
    if prompt.trim().is_empty() || prompt.len() > MAX_CHAT || say.message.len() > MAX_CHAT || say.key.len() > 80 {
        return Err("The message is empty or too long.".into());
    }
    let sources: Vec<PathBuf> = refs.iter().filter_map(|r| saved(r)).collect();
    let attached: Vec<PathBuf> = say.attached.iter().filter_map(|r| saved(r)).collect();
    if refs.len() > MAX_REFS || sources.len() != refs.len() || say.attached.len() > MAX_REFS || attached.len() != say.attached.len() {
        return Err("source image not found".into());
    }
    // without the short form nothing can be carried on, so everything is sent
    let key = if say.message.trim().is_empty() { String::new() } else { say.key };
    let talk = chrome::Talk { key, message: say.message, attached, full: prompt, pictures: sources };
    let stop = || job.as_ref().is_some_and(|j| cancelled().contains(j));
    let said = match setup.engine.as_deref() {
        Some("codex") => codex::chat(&talk, &stop).map(chrome::Reply::Text),
        // the API remembers nothing between requests, so it gets everything every time
        Some("api") => api::chat(&talk.full, &talk.pictures, &setup.api, &stop).map(chrome::Reply::Text),
        _ => chrome::chat(&talk, &stop),
    };
    cancelled().retain(|j| Some(j) != job.as_ref());
    match said? {
        chrome::Reply::Text(text) => Ok(json!({ "text": text })),
        // no prompt is stored: the words typed in a chat would not make this picture again on their own
        chrome::Reply::Picture(ext, bytes) => Ok(json!({ "image": keep_result(&ext, &bytes, json!({ "label": label, "refs": refs }))? })),
    }
}

#[tauri::command]
async fn chat(prompt: String, label: Option<String>, refs: Option<Vec<String>>, job: Option<String>, setup: Option<Setup>, say: Option<Say>) -> Result<Value, JobError> {
    background(move || run_chat(prompt, label.unwrap_or_default(), refs.unwrap_or_default(), job, setup.unwrap_or_default(), say.unwrap_or_default())).await
}

#[tauri::command]
async fn generate(
    prompt: String,
    refs: Option<Vec<String>>,
    edit: Option<bool>,
    label: Option<String>,
    job: Option<String>,
    setup: Option<Setup>,
) -> Result<Value, JobError> {
    background(move || run_job(prompt, refs.unwrap_or_default(), edit.unwrap_or(false), label, job, setup.unwrap_or_default())).await
}

// slow work goes off the thread that serves the window
async fn background<T: Send + 'static>(work: impl FnOnce() -> Result<T, JobError> + Send + 'static) -> Result<T, JobError> {
    tauri::async_runtime::spawn_blocking(work).await.map_err(|e| JobError::from(e.to_string()))?
}

#[tauri::command]
async fn close_browser() -> Result<bool, JobError> {
    background(|| Ok(chrome::close_idle())).await
}

#[tauri::command]
async fn browser_show() -> Result<(), JobError> {
    background(chrome::show).await
}

#[tauri::command]
async fn browser_status() -> Result<bool, JobError> {
    background(chrome::signed_in).await
}

#[tauri::command]
async fn flush_slots() -> Result<String, JobError> {
    background(chrome::flush).await
}

// archives the chat kept in Codex: all of it for Flush, or only one from an earlier day
#[tauri::command]
async fn codex_flush(stale_only: bool) -> Result<bool, JobError> {
    background(move || codex::flush(stale_only)).await
}

#[tauri::command]
async fn codex_status() -> Result<Value, JobError> {
    background(codex::account).await
}

#[tauri::command]
async fn codex_logout() -> Result<(), JobError> {
    background(codex::sign_out).await
}

// the key itself only goes in; the page gets back its last four characters at most
#[tauri::command]
async fn api_key_status() -> Result<Option<String>, JobError> {
    background(api::key_ending).await
}

#[tauri::command]
async fn api_key_save(key: String) -> Result<String, JobError> {
    background(move || api::save_key(&key)).await
}

#[tauri::command]
async fn api_key_remove() -> Result<(), JobError> {
    background(api::remove_key).await
}

#[tauri::command]
async fn api_key_check() -> Result<(), JobError> {
    background(api::check).await
}

#[tauri::command]
async fn codex_login() -> Result<(), JobError> {
    background(codex::sign_in).await
}

// takes a card off the grid by moving its files to out/removed, so nothing is lost for good
#[tauri::command(async)]
fn discard(file: String) -> Result<(), JobError> {
    let dir = out_dir();
    let source = saved(&file).filter(|p| p.parent() == Some(dir.as_path())).ok_or("image not found")?;
    let bin = dir.join("removed");
    let fail = |e: std::io::Error| JobError::from(format!("Could not remove the image: {e}"));
    fs::create_dir_all(&bin).map_err(fail)?;
    fs::rename(source, bin.join(&file)).map_err(fail)?;
    let info = dir.join(format!("{file}.json"));
    if info.is_file() {
        fs::rename(info, bin.join(format!("{file}.json"))).map_err(fail)?;
    }
    Ok(())
}

fn main() {
    adopt_old_names(&data_base()); // before anything opens the folders
    tauri::Builder::default()
        // a second copy would type into ChatGPT at the same time
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.set_focus();
            }
        }))
        .register_uri_scheme_protocol("out", |_ctx, request| {
            let name = request.uri().path().trim_start_matches('/');
            let found = saved(name).and_then(|p| fs::read(p).ok());
            let response = match found {
                Some(bytes) => Response::builder()
                    .header("Content-Type", format!("image/{}", image_ext(name).unwrap_or("png")))
                    .body(bytes),
                None => Response::builder().status(404).body(Vec::new()),
            };
            response.expect("valid response")
        })
        // setup runs only in the first copy of the app, so nothing in use gets forgotten
        .setup(|_| {
            forget_unsent(&out_dir());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![history, upload, generate, cancel, discard, read_image, codex_status, codex_login, codex_logout, codex_flush, api_key_status, api_key_save, api_key_remove, api_key_check, flush_slots, close_browser, browser_show, browser_status, chat])
        .build(tauri::generate_context!())
        .expect("failed to start AdRush")
        .run(|_, event| {
            // the ChatGPT browser belongs to the app, so it goes when the app does
            if let tauri::RunEvent::Exit = event {
                chrome::close();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_its_folder_from_where_it_runs() {
        assert!(root().join("codex").join(program_name("codex")).is_file(), "the source folder, found from the test program");
        assert_eq!(out_dir(), root().join("out"));
    }

    #[cfg(unix)] // AppImages are Linux only, and these paths have no drive letter
    #[test]
    fn an_appimage_keeps_pictures_outside_itself() {
        let (root, data) = (Path::new("/tmp/.mount_x"), Path::new("/home/u/data"));
        assert_eq!(pictures(root, Some(root), data), data.join("out"));
        for other in [None, Some(Path::new("/tmp/.mount_y")), Some(Path::new(""))] {
            assert_eq!(pictures(root, other, data), root.join("out"));
        }
    }

    #[test]
    fn a_mac_app_keeps_pictures_outside_itself() {
        let (root, data) = (Path::new("/Applications/AdRush.app/Contents/Resources"), Path::new("/Users/u/data"));
        assert_eq!(pictures(root, None, data), data.join("out"));
    }

    #[test]
    fn folders_under_the_old_name_carry_over_once() {
        let base = std::env::temp_dir().join(format!("adrush-adopt-{}", std::process::id()));
        fs::create_dir_all(base.join("image-grid")).unwrap();
        fs::create_dir_all(base.join("adrush")).unwrap(); // an empty one does not get in the way
        fs::write(base.join("image-grid").join("chats.json"), "kept").unwrap();
        adopt_old_names(&base);
        assert_eq!(fs::read_to_string(base.join("adrush").join("chats.json")).unwrap(), "kept");
        assert!(!base.join("image-grid").exists());
        fs::create_dir_all(base.join("image-grid")).unwrap();
        adopt_old_names(&base);
        assert!(base.join("image-grid").exists() && base.join("adrush").join("chats.json").is_file(), "nothing is replaced");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn only_saved_images_are_reachable() {
        for bad in ["../server.mjs", "..\\server.mjs", "C:x.png", "a/b.png", "missing.png", "x.png.json"] {
            assert!(saved(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn discarded_images_leave_the_grid_but_survive() {
        let name = "test-discard.png";
        save(name, b"x", &json!({})).unwrap();
        discard(name.into()).unwrap();
        assert!(!out_dir().join(name).exists());
        assert!(saved(name).is_some_and(|p| p.parent().unwrap().ends_with("removed")));
        assert!(discard(name.into()).is_err());
        for f in [name.to_string(), format!("{name}.json")] {
            fs::remove_file(out_dir().join("removed").join(f)).unwrap();
        }
    }

    #[test]
    fn unsent_attachments_are_forgotten() {
        let dir = std::env::temp_dir().join(format!("adrush-test-{}", std::process::id()));
        let (attachments, removed) = (dir.join("attachments"), dir.join("removed"));
        fs::create_dir_all(&attachments).unwrap();
        fs::create_dir_all(&removed).unwrap();
        for name in ["sent.png", "sent-then-removed.png", "unsent.png"] {
            fs::write(attachments.join(name), b"x").unwrap();
        }
        fs::write(dir.join("a.png.json"), r#"{"refs":["sent.png"]}"#).unwrap();
        fs::write(removed.join("b.png.json"), r#"{"refs":["sent-then-removed.png"]}"#).unwrap();
        forget_unsent(&dir);
        assert!(attachments.join("sent.png").exists());
        assert!(attachments.join("sent-then-removed.png").exists());
        assert!(!attachments.join("unsent.png").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tools_can_read_a_saved_picture() {
        let name = "test-read.jpg";
        save(name, b"abc", &json!({})).unwrap();
        assert_eq!(read_image(name.into()).unwrap(), "data:image/jpeg;base64,YWJj");
        for f in [name.to_string(), format!("{name}.json")] {
            fs::remove_file(out_dir().join(f)).unwrap();
        }
    }

    #[test]
    fn rejects_non_images_and_empty_jobs() {
        assert!(upload("data:text/html;base64,aGk=".into()).is_err());
        assert!(upload("data:image/png;base64,***".into()).is_err());
        assert!(read_image("../server.mjs".into()).is_err());
        assert!(run_job("  ".into(), vec![], false, None, None, Setup::default()).is_err());
        assert!(run_job("x".into(), vec!["nope.png".into()], false, None, None, Setup::default()).is_err());
        assert!(run_job("x".into(), vec![], true, None, None, Setup::default()).is_err());
        let wordy = Setup { instructions: "a".repeat(MAX_INSTRUCTIONS + 1), ..Setup::default() };
        assert!(run_job("x".into(), vec![], false, None, None, wordy).unwrap_err().error.contains("too long"));
    }

    #[test]
    fn instructions_join_new_images_but_not_tool_edits() {
        assert_eq!(image_prompt("Create an image: ", "a", " warm light ", false), "warm light.\n\nCreate an image: a");
        assert_eq!(image_prompt("Create an image: ", "a", "Warm light.", false), "Warm light.\n\nCreate an image: a");
        assert_eq!(image_prompt("Create an image: ", "a", "  ", false), "Create an image: a");
        assert_eq!(image_prompt("Edit this image: ", "a", "warm light", true), "Edit this image: a");
    }

    // the page sends these names; a mismatch would silently fall back to the defaults
    #[test]
    fn reads_the_settings_the_page_sends() {
        let setup: Setup = serde_json::from_value(json!({ "engine": "api", "instructions": "x", "api": { "imageModel": "m", "quality": "low", "chatModel": "c" } })).unwrap();
        assert_eq!((setup.engine.as_deref(), setup.instructions.as_str()), (Some("api"), "x"));
        assert!(format!("{:?}", setup.api).contains(r#"image_model: "m", quality: "low", chat_model: "c""#));
    }

    #[test]
    fn a_stopped_job_never_reaches_any_engine() {
        assert!(run_chat("  ".into(), "x".into(), vec![], None, Setup::default(), Say::default()).is_err());
        assert!(run_chat("x".into(), "x".into(), vec!["nope.png".into()], None, Setup::default(), Say::default()).is_err());
        let unknown = Say { attached: vec!["nope.png".into()], ..Say::default() };
        assert!(run_chat("x".into(), "x".into(), vec![], None, Setup::default(), unknown).is_err());
        for engine in [None, Some("codex".to_string()), Some("api".to_string())] {
            let setup = Setup { engine, ..Setup::default() };
            cancel("test-chat".into());
            let result = run_chat("x".into(), "x".into(), vec![], Some("test-chat".into()), setup.clone(), Say::default());
            assert_eq!(result.unwrap_err().error, "Stopped.");
            cancel("test-job".into());
            let result = run_job("x".into(), vec![], false, None, Some("test-job".into()), setup);
            assert_eq!(result.unwrap_err().error, "Stopped.");
        }
        assert!(cancelled().is_empty());
    }
}
