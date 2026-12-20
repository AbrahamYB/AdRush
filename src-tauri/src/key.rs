// Keeps the OpenAI API key in the system's own password store, encrypted for this user only: Windows Credential
// Manager, on a Mac the Keychain, or on Linux the Secret Service (GNOME Keyring, KWallet) through libsecret's secret-tool.
use crate::chrome::JobError;

pub const NAME: &str = "AdRush OpenAI API key";

#[cfg(windows)]
mod vault {
    use super::JobError;
    use windows_sys::Win32::{
        Foundation::{GetLastError, ERROR_NOT_FOUND},
        Security::Credentials::{CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC},
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    fn failed(doing: &str) -> JobError {
        // read straight after the call that failed
        JobError::from(format!("Could not {doing} the API key (Windows error {}).", unsafe { GetLastError() }))
    }

    pub fn save(name: &str, key: &str) -> Result<(), JobError> {
        let (mut target, mut user) = (wide(name), wide("OpenAI"));
        let mut entry: CREDENTIALW = unsafe { std::mem::zeroed() };
        entry.Type = CRED_TYPE_GENERIC;
        entry.TargetName = target.as_mut_ptr();
        entry.UserName = user.as_mut_ptr();
        entry.CredentialBlobSize = key.len() as u32;
        entry.CredentialBlob = key.as_ptr().cast_mut(); // Windows only reads it
        entry.Persist = CRED_PERSIST_LOCAL_MACHINE; // stays on this PC
        if unsafe { CredWriteW(&entry, 0) } == 0 {
            return Err(failed("save"));
        }
        Ok(())
    }

    pub fn load(name: &str) -> Result<Option<String>, JobError> {
        let target = wide(name);
        let mut found: *mut CREDENTIALW = std::ptr::null_mut();
        if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut found) } == 0 {
            return match unsafe { GetLastError() } {
                ERROR_NOT_FOUND => Ok(None),
                _ => Err(failed("read")),
            };
        }
        // `found` is valid until CredFree, and its blob holds the bytes that were saved
        let key = unsafe {
            let entry = &*found;
            let bytes = if entry.CredentialBlob.is_null() { &[][..] } else { std::slice::from_raw_parts(entry.CredentialBlob, entry.CredentialBlobSize as usize) };
            let key = String::from_utf8(bytes.to_vec());
            CredFree(found.cast());
            key
        };
        key.map(Some).map_err(|_| "The saved API key cannot be read. Remove it in Settings and add it again.".into())
    }

    pub fn delete(name: &str) -> Result<(), JobError> {
        let target = wide(name);
        if unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 && unsafe { GetLastError() } != ERROR_NOT_FOUND {
            return Err(failed("remove"));
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod vault {
    use super::JobError;
    use std::{
        io::Write,
        process::{Command, Output, Stdio},
    };

    /// Runs secret-tool on the entry of this name. The key only ever goes through its input and output.
    fn run(action: &[&str], name: &str, input: &str) -> Result<Output, JobError> {
        let fail = |e: std::io::Error| JobError::from(format!("Could not reach the system keyring (is libsecret's secret-tool installed?): {e}"));
        let mut command = Command::new("secret-tool");
        command.args(action).args(["application", "adrush", "entry", name]);
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(fail)?;
        child.stdin.take().expect("piped").write_all(input.as_bytes()).map_err(fail)?;
        child.wait_with_output().map_err(fail)
    }

    fn failed(doing: &str, output: &Output) -> JobError {
        let why = String::from_utf8_lossy(&output.stderr);
        JobError::from(format!("Could not {doing} the API key in the system keyring: {}", why.trim()))
    }

    pub fn save(name: &str, key: &str) -> Result<(), JobError> {
        let output = run(&["store", "--label", name], name, key)?;
        output.status.success().then_some(()).ok_or_else(|| failed("save", &output))
    }

    pub fn load(name: &str) -> Result<Option<String>, JobError> {
        let output = run(&["lookup"], name, "")?;
        if !output.status.success() {
            // nothing saved is a silent failure; a real problem says why
            return if output.stderr.is_empty() { Ok(None) } else { Err(failed("read", &output)) };
        }
        let key = String::from_utf8(output.stdout).map_err(|_| JobError::from("The saved API key cannot be read. Remove it in Settings and add it again."))?;
        Ok(Some(key.trim_end().to_string()))
    }

    pub fn delete(name: &str) -> Result<(), JobError> {
        let output = run(&["clear"], name, "")?;
        (output.status.success() || output.stderr.is_empty()).then_some(()).ok_or_else(|| failed("remove", &output))
    }
}

#[cfg(target_os = "macos")]
mod vault {
    use super::JobError;
    use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};

    const NOT_FOUND: i32 = -25300; // errSecItemNotFound

    fn failed(doing: &str, why: security_framework::base::Error) -> JobError {
        JobError::from(format!("Could not {doing} the API key in the Keychain: {why}"))
    }

    pub fn save(name: &str, key: &str) -> Result<(), JobError> {
        set_generic_password(name, "OpenAI", key.as_bytes()).map_err(|e| failed("save", e))
    }

    pub fn load(name: &str) -> Result<Option<String>, JobError> {
        match get_generic_password(name, "OpenAI") {
            Ok(bytes) => String::from_utf8(bytes).map(Some).map_err(|_| "The saved API key cannot be read. Remove it in Settings and add it again.".into()),
            Err(e) if e.code() == NOT_FOUND => Ok(None),
            Err(e) => Err(failed("read", e)),
        }
    }

    pub fn delete(name: &str) -> Result<(), JobError> {
        match delete_generic_password(name, "OpenAI") {
            Err(e) if e.code() != NOT_FOUND => Err(failed("remove", e)),
            _ => Ok(()),
        }
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod vault {
    use super::JobError;
    pub fn save(_: &str, _: &str) -> Result<(), JobError> {
        Err("Saving an API key works only on Windows, Mac and Linux.".into())
    }
    pub fn load(_: &str) -> Result<Option<String>, JobError> {
        Ok(None)
    }
    pub fn delete(_: &str) -> Result<(), JobError> {
        Ok(())
    }
}

pub use vault::{delete, load, save};

#[cfg(all(test, any(windows, target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;

    // uses its own entry, so a real saved key is never touched; needs an unlocked keyring, so only on request
    #[test]
    #[ignore]
    fn a_key_is_saved_read_and_removed() {
        let name = format!("AdRush test {}", std::process::id());
        assert_eq!(load(&name).unwrap(), None);
        save(&name, "sk-made-up").unwrap();
        assert_eq!(load(&name).unwrap().as_deref(), Some("sk-made-up"));
        delete(&name).unwrap();
        assert_eq!(load(&name).unwrap(), None);
        delete(&name).unwrap();
    }
}
