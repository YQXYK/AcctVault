use std::fs;
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use chrono::{Local, SecondsFormat};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::crypto::aead;
use crate::crypto::kdf::{self, KdfCost};
use crate::crypto::shamir::{self, Share};
use crate::machine;

const MAGIC: &[u8; 6] = b"AVLT1\n";
const HEADER_VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("保险库文件不存在")]
    NotFound,
    #[error("密码或恢复码不正确")]
    WrongFactor,
    #[error("这台机器未登记，需要密码和恢复码同时输入")]
    MachineNotEnrolled,
    #[error("保险库文件已损坏")]
    Corrupt,
    #[error("机器份额无法在本机解封")]
    MachineBlobInvalid,
    #[error("{0}")]
    Other(String),
}

impl From<anyhow::Error> for VaultError {
    fn from(value: anyhow::Error) -> Self {
        VaultError::Other(value.to_string())
    }
}

#[derive(Clone, Copy)]
pub enum UnlockFactor<'a> {
    Password(&'a str),
    Recovery(&'a str),
    PasswordAndRecovery(&'a str, &'a str),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub platform: String,
    pub url: String,
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub custom_fields: Vec<(String, String)>,
    pub created_at: String,
    pub updated_at: String,
}

impl Entry {
    pub fn new(platform: String, url: String, username: String, password: String) -> Self {
        let now = now_str();
        Self {
            id: uuid_like(),
            platform,
            url,
            username,
            password,
            note: String::new(),
            tags: Vec::new(),
            custom_fields: Vec::new(),
            created_at: now.clone(),
            updated_at: now,
        }
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.password.zeroize();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MachineRecord {
    id: String,
    label: String,
    sealed_share: String,
    created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct KdfParams {
    salt_p: String,
    salt_r: String,
    m_kib: u32,
    t: u32,
    p: u32,
}

impl KdfParams {
    fn cost(&self) -> KdfCost {
        KdfCost {
            m_kib: self.m_kib,
            t: self.t,
            p: self.p,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Header {
    version: u32,
    kdf: KdfParams,
    wrapped_p: String,
    wrapped_r: String,
    machines: Vec<MachineRecord>,
}

impl Header {
    fn digest(&self) -> [u8; 32] {
        let bytes = serde_json::to_vec(self).expect("header serializes");
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        hasher.finalize().into()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct Body {
    #[serde(default)]
    entries: Vec<Entry>,
}

#[derive(Zeroize, ZeroizeOnDrop)]
struct DataKey([u8; 32]);

pub struct Vault {
    path: PathBuf,
    header: Header,
    body: Body,
    key: DataKey,
}

#[derive(Debug, Clone)]
pub struct MachineInfo {
    pub id: String,
    pub label: String,
    pub created_at: String,
    pub current: bool,
}

impl Vault {
    pub fn default_path() -> PathBuf {
        if let Some(home) = std::env::var_os("ACCTVAULT_HOME") {
            return PathBuf::from(home).join("vault.av");
        }
        let base = dirs_local_appdata().unwrap_or_else(|| PathBuf::from("."));
        base.join("AcctVault").join("vault.av")
    }

    pub fn exists(path: &Path) -> bool {
        path.is_file()
    }

    pub fn machine_enrolled(path: &Path) -> bool {
        read_file(path)
            .map(|(header, _, _)| current_machine_share(&header).is_some())
            .unwrap_or(false)
    }

    pub fn create(path: &Path, password: &str) -> Result<(Self, String), VaultError> {
        if password.chars().count() < 8 {
            return Err(VaultError::Other("密码至少需要 8 个字符".into()));
        }
        let recovery = generate_recovery_code();
        let key = DataKey(crate::crypto::random_bytes());
        let shares = shamir::split(&key.0);

        let salt_p = crate::crypto::random_bytes::<16>();
        let salt_r = crate::crypto::random_bytes::<16>();
        let cost = KdfCost::default();
        let kek_p =
            kdf::derive(password, &salt_p, cost).map_err(|e| VaultError::Other(e.to_string()))?;
        let kek_r = kdf::derive(&normalize_recovery(&recovery), &salt_r, cost)
            .map_err(|e| VaultError::Other(e.to_string()))?;

        let wrapped_p = aead::seal(&kek_p, b"share-p", &shares[1].bytes)
            .map_err(|e| VaultError::Other(e.to_string()))?;
        let wrapped_r = aead::seal(&kek_r, b"share-r", &shares[2].bytes)
            .map_err(|e| VaultError::Other(e.to_string()))?;

        let machine = enroll_machine(&shares[0])?;

        let header = Header {
            version: HEADER_VERSION,
            kdf: KdfParams {
                salt_p: B64.encode(salt_p),
                salt_r: B64.encode(salt_r),
                m_kib: cost.m_kib,
                t: cost.t,
                p: cost.p,
            },
            wrapped_p: B64.encode(wrapped_p),
            wrapped_r: B64.encode(wrapped_r),
            machines: vec![machine],
        };

        let mut vault = Self {
            path: path.to_path_buf(),
            header,
            body: Body::default(),
            key,
        };
        vault.persist()?;
        Ok((vault, recovery))
    }

    pub fn open(path: &Path, factor: UnlockFactor<'_>) -> Result<Self, VaultError> {
        let (header, sealed_body, digest) = read_file(path)?;
        let cost = header.kdf.cost();
        let salt_p = B64
            .decode(&header.kdf.salt_p)
            .map_err(|_| VaultError::Corrupt)?;
        let salt_r = B64
            .decode(&header.kdf.salt_r)
            .map_err(|_| VaultError::Corrupt)?;

        let share_p = match factor {
            UnlockFactor::Password(pw) | UnlockFactor::PasswordAndRecovery(pw, _) => {
                let kek =
                    kdf::derive(pw, &salt_p, cost).map_err(|e| VaultError::Other(e.to_string()))?;
                let wrapped = B64
                    .decode(&header.wrapped_p)
                    .map_err(|_| VaultError::Corrupt)?;
                aead::open(&kek, b"share-p", &wrapped)
                    .ok()
                    .map(|bytes| Share { index: 2, bytes })
            }
            _ => None,
        };

        let share_r = match factor {
            UnlockFactor::Recovery(code) | UnlockFactor::PasswordAndRecovery(_, code) => {
                let normalized = normalize_recovery(code);
                let kek = kdf::derive(&normalized, &salt_r, cost)
                    .map_err(|e| VaultError::Other(e.to_string()))?;
                let wrapped = B64
                    .decode(&header.wrapped_r)
                    .map_err(|_| VaultError::Corrupt)?;
                aead::open(&kek, b"share-r", &wrapped)
                    .ok()
                    .map(|bytes| Share { index: 3, bytes })
            }
            _ => None,
        };

        let machine_share = current_machine_share(&header);

        let candidate = match factor {
            UnlockFactor::Password(_) => match (&machine_share, &share_p) {
                (Some(m), Some(p)) => shamir::combine(m, p),
                _ => None,
            },
            UnlockFactor::Recovery(_) => match (&machine_share, &share_r) {
                (Some(m), Some(r)) => shamir::combine(m, r),
                _ => None,
            },
            UnlockFactor::PasswordAndRecovery(_, _) => match (&share_p, &share_r) {
                (Some(p), Some(r)) => shamir::combine(p, r),
                _ => None,
            },
        };

        if matches!(
            factor,
            UnlockFactor::Password(_) | UnlockFactor::Recovery(_)
        ) && machine_share.is_none()
        {
            return Err(VaultError::MachineNotEnrolled);
        }

        let key_bytes = candidate.ok_or(VaultError::WrongFactor)?;
        let key_arr: [u8; 32] = key_bytes
            .as_slice()
            .try_into()
            .map_err(|_| VaultError::Corrupt)?;
        let key = DataKey(key_arr);

        let plaintext =
            aead::open(&key.0, &digest, &sealed_body).map_err(|_| VaultError::WrongFactor)?;
        let body: Body = serde_json::from_slice(&plaintext).map_err(|_| VaultError::Corrupt)?;

        let mut vault = Self {
            path: path.to_path_buf(),
            header,
            body,
            key,
        };

        if matches!(factor, UnlockFactor::PasswordAndRecovery(_, _)) {
            let p = share_p.as_ref().ok_or(VaultError::WrongFactor)?;
            let r = share_r.as_ref().ok_or(VaultError::WrongFactor)?;
            let machine_share = shamir::third_share(p, r, 1).ok_or(VaultError::Corrupt)?;
            let record = enroll_machine(&machine_share)?;
            vault.header.machines.push(record);
            vault.persist()?;
        }
        Ok(vault)
    }

    pub fn entries(&self) -> &[Entry] {
        &self.body.entries
    }

    pub fn add_entry(&mut self, entry: Entry) -> Result<(), VaultError> {
        self.body.entries.push(entry);
        self.persist()
    }

    pub fn update_entry(&mut self, entry: Entry) -> Result<(), VaultError> {
        let mut updated = entry;
        updated.updated_at = now_str();
        if let Some(slot) = self.body.entries.iter_mut().find(|e| e.id == updated.id) {
            *slot = updated;
            self.persist()
        } else {
            Err(VaultError::Other("条目不存在".into()))
        }
    }

    pub fn delete_entry(&mut self, id: &str) -> Result<(), VaultError> {
        self.body.entries.retain(|e| e.id != id);
        self.persist()
    }

    pub fn machines(&self) -> Vec<MachineInfo> {
        let current = machine::machine_id().ok();
        self.header
            .machines
            .iter()
            .map(|m| MachineInfo {
                id: m.id.clone(),
                label: m.label.clone(),
                created_at: m.created_at.clone(),
                current: current.as_deref() == Some(m.id.as_str()),
            })
            .collect()
    }

    pub fn save(&mut self) -> Result<(), VaultError> {
        self.persist()
    }

    /// Revokes every machine except this one by rotating the data key.
    pub fn revoke_other_machines(
        &mut self,
        password: &str,
        recovery: &str,
    ) -> Result<(), VaultError> {
        let cost = self.header.kdf.cost();
        let salt_p = B64
            .decode(&self.header.kdf.salt_p)
            .map_err(|_| VaultError::Corrupt)?;
        let salt_r = B64
            .decode(&self.header.kdf.salt_r)
            .map_err(|_| VaultError::Corrupt)?;

        let kek_p =
            kdf::derive(password, &salt_p, cost).map_err(|e| VaultError::Other(e.to_string()))?;
        let kek_r = kdf::derive(&normalize_recovery(recovery), &salt_r, cost)
            .map_err(|e| VaultError::Other(e.to_string()))?;
        let wrapped_p = B64
            .decode(&self.header.wrapped_p)
            .map_err(|_| VaultError::Corrupt)?;
        let wrapped_r = B64
            .decode(&self.header.wrapped_r)
            .map_err(|_| VaultError::Corrupt)?;
        let share_p =
            aead::open(&kek_p, b"share-p", &wrapped_p).map_err(|_| VaultError::WrongFactor)?;
        let share_r =
            aead::open(&kek_r, b"share-r", &wrapped_r).map_err(|_| VaultError::WrongFactor)?;
        let check = shamir::combine(
            &Share {
                index: 2,
                bytes: share_p,
            },
            &Share {
                index: 3,
                bytes: share_r,
            },
        )
        .ok_or(VaultError::Corrupt)?;
        if check != self.key.0 {
            return Err(VaultError::WrongFactor);
        }

        let new_key = DataKey(crate::crypto::random_bytes());
        let shares = shamir::split(&new_key.0);
        let new_salt_p = crate::crypto::random_bytes::<16>();
        let new_salt_r = crate::crypto::random_bytes::<16>();
        let new_kek_p = kdf::derive(password, &new_salt_p, cost)
            .map_err(|e| VaultError::Other(e.to_string()))?;
        let new_kek_r = kdf::derive(&normalize_recovery(recovery), &new_salt_r, cost)
            .map_err(|e| VaultError::Other(e.to_string()))?;
        let new_wrapped_p = aead::seal(&new_kek_p, b"share-p", &shares[1].bytes)
            .map_err(|e| VaultError::Other(e.to_string()))?;
        let new_wrapped_r = aead::seal(&new_kek_r, b"share-r", &shares[2].bytes)
            .map_err(|e| VaultError::Other(e.to_string()))?;
        let machine_record = enroll_machine(&shares[0])?;

        self.key = new_key;
        self.header.kdf = KdfParams {
            salt_p: B64.encode(new_salt_p),
            salt_r: B64.encode(new_salt_r),
            m_kib: cost.m_kib,
            t: cost.t,
            p: cost.p,
        };
        self.header.wrapped_p = B64.encode(new_wrapped_p);
        self.header.wrapped_r = B64.encode(new_wrapped_r);
        self.header.machines = vec![machine_record];
        self.persist()
    }

    fn persist(&mut self) -> Result<(), VaultError> {
        let digest = self.header.digest();
        let body_bytes = serde_json::to_vec(&self.body).map_err(|_| VaultError::Corrupt)?;
        let sealed = aead::seal(&self.key.0, &digest, &body_bytes)
            .map_err(|e| VaultError::Other(e.to_string()))?;
        let header_bytes = serde_json::to_vec(&self.header).map_err(|_| VaultError::Corrupt)?;

        let mut out = Vec::with_capacity(MAGIC.len() + 4 + header_bytes.len() + sealed.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&(header_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&header_bytes);
        out.extend_from_slice(&sealed);

        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| VaultError::Other(e.to_string()))?;
        }
        let tmp = self.path.with_extension("tmp");
        fs::write(&tmp, &out).map_err(|e| VaultError::Other(e.to_string()))?;
        fs::rename(&tmp, &self.path).map_err(|e| VaultError::Other(e.to_string()))?;
        Ok(())
    }
}

fn read_file(path: &Path) -> Result<(Header, Vec<u8>, [u8; 32]), VaultError> {
    if !path.is_file() {
        return Err(VaultError::NotFound);
    }
    let raw = fs::read(path).map_err(|e| VaultError::Other(e.to_string()))?;
    if raw.len() < MAGIC.len() + 4 || &raw[..MAGIC.len()] != MAGIC {
        return Err(VaultError::Corrupt);
    }
    let len_at = MAGIC.len();
    let header_len = u32::from_le_bytes(
        raw[len_at..len_at + 4]
            .try_into()
            .map_err(|_| VaultError::Corrupt)?,
    ) as usize;
    let start = len_at + 4;
    let end = start.checked_add(header_len).ok_or(VaultError::Corrupt)?;
    if end > raw.len() {
        return Err(VaultError::Corrupt);
    }
    let header: Header =
        serde_json::from_slice(&raw[start..end]).map_err(|_| VaultError::Corrupt)?;
    if header.version != HEADER_VERSION {
        return Err(VaultError::Other("不支持的保险库版本".into()));
    }
    let digest = header.digest();
    Ok((header, raw[end..].to_vec(), digest))
}

fn current_machine_share(header: &Header) -> Option<Share> {
    let id = machine::machine_id().ok()?;
    let record = header.machines.iter().find(|m| m.id == id)?;
    let sealed = B64.decode(&record.sealed_share).ok()?;
    let bytes = machine::unprotect_for_machine(&sealed).ok()?;
    Some(Share { index: 1, bytes })
}

fn enroll_machine(share: &Share) -> Result<MachineRecord, VaultError> {
    let id = machine::machine_id()?;
    let sealed = machine::protect_for_machine(&share.bytes)?;
    let label = hostname().unwrap_or_else(|| "本机".to_string());
    Ok(MachineRecord {
        id,
        label,
        sealed_share: B64.encode(sealed),
        created_at: now_str(),
    })
}

fn hostname() -> Option<String> {
    std::env::var("COMPUTERNAME").ok().filter(|s| !s.is_empty())
}

fn now_str() -> String {
    Local::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn uuid_like() -> String {
    format!(
        "{:x}-{:x}-{:x}",
        u128::from_le_bytes(crate::crypto::random_bytes::<16>()),
        u64::from_le_bytes(crate::crypto::random_bytes::<8>()),
        u32::from_le_bytes(crate::crypto::random_bytes::<4>())
    )
}

pub fn generate_recovery_code() -> String {
    let bytes = crate::crypto::random_bytes::<32>();
    let hex = bytes.iter().map(|b| format!("{b:02X}")).collect::<String>();
    hex.as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("-")
}

pub fn normalize_recovery(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

fn dirs_local_appdata() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}

impl Drop for Vault {
    fn drop(&mut self) {
        for entry in &mut self.body.entries {
            entry.password.zeroize();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(".test-tmp");
        let _ = fs::create_dir_all(&dir);
        dir.join(format!("acctvault-test-{name}-{}", uuid_like()))
    }

    #[test]
    fn password_unlock_roundtrip() {
        let path = temp_path("pw");
        let (mut vault, _recovery) = Vault::create(&path, "correct horse battery").unwrap();
        vault
            .add_entry(Entry::new(
                "GitHub".into(),
                "https://github.com".into(),
                "alice".into(),
                "s3cret".into(),
            ))
            .unwrap();
        drop(vault);

        let reopened = Vault::open(&path, UnlockFactor::Password("correct horse battery")).unwrap();
        assert_eq!(reopened.entries().len(), 1);
        assert_eq!(reopened.entries()[0].username, "alice");
        let _ = fs::remove_file(path);
    }

    #[test]
    fn wrong_password_fails() {
        let path = temp_path("wrongpw");
        let (_vault, _recovery) = Vault::create(&path, "right password").unwrap();
        assert!(matches!(
            Vault::open(&path, UnlockFactor::Password("wrong password")),
            Err(VaultError::WrongFactor)
        ));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn recovery_code_opens_vault() {
        let path = temp_path("recovery");
        let (_vault, recovery) = Vault::create(&path, "password one two").unwrap();
        let reopened = Vault::open(&path, UnlockFactor::Recovery(&recovery)).unwrap();
        assert_eq!(reopened.entries().len(), 0);
        assert_eq!(normalize_recovery(&recovery).len(), 64);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn tampered_file_is_rejected() {
        let path = temp_path("tamper");
        let (_vault, _recovery) = Vault::create(&path, "password one two").unwrap();
        let mut raw = fs::read(&path).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 0x01;
        fs::write(&path, raw).unwrap();
        assert!(Vault::open(&path, UnlockFactor::Password("password one two")).is_err());
        let _ = fs::remove_file(path);
    }
}
