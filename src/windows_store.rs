//! Antigravity uses a UTF-8 generic credential. Keep ag's own entries in
//! separate user-bound DPAPI files, since the index can exceed 2560 bytes.
use crate::util;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::PathBuf,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{ERROR_NOT_FOUND, LocalFree},
    Security::{Credentials::*, Cryptography::*},
};

fn active_target() -> Vec<u16> {
    let mut name = format!("{}:{}", super::ACTIVE_SERVICE, super::ACTIVE_USER);
    #[cfg(test)]
    if std::env::var_os("AG_TEST_CHILD").is_some() {
        name = format!("agswitch-test-{}", std::process::id());
    }
    name.push('\0');
    name.encode_utf16().collect()
}
fn path(user: &str) -> PathBuf {
    let hash = Sha256::digest(user.as_bytes());
    let name: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    util::data_dir().join("vault").join(name)
}

// AuthLogout removes this zero-byte flag. Without it the desktop ignores
// even a valid unified credential on restart, including during rollback.
fn session_marker() -> PathBuf {
    util::home_dir().join(".gemini/antigravity-unified-session")
}

fn ensure_marker() -> Result<bool> {
    let marker = session_marker();
    fs::create_dir_all(marker.parent().unwrap())?;
    match fs::File::create_new(&marker) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && marker.is_file() => Ok(false),
        Err(e) => Err(e).context("creating Antigravity unified-session marker"),
    }
}

fn remove_marker() -> Result<()> {
    let marker = session_marker();
    match fs::symlink_metadata(&marker) {
        Ok(meta) if meta.is_file() && meta.len() == 0 => fs::remove_file(marker)?,
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    Ok(())
}

fn protect(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into()?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // DPAPI allocates the output on success. Copy before releasing it.
    unsafe {
        let ok = if encrypt {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error()).context("Windows DPAPI");
        }
        let data = if out.cbData == 0 {
            vec![]
        } else {
            std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec()
        };
        LocalFree(out.pbData.cast());
        Ok(data)
    }
}

fn missing(err: io::Error) -> Result<Option<String>> {
    if err.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
        Ok(None)
    } else {
        Err(err.into())
    }
}

pub fn get(service: &str, user: &str) -> Result<Option<String>> {
    if service == super::VAULT_SERVICE {
        return match fs::read(path(user)) {
            Ok(bytes) => Ok(Some(String::from_utf8(protect(&bytes, false)?)?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        };
    }
    let mut cred = null_mut();
    unsafe {
        if CredReadW(active_target().as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred) == 0 {
            return missing(io::Error::last_os_error());
        }
        let len = (*cred).CredentialBlobSize as usize;
        let data = if len == 0 {
            vec![]
        } else {
            std::slice::from_raw_parts((*cred).CredentialBlob, len).to_vec()
        };
        CredFree(cred.cast());
        Ok(Some(String::from_utf8(data)?))
    }
}

pub fn set(service: &str, user: &str, text: &str) -> Result<()> {
    if service == super::VAULT_SERVICE {
        return util::write_atomic(&path(user), &protect(text.as_bytes(), true)?, 0o600);
    }
    let mut value: serde_json::Value = serde_json::from_str(text)?;
    value["unified"] = true.into();
    let mut bytes = serde_json::to_vec(&value)?;
    ensure!(
        bytes.len() <= CRED_MAX_CREDENTIAL_BLOB_SIZE as usize,
        "Antigravity credential exceeds the Windows Credential Manager size limit"
    );
    let mut target = active_target();
    let mut username: Vec<_> = user.encode_utf16().chain([0]).collect();
    let cred = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_mut_ptr(),
        UserName: username.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        CredentialBlob: bytes.as_mut_ptr(),
        CredentialBlobSize: bytes.len() as u32,
        ..Default::default()
    };
    let created = ensure_marker()?;
    if unsafe { CredWriteW(&cred, 0) } == 0 {
        let error = io::Error::last_os_error();
        if created {
            remove_marker()?;
        }
        return Err(error.into());
    }
    Ok(())
}

pub fn delete(service: &str, user: &str) -> Result<()> {
    if service == super::VAULT_SERVICE {
        return match fs::remove_file(path(user)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        };
    }
    if unsafe { CredDeleteW(active_target().as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
        missing(io::Error::last_os_error())?;
    }
    remove_marker()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dpapi_roundtrip_large_index_and_reject_corruption() {
        let text = "private account".repeat(500);
        let mut bytes = protect(text.as_bytes(), true).unwrap();
        assert!(!bytes.windows(7).any(|w| w == b"private"));
        assert_eq!(protect(&bytes, false).unwrap(), text.as_bytes());
        bytes.truncate(bytes.len() / 2);
        assert!(protect(&bytes, false).is_err());
    }
}
