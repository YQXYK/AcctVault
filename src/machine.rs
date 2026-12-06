use anyhow::{Context, Result};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use winreg::enums::HKEY_LOCAL_MACHINE;
use winreg::RegKey;

fn machine_guid() -> Result<String> {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let key = hklm
        .open_subkey("SOFTWARE\\Microsoft\\Cryptography")
        .context("cannot open Cryptography registry key")?;
    key.get_value::<String, _>("MachineGuid")
        .context("cannot read MachineGuid")
}

/// Stable identifier for this Windows installation.
pub fn machine_id() -> Result<String> {
    machine_guid()
}

fn as_blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    }
}

fn take_blob(blob: &CRYPT_INTEGER_BLOB) -> Vec<u8> {
    if blob.pbData.is_null() || blob.cbData == 0 {
        return Vec::new();
    }
    let slice = unsafe { std::slice::from_raw_parts(blob.pbData, blob.cbData as usize) };
    slice.to_vec()
}

fn free_blob(blob: &CRYPT_INTEGER_BLOB) {
    if !blob.pbData.is_null() {
        unsafe {
            let _ = LocalFree(HLOCAL(blob.pbData as *mut core::ffi::c_void));
        }
    }
}

/// Seals `data` to this machine. The blob cannot be opened on another PC.
pub fn protect_for_machine(data: &[u8]) -> Result<Vec<u8>> {
    let entropy = machine_id()?.into_bytes();
    let input = as_blob(data);
    let entropy_blob = as_blob(&entropy);
    let mut output = CRYPT_INTEGER_BLOB::default();

    unsafe {
        CryptProtectData(
            &input,
            PCWSTR::null(),
            Some(&entropy_blob),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .context("DPAPI protect failed")?;
    }
    let sealed = take_blob(&output);
    free_blob(&output);
    if sealed.is_empty() {
        anyhow::bail!("DPAPI produced an empty blob");
    }
    Ok(sealed)
}

pub fn unprotect_for_machine(sealed: &[u8]) -> Result<Vec<u8>> {
    let entropy = machine_id()?.into_bytes();
    let input = as_blob(sealed);
    let entropy_blob = as_blob(&entropy);
    let mut output = CRYPT_INTEGER_BLOB::default();

    unsafe {
        CryptUnprotectData(
            &input,
            None,
            Some(&entropy_blob),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .context("DPAPI unprotect failed: this blob belongs to another machine")?;
    }
    let opened = take_blob(&output);
    free_blob(&output);
    Ok(opened)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seals_and_reopens_on_this_machine() {
        let secret = b"machine share bytes";
        let sealed = protect_for_machine(secret).unwrap();
        assert_ne!(sealed, secret);
        assert_eq!(unprotect_for_machine(&sealed).unwrap(), secret);
    }
}
