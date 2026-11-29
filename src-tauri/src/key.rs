// Keeps the OpenAI API key in Windows Credential Manager, where Windows encrypts it for this user only.
// shortcut: Windows only; use the Keychain or Secret Service when porting.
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

#[cfg(not(windows))]
mod vault {
    use super::JobError;
    pub fn save(_: &str, _: &str) -> Result<(), JobError> {
        Err("Saving an API key works only on Windows for now.".into())
    }
    pub fn load(_: &str) -> Result<Option<String>, JobError> {
        Ok(None)
    }
    pub fn delete(_: &str) -> Result<(), JobError> {
        Ok(())
    }
}

pub use vault::{delete, load, save};

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    // uses its own entry, so a real saved key is never touched
    #[test]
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
