use anyhow::{Context, Result};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use winreg::enums::HKEY_LOCAL_MACHINE;
use winreg::RegKey;

const TPM_PREFIX: &[u8; 4] = b"TPM1";

mod tpm {
    use anyhow::{bail, Context, Result};
    use windows::core::{w, PCWSTR};
    use windows::Win32::Security::Cryptography::{
        CERT_KEY_SPEC, MS_PLATFORM_KEY_STORAGE_PROVIDER, NCRYPT_FLAGS, NCRYPT_KEY_HANDLE,
        NCRYPT_LENGTH_PROPERTY, NCRYPT_PAD_PKCS1_FLAG, NCRYPT_PROV_HANDLE, NCRYPT_RSA_ALGORITHM,
        NCryptCreatePersistedKey, NCryptDecrypt, NCryptEncrypt, NCryptFinalizeKey,
        NCryptFreeObject, NCryptOpenKey, NCryptOpenStorageProvider, NCryptSetProperty,
    };

    const KEY_NAME: PCWSTR = w!("AcctVault-MachineShare-v1");

    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn guard() -> std::sync::MutexGuard<'static, ()> {
        LOCK.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub fn available() -> bool {
        let _guard = guard();
        unsafe {
            let mut provider = NCRYPT_PROV_HANDLE(0);
            if NCryptOpenStorageProvider(&mut provider, MS_PLATFORM_KEY_STORAGE_PROVIDER, 0).is_err()
            {
                return false;
            }
            let _ = NCryptFreeObject(provider);
            true
        }
    }

    fn open_provider() -> Result<NCRYPT_PROV_HANDLE> {
        let mut provider = NCRYPT_PROV_HANDLE(0);
        unsafe {
            NCryptOpenStorageProvider(&mut provider, MS_PLATFORM_KEY_STORAGE_PROVIDER, 0)
                .context("cannot open TPM key storage provider")?;
        }
        Ok(provider)
    }

    fn open_existing_key(provider: NCRYPT_PROV_HANDLE) -> Result<NCRYPT_KEY_HANDLE> {
        let mut key = NCRYPT_KEY_HANDLE(0);
        unsafe {
            NCryptOpenKey(provider, &mut key, KEY_NAME, CERT_KEY_SPEC(0), NCRYPT_FLAGS(0))
                .context("TPM machine key is missing")?;
        }
        Ok(key)
    }

    fn open_or_create_key(provider: NCRYPT_PROV_HANDLE) -> Result<NCRYPT_KEY_HANDLE> {
        if let Ok(key) = open_existing_key(provider) {
            return Ok(key);
        }
        let mut key = NCRYPT_KEY_HANDLE(0);
        unsafe {
            NCryptCreatePersistedKey(
                provider,
                &mut key,
                NCRYPT_RSA_ALGORITHM,
                KEY_NAME,
                CERT_KEY_SPEC(0),
                NCRYPT_FLAGS(0),
            )
            .context("cannot create TPM machine key")?;
            let bits: u32 = 2048;
            if let Err(error) =
                NCryptSetProperty(key, NCRYPT_LENGTH_PROPERTY, &bits.to_ne_bytes(), NCRYPT_FLAGS(0))
            {
                let _ = NCryptFreeObject(key);
                return Err(error).context("cannot set TPM key size");
            }
            if let Err(error) = NCryptFinalizeKey(key, NCRYPT_FLAGS(0)) {
                let _ = NCryptFreeObject(key);
                return Err(error).context("cannot finalize TPM machine key");
            }
        }
        Ok(key)
    }

    fn encrypt(key: NCRYPT_KEY_HANDLE, data: &[u8]) -> Result<Vec<u8>> {
        // Some TPM providers reject the "NULL output to query the size" form,
        // so allocate the maximum RSA-4096 block up front and truncate.
        // PKCS#1 v1.5 is used because some TPM KSPs reject OAEP for
        // non-exportable keys; the payload is a random 32-byte share.
        let mut out = vec![0u8; 512];
        let mut needed = out.len() as u32;
        unsafe {
            NCryptEncrypt(
                key,
                Some(data),
                None,
                Some(out.as_mut_slice()),
                &mut needed,
                NCRYPT_PAD_PKCS1_FLAG,
            )
            .context("TPM encrypt")?;
        }
        out.truncate(needed as usize);
        Ok(out)
    }

    fn decrypt(key: NCRYPT_KEY_HANDLE, blob: &[u8]) -> Result<Vec<u8>> {
        let mut out = vec![0u8; 512];
        let mut needed = out.len() as u32;
        unsafe {
            NCryptDecrypt(
                key,
                Some(blob),
                None,
                Some(out.as_mut_slice()),
                &mut needed,
                NCRYPT_PAD_PKCS1_FLAG,
            )
            .context("TPM decrypt")?;
        }
        out.truncate(needed as usize);
        Ok(out)
    }

    pub fn protect(data: &[u8]) -> Result<Vec<u8>> {
        let _guard = guard();
        let provider = open_provider()?;
        let key = match open_or_create_key(provider) {
            Ok(key) => key,
            Err(error) => {
                unsafe {
                    let _ = NCryptFreeObject(provider);
                }
                return Err(error);
            }
        };
        let result = encrypt(key, data).and_then(|blob| {
            if decrypt(key, &blob)? != data {
                bail!("TPM self-test mismatch");
            }
            Ok(blob)
        });
        unsafe {
            let _ = NCryptFreeObject(key);
            let _ = NCryptFreeObject(provider);
        }
        result
    }

    pub fn unprotect(blob: &[u8]) -> Result<Vec<u8>> {
        let _guard = guard();
        let provider = open_provider()?;
        let key = match open_existing_key(provider) {
            Ok(key) => key,
            Err(error) => {
                unsafe {
                    let _ = NCryptFreeObject(provider);
                }
                return Err(error);
            }
        };
        let result = decrypt(key, blob);
        unsafe {
            let _ = NCryptFreeObject(key);
            let _ = NCryptFreeObject(provider);
        }
        result
    }
}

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

/// Seals `data` to this machine. Uses a non-exportable TPM key when the
/// platform provider is available, otherwise falls back to DPAPI.
pub fn protect_for_machine(data: &[u8]) -> Result<Vec<u8>> {
    if tpm::available() {
        match tpm::protect(data) {
            Ok(blob) => {
                let mut out = Vec::with_capacity(TPM_PREFIX.len() + blob.len());
                out.extend_from_slice(TPM_PREFIX);
                out.extend_from_slice(&blob);
                return Ok(out);
            }
            Err(error) => {
                log::warn!("TPM sealing unavailable, falling back to DPAPI: {error}");
            }
        }
    }
    dpapi_protect(data)
}

pub fn unprotect_for_machine(sealed: &[u8]) -> Result<Vec<u8>> {
    if let Some(blob) = sealed.strip_prefix(TPM_PREFIX) {
        return tpm::unprotect(blob)
            .context("TPM unseal failed: this share requires the original TPM");
    }
    dpapi_unprotect(sealed)
}

pub fn is_tpm_sealed(blob: &[u8]) -> bool {
    blob.starts_with(TPM_PREFIX)
}

fn dpapi_protect(data: &[u8]) -> Result<Vec<u8>> {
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

fn dpapi_unprotect(sealed: &[u8]) -> Result<Vec<u8>> {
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

    #[test]
    fn tpm_roundtrip_when_available() {
        if !tpm::available() {
            return;
        }
        let secret = b"tpm machine share bytes";
        let Ok(sealed) = tpm::protect(secret) else {
            // Some TPM configurations expose the provider but reject key
            // creation; protect_for_machine falls back to DPAPI in that case.
            return;
        };
        assert_ne!(sealed, secret);
        assert_eq!(tpm::unprotect(&sealed).unwrap(), secret);
    }

    #[test]
    fn tpm_blob_is_tagged() {
        if !tpm::available() || tpm::protect(b"probe").is_err() {
            return;
        }
        let sealed = protect_for_machine(b"tagged").unwrap();
        assert!(sealed.starts_with(TPM_PREFIX));
        assert_eq!(unprotect_for_machine(&sealed).unwrap(), b"tagged");
    }
}
