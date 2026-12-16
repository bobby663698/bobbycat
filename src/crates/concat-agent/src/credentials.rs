//! Windows Credential Manager backing for keys entered in the desktop editor.

const PREFIX: &str = "BobbyCat/Model/";

fn target(reference: &str) -> Option<Vec<u16>> {
    let id = reference.strip_prefix(PREFIX)?;
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return None;
    }
    Some(reference.encode_utf16().chain([0]).collect())
}

pub(super) fn read(reference: &str) -> Option<String> {
    use std::ptr::null_mut;
    use windows_sys::Win32::Security::Credentials::{CredFree, CredReadW, CRED_TYPE_GENERIC};

    let target = target(reference)?;
    let mut credential = null_mut();
    // SAFETY: the target is NUL terminated; the Windows API owns the result.
    if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) } == 0 {
        return None;
    }
    if credential.is_null() {
        return None;
    }
    // SAFETY: the returned structure and blob remain valid until CredFree.
    let key = unsafe {
        let blob = (*credential).CredentialBlob;
        let length = (*credential).CredentialBlobSize as usize;
        let key = (!blob.is_null() && length > 0)
            .then(|| std::slice::from_raw_parts(blob, length))
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .map(str::to_owned);
        CredFree(credential.cast());
        key
    };
    key
}

pub(super) fn write(key: &str) -> std::io::Result<String> {
    use windows_sys::Win32::Security::Credentials::{
        CREDENTIALW, CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
        CredWriteW,
    };

    if key.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let reference = format!("{PREFIX}{}", super::config::nonce());
    let mut target = target(&reference).expect("the application creates the reference");
    let mut user: Vec<u16> = "BobbyCat".encode_utf16().chain([0]).collect();
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_mut_ptr(),
        CredentialBlobSize: key.len() as u32,
        CredentialBlob: key.as_ptr().cast_mut(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        UserName: user.as_mut_ptr(),
        ..Default::default()
    };
    // SAFETY: all referenced buffers outlive this call. CredWriteW copies
    // them into storage and does not modify the input credential.
    if unsafe { CredWriteW(&credential, 0) } != 0 {
        Ok(reference)
    } else {
        Err(std::io::Error::last_os_error())
    }
}

pub(super) fn remove(reference: &str) {
    use windows_sys::Win32::Security::Credentials::{CredDeleteW, CRED_TYPE_GENERIC};

    if let Some(target) = target(reference) {
        // SAFETY: the target is NUL terminated and belongs to this application.
        unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
    }
}
