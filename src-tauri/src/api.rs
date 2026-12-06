// Makes images and chat replies with the user's own OpenAI API key, billed by OpenAI apart from the ChatGPT plan.
// The system's curl does the network work, so no HTTP library is added. The key reaches it over stdin,
// never on the command line, which other programs can see, and is never handed back to the page.
use crate::{chrome::JobError, codex, key};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const BASE: &str = "https://api.openai.com/v1/";
const CHECK: Duration = Duration::from_secs(30);
const REPLY: Duration = Duration::from_secs(180);
const JOB: Duration = Duration::from_secs(600);

/// What the Settings window chose; an empty value means the default.
#[derive(Deserialize, Default, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct Options {
    image_model: String,
    quality: String,
    chat_model: String,
}

// shortcut: the model names offered in ui/index.html and these defaults need updating when OpenAI retires them.
fn model<'a>(chosen: &'a str, default: &'a str) -> Result<&'a str, JobError> {
    let name = if chosen.is_empty() { default } else { chosen };
    if name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || ".-".contains(c)) {
        return Err("That model name is not valid. Pick one in Settings.".into());
    }
    Ok(name)
}

/// Only something shaped like a key is stored or sent, so nothing else can slip into curl's settings.
fn clean_key(text: &str) -> Result<&str, JobError> {
    let key = text.trim();
    let shaped = key.starts_with("sk-") && (20..=500).contains(&key.len()) && key.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c));
    shaped.then_some(key).ok_or_else(|| "That is not an OpenAI API key. It starts with sk-.".into())
}

fn ending(key: &str) -> String {
    key[key.len().saturating_sub(4)..].to_string()
}

fn saved_key() -> Result<String, JobError> {
    key::load(key::NAME)?.ok_or_else(|| "No OpenAI API key is saved. Add one in Settings, then Resend.".into())
}

/// The last four characters of the saved key, so the user can tell which one it is.
pub fn key_ending() -> Result<Option<String>, JobError> {
    Ok(key::load(key::NAME)?.map(|k| ending(&k)))
}

pub fn save_key(text: &str) -> Result<String, JobError> {
    let key = clean_key(text)?;
    key::save(key::NAME, key)?;
    Ok(ending(key))
}

pub fn remove_key() -> Result<(), JobError> {
    key::delete(key::NAME)
}

/// Asks OpenAI for its model list, which costs nothing, to see whether the key works.
pub fn check() -> Result<(), JobError> {
    send(&saved_key()?, "models", &[], CHECK, &|| false).map(|_| ())
}

/// A value inside quotes in a curl settings file.
fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\0' => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// curl's settings for one request. `extra` holds (setting, value) pairs for what is being sent.
fn settings(key: &str, path: &str, extra: &[(&str, String)], limit: Duration) -> String {
    let mut text = format!(
        "url = {}\nheader = {}\nsilent\nshow-error\nmax-time = {}\nwrite-out = \"\\n%{{http_code}}\"\n",
        quoted(&format!("{BASE}{path}")),
        quoted(&format!("Authorization: Bearer {key}")),
        limit.as_secs()
    );
    for (name, value) in extra {
        text.push_str(&format!("{name} = {}\n", quoted(value)));
    }
    text
}

/// What OpenAI's answer means: the JSON of a success, or why there is none.
fn answer(output: &[u8]) -> Result<Value, JobError> {
    let split = output.iter().rposition(|b| *b == b'\n').unwrap_or(0);
    let status: u16 = std::str::from_utf8(&output[split..]).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    let body: Value = serde_json::from_slice(&output[..split]).unwrap_or(Value::Null);
    if status == 200 && !body.is_null() {
        return Ok(body);
    }
    if status == 401 {
        return Err("OpenAI rejected the API key. Check it in Settings, then Resend.".into());
    }
    let said: String = body["error"]["message"].as_str().unwrap_or("").chars().take(300).collect();
    let code = body["error"]["code"].as_str().unwrap_or("");
    let limit = status == 429 || ["insufficient_quota", "billing_hard_limit_reached"].contains(&code);
    let error = if said.is_empty() { format!("OpenAI gave error {status}.") } else { format!("OpenAI API{}: {said}", if limit { " limit" } else { "" }) };
    Err(JobError { error, limit })
}

/// Runs one request, ending it at once if the user presses Stop.
fn send(key: &str, path: &str, extra: &[(&str, String)], limit: Duration, stop: &dyn Fn() -> bool) -> Result<Value, JobError> {
    if stop() {
        return Err("Stopped.".into());
    }
    let program = match std::env::var_os("SystemRoot") {
        Some(root) => PathBuf::from(root).join("System32").join("curl.exe"), // not whatever "curl" is first on the PATH
        None => Some(PathBuf::from("/usr/bin/curl")).filter(|p| p.is_file()).unwrap_or_else(|| "curl".into()),
    };
    let mut command = Command::new(program);
    command.args(["--disable", "--config", "-"]); // --disable first: the user's own curl settings stay out
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000); // no console window
    let fail = |e: std::io::Error| JobError::from(format!("Could not reach OpenAI: {e}"));
    let mut child = command.spawn().map_err(fail)?;
    // dropping the pipe after writing tells curl the settings are complete
    child.stdin.take().expect("piped").write_all(settings(key, path, extra, limit).as_bytes()).map_err(fail)?;
    // read while it runs: a picture is far bigger than a pipe holds
    let mut stdout = child.stdout.take().expect("piped");
    let reader = std::thread::spawn(move || {
        let mut all = Vec::new();
        stdout.read_to_end(&mut all).map(|_| all)
    });
    let status = loop {
        if stop() {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Stopped.".into());
        }
        match child.try_wait().map_err(fail)? {
            Some(status) => break status,
            None => std::thread::sleep(Duration::from_millis(200)),
        }
    };
    let output = reader.join().map_err(|_| JobError::from("Could not read OpenAI's answer."))?.map_err(fail)?;
    if !status.success() {
        let mut why = String::new();
        let _ = child.stderr.take().expect("piped").read_to_string(&mut why);
        return Err(format!("Could not reach OpenAI: {}", why.trim()).into());
    }
    answer(&output)
}

/// The request body, on disk only while it is being sent: pictures make it too big for curl's settings.
struct Body(PathBuf);

impl Drop for Body {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn post(key: &str, path: &str, body: &Value, limit: Duration, stop: &dyn Fn() -> bool) -> Result<Value, JobError> {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let file = Body(std::env::temp_dir().join(format!("adrush-{}-{nanos}.json", std::process::id())));
    let mut new = std::fs::OpenOptions::new();
    new.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut new, 0o600); // the temp folder is shared with other users
    new.open(&file.0).and_then(|mut f| f.write_all(body.to_string().as_bytes())).map_err(|e| JobError::from(format!("Could not prepare the request: {e}")))?;
    let extra = [("header", "Content-Type: application/json".to_string()), ("data-binary", format!("@{}", file.0.display()))];
    send(key, path, &extra, limit, stop)
}

fn mime(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        _ => "image/jpeg",
    }
}

/// The multipart fields of an edit: the settings, then each picture.
fn edit_fields(prompt: &str, sources: &[PathBuf], model: &str, quality: &str) -> Vec<(&'static str, String)> {
    let text = [("model", model), ("prompt", prompt), ("quality", quality), ("size", "auto")];
    let mut fields: Vec<_> = text.iter().map(|(name, value)| ("form-string", format!("{name}={value}"))).collect();
    // forward slashes, and quotes so a comma or semicolon in a folder name stays part of the path
    fields.extend(sources.iter().map(|p| ("form", format!("image[]=@\"{}\";type={}", p.display().to_string().replace('\\', "/"), mime(p)))));
    fields
}

pub fn make_image(prompt: &str, sources: &[PathBuf], options: &Options, stop: &dyn Fn() -> bool) -> Result<(String, Vec<u8>), JobError> {
    if stop() {
        return Err("Stopped.".into());
    }
    let model = model(&options.image_model, "gpt-image-2.6-flare")?;
    let quality = ["low", "medium", "high"].into_iter().find(|q| *q == options.quality).unwrap_or("auto");
    let key = saved_key()?;
    let reply = if sources.is_empty() {
        let body = json!({ "model": model, "prompt": prompt, "quality": quality, "size": "auto" });
        post(&key, "images/generations", &body, JOB, stop)?
    } else {
        send(&key, "images/edits", &edit_fields(prompt, sources, model, quality), JOB, stop)?
    };
    picture(&reply)
}

fn picture(reply: &Value) -> Result<(String, Vec<u8>), JobError> {
    let data = reply["data"][0]["b64_json"].as_str().ok_or_else(|| JobError::from("OpenAI answered without an image."))?;
    let bytes = STANDARD.decode(data).map_err(|_| JobError::from("OpenAI's image could not be read."))?;
    let kind = codex::image_kind(&bytes).ok_or_else(|| JobError::from("OpenAI sent a file that is not a picture."))?;
    Ok((kind.to_string(), bytes))
}

/// A text reply. No image tool is offered, so a chat message cannot spend on pictures.
pub fn chat(prompt: &str, sources: &[PathBuf], options: &Options, stop: &dyn Fn() -> bool) -> Result<String, JobError> {
    if stop() {
        return Err("Stopped.".into());
    }
    let model = model(&options.chat_model, "gpt-6.2-sol")?;
    let key = saved_key()?;
    let mut content = vec![json!({ "type": "input_text", "text": prompt })];
    for path in sources {
        let bytes = std::fs::read(path).map_err(|e| JobError::from(format!("Could not read an attached image: {e}")))?;
        content.push(json!({ "type": "input_image", "image_url": format!("data:{};base64,{}", mime(path), STANDARD.encode(bytes)) }));
    }
    // store: false asks OpenAI not to keep the conversation for later retrieval
    let body = json!({ "model": model, "instructions": codex::CHAT_RULES, "input": [{ "role": "user", "content": content }], "store": false });
    text(&post(&key, "responses", &body, REPLY, stop)?)
}

fn text(reply: &Value) -> Result<String, JobError> {
    let parts = reply["output"].as_array().into_iter().flatten().filter(|item| item["type"] == "message");
    let said: Vec<&str> = parts
        .flat_map(|item| item["content"].as_array().into_iter().flatten())
        .filter_map(|part| part["text"].as_str().or_else(|| part["refusal"].as_str()))
        .collect();
    let said = said.join("\n\n").trim().to_string();
    if said.is_empty() {
        return Err("OpenAI answered without a reply.".into());
    }
    Ok(said)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_key_shaped_text_is_accepted() {
        assert_eq!(clean_key("  sk-proj-abcdefghij_KLMNOP-1234 \n").unwrap(), "sk-proj-abcdefghij_KLMNOP-1234");
        for bad in ["", "sk-short", "abcdefghijklmnopqrstuvwxyz", "sk-abcdefghijklmnop qrstuv", "sk-abcdefghijklmnop\"\nurl = x"] {
            assert!(clean_key(bad).is_err(), "{bad}");
        }
        assert_eq!(model("", "a-1").unwrap(), "a-1");
        assert!(model("a b", "a-1").is_err());
    }

    #[test]
    fn requests_cannot_add_settings_of_their_own() {
        let fields = edit_fields("say \"hi\"\nurl = \"http://evil\"", &[PathBuf::from("C:\\a b\\x.webp")], "m", "low");
        let written = settings("sk-test", "images/edits", &fields, JOB);
        assert_eq!(written.lines().filter(|line| line.starts_with("url = ")).count(), 1);
        assert!(written.contains(r#"form-string = "prompt=say \"hi\"\nurl = \"http://evil\"""#));
        assert!(written.contains(r#"form = "image[]=@\"C:/a b/x.webp\";type=image/webp""#));
    }

    #[test]
    fn reads_openai_answers() {
        assert_eq!(answer(b"{\"a\":1}\n200").unwrap()["a"], 1);
        assert!(answer(b"{\"error\":{\"message\":\"slow down\"}}\n429").unwrap_err().limit);
        let broke = answer(b"{\"error\":{\"message\":\"no\",\"code\":\"billing_hard_limit_reached\"}}\n400").unwrap_err();
        assert!(broke.limit && broke.error.ends_with("no"));
        assert!(answer(b"{\"error\":{\"message\":\"sk-1234\"}}\n401").unwrap_err().error.starts_with("OpenAI rejected the API key"));
        assert_eq!(answer(b"<html>\n502").unwrap_err().error, "OpenAI gave error 502.");
        let reply = json!({ "output": [{ "type": "reasoning" }, { "type": "message", "content": [{ "type": "output_text", "text": "Idea 1: A" }] }] });
        assert_eq!(text(&reply).unwrap(), "Idea 1: A");
        assert!(text(&json!({ "output": [] })).is_err());
        let (kind, _) = picture(&json!({ "data": [{ "b64_json": STANDARD.encode(b"\x89PNG\r\n") }] })).unwrap();
        assert_eq!(kind, "png");
        assert!(picture(&json!({ "data": [] })).is_err());
    }

    // runs the real curl with a made-up key: OpenAI refuses it, and nothing is billed
    #[test]
    #[ignore]
    fn real_curl_reaches_openai() {
        let refused = send("sk-not-a-real-key-000000000000", "models", &[], CHECK, &|| false).unwrap_err();
        assert!(refused.error.starts_with("OpenAI rejected the API key"), "{}", refused.error);
        let body = json!({ "model": "gpt-image-2.6-flare", "prompt": "x" });
        let refused = post("sk-not-a-real-key-000000000000", "images/generations", &body, CHECK, &|| false).unwrap_err();
        assert!(refused.error.starts_with("OpenAI rejected the API key"), "{}", refused.error);
        let picture = Path::new(env!("CARGO_MANIFEST_DIR")).join("icons").join("icon.ico");
        let refused = send("sk-not-a-real-key-000000000000", "images/edits", &edit_fields("x", &[picture], "m", "low"), CHECK, &|| false).unwrap_err();
        assert!(refused.error.starts_with("OpenAI rejected the API key"), "{}", refused.error);
    }
}
