use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use chrono::{Local, SecondsFormat};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

use crate::crypto::aead;
use crate::crypto::kdf::{self, KdfCost};
use crate::crypto::shamir::{self, Share};
use crate::machine;
use crate::secure_mem::LockedBytes;

const MAGIC: &[u8; 6] = b"AVLT1\n";
const BASE_MAGIC: &[u8; 5] = b"AVLB1";
const HEADER_VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("保险库文件不存在")]
    NotFound,
    #[error("密码或恢复码不正确")]
    WrongFactor,
    #[error("这台机器无法解封机器份额（可能未登记，或 TPM 密钥已丢失），需要密码和恢复码同时输入")]
    MachineNotEnrolled,
    #[error("保险库文件已损坏")]
    Corrupt,
    #[error("机器份额无法在本机解封")]
    MachineBlobInvalid,
    #[error("检测到保险库回滚：本机记录的安全版本更高。若确认要恢复旧备份，请删除同目录的 vault.state 后重试")]
    RolledBack,
    #[error("远端保险库与本地密钥不一致（可能已在其他设备撤销或重建）")]
    DifferentVault,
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

#[derive(Clone, PartialEq, Serialize, Deserialize)]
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
        self.note.zeroize();
        for (key, value) in &mut self.custom_fields {
            key.zeroize();
            value.zeroize();
        }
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

    /// Reject absurd parameters before handing them to Argon2.
    /// A tampered header could otherwise force a multi-gigabyte allocation.
    fn validate(&self) -> Result<(), VaultError> {
        if !(8 * 1024..=1024 * 1024).contains(&self.m_kib) {
            return Err(VaultError::Corrupt);
        }
        if self.t == 0 || self.t > 10 {
            return Err(VaultError::Corrupt);
        }
        if self.p == 0 || self.p > 8 {
            return Err(VaultError::Corrupt);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Header {
    version: u32,
    #[serde(default)]
    epoch: u64,
    kdf: KdfParams,
    wrapped_p: String,
    wrapped_r: String,
    machines: Vec<MachineRecord>,
}

fn digest_of(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().into()
}

#[derive(Clone, Serialize, Deserialize, Default)]
struct Body {
    #[serde(default)]
    entries: Vec<Entry>,
}

struct DataKey(LockedBytes);

impl DataKey {
    fn new(bytes: &[u8]) -> Self {
        debug_assert_eq!(bytes.len(), 32);
        Self(LockedBytes::from_slice(bytes))
    }

    fn as_array(&self) -> &[u8; 32] {
        self.0
            .as_slice()
            .try_into()
            .expect("data key is exactly 32 bytes")
    }

    fn as_slice(&self) -> &[u8] {
        self.0.as_slice()
    }
}

#[derive(Debug, Default, Clone)]
pub struct MergeReport {
    pub added: usize,
    pub updated: usize,
    pub deleted: usize,
    pub conflicts: usize,
    pub adopted_remote_keys: bool,
}

impl MergeReport {
    pub fn changed(&self) -> bool {
        self.added + self.updated + self.deleted + self.conflicts > 0
    }
}

#[derive(Serialize, Deserialize, Default)]
struct SyncBase {
    #[serde(default)]
    sha: String,
    #[serde(default)]
    epoch: u64,
    #[serde(default)]
    entries: Vec<Entry>,
}

#[derive(Serialize, Deserialize, Default)]
struct LocalState {
    #[serde(default)]
    epoch: u64,
}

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
        let Ok(id) = machine::machine_id() else {
            return false;
        };
        read_file(path)
            .map(|(header, _, _)| header.machines.iter().any(|m| m.id == id))
            .unwrap_or(false)
    }

    pub fn create(path: &Path, password: &str) -> Result<(Self, String), VaultError> {
        if password.chars().count() < 8 {
            return Err(VaultError::Other("密码至少需要 8 个字符".into()));
        }
        // A brand-new vault must not inherit the rollback counter or sync base
        // of a previous vault that lived at the same path.
        let _ = fs::remove_file(path.with_extension("state"));
        let _ = fs::remove_file(path.with_extension("base"));
        let recovery = generate_recovery_code();
        let mut key_bytes = crate::crypto::random_bytes::<32>();
        let key = DataKey::new(&key_bytes);
        let shares = shamir::split(key.as_slice());
        key_bytes.zeroize();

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
            epoch: 0,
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

        let key_bytes = Zeroizing::new(candidate.ok_or(VaultError::WrongFactor)?);
        let mut key_arr: [u8; 32] = key_bytes
            .as_slice()
            .try_into()
            .map_err(|_| VaultError::Corrupt)?;
        let key = DataKey::new(&key_arr);
        key_arr.zeroize();

        let plaintext = Zeroizing::new(
            aead::open(key.as_array(), &digest, &sealed_body).map_err(|_| VaultError::WrongFactor)?,
        );
        let body: Body = serde_json::from_slice(&plaintext).map_err(|_| VaultError::Corrupt)?;

        let mut vault = Self {
            path: path.to_path_buf(),
            header,
            body,
            key,
        };

        vault.check_epoch()?;
        let _ = vault.remember_epoch();
        if let Some(share) = &machine_share {
            let _ = vault.maybe_upgrade_machine_share(share);
        }

        if matches!(factor, UnlockFactor::PasswordAndRecovery(_, _)) {
            let p = share_p.as_ref().ok_or(VaultError::WrongFactor)?;
            let r = share_r.as_ref().ok_or(VaultError::WrongFactor)?;
            let machine_share = shamir::third_share(p, r, 1).ok_or(VaultError::Corrupt)?;
            let record = enroll_machine(&machine_share)?;
            if let Some(slot) = vault
                .header
                .machines
                .iter_mut()
                .find(|m| m.id == record.id)
            {
                *slot = record;
            } else {
                vault.header.machines.push(record);
            }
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

    /// Re-wraps the password share under a new KEK. The data key is unchanged,
    /// so the body does not need to be re-encrypted.
    pub fn change_password(&mut self, old: &str, new: &str) -> Result<(), VaultError> {
        if new.chars().count() < 8 {
            return Err(VaultError::Other("新密码至少需要 8 个字符".into()));
        }
        if old == new {
            return Err(VaultError::Other("新密码与当前密码相同".into()));
        }

        let cost = self.header.kdf.cost();
        let salt_p = B64
            .decode(&self.header.kdf.salt_p)
            .map_err(|_| VaultError::Corrupt)?;
        let old_kek =
            kdf::derive(old, &salt_p, cost).map_err(|e| VaultError::Other(e.to_string()))?;
        let wrapped = B64
            .decode(&self.header.wrapped_p)
            .map_err(|_| VaultError::Corrupt)?;
        let share_p = Zeroizing::new(
            aead::open(&old_kek, b"share-p", &wrapped).map_err(|_| VaultError::WrongFactor)?,
        );

        let new_salt = crate::crypto::random_bytes::<16>();
        let new_kek =
            kdf::derive(new, &new_salt, cost).map_err(|e| VaultError::Other(e.to_string()))?;
        let new_wrapped = aead::seal(&new_kek, b"share-p", &share_p)
            .map_err(|e| VaultError::Other(e.to_string()))?;

        self.header.kdf.salt_p = B64.encode(new_salt);
        self.header.wrapped_p = B64.encode(new_wrapped);
        self.header.epoch = self.header.epoch.saturating_add(1);
        self.persist()
    }

    /// Rotates the recovery code without changing the data key or the Shamir
    /// shares, so other enrolled machines keep working.
    pub fn regenerate_recovery(&mut self, password: &str) -> Result<String, VaultError> {
        let cost = self.header.kdf.cost();
        let salt_p = B64
            .decode(&self.header.kdf.salt_p)
            .map_err(|_| VaultError::Corrupt)?;
        let kek_p =
            kdf::derive(password, &salt_p, cost).map_err(|e| VaultError::Other(e.to_string()))?;
        let wrapped_p = B64
            .decode(&self.header.wrapped_p)
            .map_err(|_| VaultError::Corrupt)?;
        let opened_p = Zeroizing::new(
            aead::open(&kek_p, b"share-p", &wrapped_p).map_err(|_| VaultError::WrongFactor)?,
        );
        let share_p = Share {
            index: 2,
            bytes: (*opened_p).clone(),
        };

        let machine_share = current_machine_share(&self.header).ok_or_else(|| {
            VaultError::Other("需要在本机已登记的机器份额上重新生成恢复码".into())
        })?;
        let check = Zeroizing::new(
            shamir::combine(&machine_share, &share_p).ok_or(VaultError::Corrupt)?,
        );
        if check.as_slice() != self.key.as_slice() {
            return Err(VaultError::WrongFactor);
        }
        let share_r =
            shamir::third_share(&machine_share, &share_p, 3).ok_or(VaultError::Corrupt)?;

        let recovery = generate_recovery_code();
        let new_salt = crate::crypto::random_bytes::<16>();
        let kek_r = kdf::derive(&normalize_recovery(&recovery), &new_salt, cost)
            .map_err(|e| VaultError::Other(e.to_string()))?;
        let wrapped_r = aead::seal(&kek_r, b"share-r", &share_r.bytes)
            .map_err(|e| VaultError::Other(e.to_string()))?;

        self.header.kdf.salt_r = B64.encode(new_salt);
        self.header.wrapped_r = B64.encode(wrapped_r);
        self.header.epoch = self.header.epoch.saturating_add(1);
        self.persist()?;
        Ok(recovery)
    }

    /// Merges a remote vault file into this one. The remote file must be
    /// encrypted with the same data key, otherwise it is rejected.
    pub fn merge_remote(
        &mut self,
        remote_bytes: &[u8],
        remote_sha: Option<&str>,
    ) -> Result<MergeReport, VaultError> {
        let (remote_header, remote_sealed, remote_digest) = parse_file(remote_bytes)?;
        let remote_epoch = remote_header.epoch;
        let plaintext = Zeroizing::new(
            aead::open(self.key.as_array(), &remote_digest, &remote_sealed)
                .map_err(|_| VaultError::DifferentVault)?,
        );
        let remote_body: Body =
            serde_json::from_slice(&plaintext).map_err(|_| VaultError::Corrupt)?;

        let base = self.load_sync_base().unwrap_or_default();
        let (entries, mut report) =
            merge_entries(&base.entries, &self.body.entries, &remote_body.entries);

        if remote_header.epoch > self.header.epoch {
            let own_id = machine::machine_id().ok();
            let mut machines = remote_header.machines;
            if let Some(id) = own_id {
                if !machines.iter().any(|m| m.id == id) {
                    if let Some(own) = self.header.machines.iter().find(|m| m.id == id) {
                        machines.push(own.clone());
                    }
                }
            }
            self.header.kdf = remote_header.kdf;
            self.header.wrapped_p = remote_header.wrapped_p;
            self.header.wrapped_r = remote_header.wrapped_r;
            self.header.machines = machines;
            self.header.epoch = remote_header.epoch;
            report.adopted_remote_keys = true;
        } else {
            for record in remote_header.machines {
                if !self.header.machines.iter().any(|m| m.id == record.id) {
                    self.header.machines.push(record);
                }
            }
        }

        self.body.entries = entries;
        self.persist()?;
        if let Some(sha) = remote_sha {
            let _ = self.write_sync_base(sha, remote_epoch, &remote_body.entries);
        }
        Ok(report)
    }

    pub fn sync_base_sha(&self) -> Option<String> {
        self.load_sync_base()
            .map(|base| base.sha)
            .filter(|sha| !sha.is_empty())
    }

    pub fn save_sync_base(&self, sha: Option<&str>) -> Result<(), VaultError> {
        self.save_sync_base_entries(sha, self.header.epoch, &self.body.entries)
    }

    pub fn save_sync_base_entries(
        &self,
        sha: Option<&str>,
        epoch: u64,
        entries: &[Entry],
    ) -> Result<(), VaultError> {
        let Some(sha) = sha.filter(|sha| !sha.is_empty()) else {
            return Ok(());
        };
        self.write_sync_base(sha, epoch, entries)
    }

    fn write_sync_base(&self, sha: &str, epoch: u64, entries: &[Entry]) -> Result<(), VaultError> {
        let base = SyncBase {
            sha: sha.to_string(),
            epoch,
            entries: entries.to_vec(),
        };
        let plaintext =
            Zeroizing::new(serde_json::to_vec(&base).map_err(|_| VaultError::Corrupt)?);
        let sealed = aead::seal(self.key.as_array(), b"sync-base", &plaintext)
            .map_err(|e| VaultError::Other(e.to_string()))?;

        let mut out = Vec::with_capacity(BASE_MAGIC.len() + sealed.len());
        out.extend_from_slice(BASE_MAGIC);
        out.extend_from_slice(&sealed);
        write_atomic(&self.base_path(), &out)
    }

    pub fn snapshot_bytes(&self) -> Result<Vec<u8>, VaultError> {
        self.build_bytes()
    }

    pub fn epoch(&self) -> u64 {
        self.header.epoch
    }

    /// Best-effort migration of a DPAPI-sealed machine share to a TPM key.
    fn maybe_upgrade_machine_share(&mut self, share: &Share) -> Result<(), VaultError> {
        let Ok(id) = machine::machine_id() else {
            return Ok(());
        };
        let Some(record) = self.header.machines.iter().find(|m| m.id == id) else {
            return Ok(());
        };
        let Ok(current) = B64.decode(&record.sealed_share) else {
            return Ok(());
        };
        if machine::is_tpm_sealed(&current) {
            return Ok(());
        }
        let sealed = machine::protect_for_machine(&share.bytes)?;
        if !machine::is_tpm_sealed(&sealed) {
            return Ok(());
        }
        if let Some(record) = self.header.machines.iter_mut().find(|m| m.id == id) {
            record.sealed_share = B64.encode(sealed);
        }
        self.persist()
    }

    /// True when the local vault matches the last successfully pushed snapshot.
    pub fn sync_clean(&self) -> bool {
        match self.load_sync_base() {
            Some(base) => base.epoch == self.header.epoch && base.entries == self.body.entries,
            None => false,
        }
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
        let check = Zeroizing::new(
            shamir::combine(
                &Share {
                    index: 2,
                    bytes: share_p,
                },
                &Share {
                    index: 3,
                    bytes: share_r,
                },
            )
            .ok_or(VaultError::Corrupt)?,
        );
        if check.as_slice() != self.key.as_slice() {
            return Err(VaultError::WrongFactor);
        }

        let mut new_key_bytes = crate::crypto::random_bytes::<32>();
        let new_key = DataKey::new(&new_key_bytes);
        let shares = shamir::split(new_key.as_slice());
        new_key_bytes.zeroize();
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
        self.header.epoch = self.header.epoch.saturating_add(1);
        self.persist()
    }

    fn persist(&mut self) -> Result<(), VaultError> {
        let out = self.build_bytes()?;
        write_atomic(&self.path, &out)?;
        let _ = self.remember_epoch();
        Ok(())
    }

    fn build_bytes(&self) -> Result<Vec<u8>, VaultError> {
        let header_bytes = serde_json::to_vec(&self.header).map_err(|_| VaultError::Corrupt)?;
        let digest = digest_of(&header_bytes);
        let body_bytes = Zeroizing::new(
            serde_json::to_vec(&self.body).map_err(|_| VaultError::Corrupt)?,
        );
        let sealed = aead::seal(self.key.as_array(), &digest, &body_bytes)
            .map_err(|e| VaultError::Other(e.to_string()))?;

        let mut out = Vec::with_capacity(MAGIC.len() + 4 + header_bytes.len() + sealed.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&(header_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&header_bytes);
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    fn state_path(&self) -> PathBuf {
        self.path.with_extension("state")
    }

    fn base_path(&self) -> PathBuf {
        self.path.with_extension("base")
    }

    fn load_state(&self) -> Option<LocalState> {
        let raw = fs::read(self.state_path()).ok()?;
        let opened = machine::unprotect_for_machine(&raw).ok()?;
        serde_json::from_slice(&opened).ok()
    }

    fn remember_epoch(&self) -> Result<(), VaultError> {
        let bytes = serde_json::to_vec(&LocalState {
            epoch: self.header.epoch,
        })
        .map_err(|_| VaultError::Corrupt)?;
        let sealed = machine::protect_for_machine(&bytes)?;
        write_atomic(&self.state_path(), &sealed)
    }

    fn check_epoch(&self) -> Result<(), VaultError> {
        match self.load_state() {
            Some(state) if self.header.epoch < state.epoch => Err(VaultError::RolledBack),
            _ => Ok(()),
        }
    }

    fn load_sync_base(&self) -> Option<SyncBase> {
        let raw = fs::read(self.base_path()).ok()?;
        if raw.len() <= BASE_MAGIC.len() || &raw[..BASE_MAGIC.len()] != BASE_MAGIC {
            return None;
        }
        let plaintext = Zeroizing::new(
            aead::open(self.key.as_array(), b"sync-base", &raw[BASE_MAGIC.len()..]).ok()?,
        );
        serde_json::from_slice(&plaintext).ok()
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), VaultError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| VaultError::Other(e.to_string()))?;
    }
    let tmp = with_suffix(path, ".tmp");
    {
        let mut file = File::create(&tmp).map_err(|e| VaultError::Other(e.to_string()))?;
        file.write_all(bytes)
            .map_err(|e| VaultError::Other(e.to_string()))?;
        file.sync_all()
            .map_err(|e| VaultError::Other(e.to_string()))?;
    }
    if path.is_file() {
        let backup = with_suffix(path, ".bak");
        let _ = fs::remove_file(&backup);
        let _ = fs::copy(path, &backup);
    }
    fs::rename(&tmp, path).map_err(|e| VaultError::Other(e.to_string()))?;
    Ok(())
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

fn read_file(path: &Path) -> Result<(Header, Vec<u8>, [u8; 32]), VaultError> {
    if !path.is_file() {
        return Err(VaultError::NotFound);
    }
    let raw = fs::read(path).map_err(|e| VaultError::Other(e.to_string()))?;
    parse_file(&raw)
}

fn parse_file(raw: &[u8]) -> Result<(Header, Vec<u8>, [u8; 32]), VaultError> {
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
    let header_bytes = &raw[start..end];
    let header: Header = serde_json::from_slice(header_bytes).map_err(|_| VaultError::Corrupt)?;
    if header.version != HEADER_VERSION {
        return Err(VaultError::Other("不支持的保险库版本".into()));
    }
    header.kdf.validate()?;
    Ok((header, raw[end..].to_vec(), digest_of(header_bytes)))
}

fn entry_time(entry: &Entry) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    chrono::DateTime::parse_from_rfc3339(&entry.updated_at).ok()
}

fn is_newer(a: &Entry, b: &Entry) -> bool {
    match (entry_time(a), entry_time(b)) {
        (Some(a), Some(b)) => a > b,
        _ => a.updated_at > b.updated_at,
    }
}

fn merge_entries(base: &[Entry], local: &[Entry], remote: &[Entry]) -> (Vec<Entry>, MergeReport) {
    let mut map: BTreeMap<String, (Option<Entry>, Option<Entry>, Option<Entry>)> = BTreeMap::new();
    for entry in base {
        map.entry(entry.id.clone()).or_default().0 = Some(entry.clone());
    }
    for entry in local {
        map.entry(entry.id.clone()).or_default().1 = Some(entry.clone());
    }
    for entry in remote {
        map.entry(entry.id.clone()).or_default().2 = Some(entry.clone());
    }

    let mut out = Vec::new();
    let mut report = MergeReport::default();

    for (_, (base, local, remote)) in map {
        match (base.as_ref(), local, remote) {
            (_, None, None) => report.deleted += 1,
            (None, Some(local), None) => out.push(local),
            (None, None, Some(remote)) => {
                report.added += 1;
                out.push(remote);
            }
            (Some(base), None, Some(remote)) => {
                if &remote == base {
                    report.deleted += 1;
                } else {
                    report.conflicts += 1;
                    out.push(remote);
                }
            }
            (Some(base), Some(local), None) => {
                if &local == base {
                    report.deleted += 1;
                } else {
                    report.conflicts += 1;
                    out.push(local);
                }
            }
            (_, Some(local), Some(remote)) => {
                if local == remote {
                    out.push(local);
                } else if base.as_ref() == Some(&local) {
                    report.updated += 1;
                    out.push(remote);
                } else if base.as_ref() == Some(&remote) {
                    out.push(local);
                } else {
                    report.conflicts += 1;
                    let (winner, loser) = if is_newer(&remote, &local) {
                        (remote, local)
                    } else {
                        (local, remote)
                    };
                    let mut copy = loser.clone();
                    copy.id = uuid_like();
                    copy.platform = format!("{}（冲突副本）", copy.platform);
                    copy.updated_at = now_str();
                    let detail = format!(
                        "同步冲突：另一台设备上的版本已保留为副本（账号 {}）",
                        loser.username
                    );
                    copy.note = if copy.note.is_empty() {
                        detail
                    } else {
                        format!("{}\n\n{}", copy.note, detail)
                    };
                    out.push(winner);
                    out.push(copy);
                }
            }
        }
    }

    out.sort_by(|a, b| {
        if is_newer(a, b) {
            std::cmp::Ordering::Less
        } else if is_newer(b, a) {
            std::cmp::Ordering::Greater
        } else {
            a.id.cmp(&b.id)
        }
    });
    (out, report)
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

    fn cleanup(path: &Path) {
        let _ = fs::remove_file(path);
        for suffix in [".bak", ".tmp"] {
            let _ = fs::remove_file(with_suffix(path, suffix));
        }
        for ext in ["state", "base"] {
            let derived = path.with_extension(ext);
            let _ = fs::remove_file(&derived);
            for suffix in [".bak", ".tmp"] {
                let _ = fs::remove_file(with_suffix(&derived, suffix));
            }
        }
    }

    #[test]
    fn change_password_keeps_data() {
        let path = temp_path("changepw");
        let (mut vault, _recovery) = Vault::create(&path, "old password 123").unwrap();
        vault
            .add_entry(Entry::new(
                "GitHub".into(),
                "https://github.com".into(),
                "alice".into(),
                "s3cret".into(),
            ))
            .unwrap();
        vault
            .change_password("old password 123", "new password 456")
            .unwrap();
        drop(vault);

        assert!(matches!(
            Vault::open(&path, UnlockFactor::Password("old password 123")),
            Err(VaultError::WrongFactor)
        ));
        let reopened =
            Vault::open(&path, UnlockFactor::Password("new password 456")).unwrap();
        assert_eq!(reopened.entries().len(), 1);
        assert_eq!(reopened.entries()[0].username, "alice");
        drop(reopened);
        cleanup(&path);
    }

    #[test]
    fn persist_keeps_previous_version() {
        let path = temp_path("backup");
        let (mut vault, _recovery) = Vault::create(&path, "password backup").unwrap();
        vault
            .add_entry(Entry::new(
                "Mail".into(),
                "https://mail.example".into(),
                "bob".into(),
                "pw".into(),
            ))
            .unwrap();
        assert!(with_suffix(&path, ".bak").is_file());
        drop(vault);
        cleanup(&path);
    }

    #[test]
    fn regenerate_recovery_rotates_code() {
        let path = temp_path("regenerate");
        let pw = "pw regenerate";
        let (mut vault, old_recovery) = Vault::create(&path, pw).unwrap();
        let new_recovery = vault.regenerate_recovery(pw).unwrap();
        assert_ne!(old_recovery, new_recovery);
        assert_eq!(normalize_recovery(&new_recovery).len(), 64);
        drop(vault);

        assert!(matches!(
            Vault::open(&path, UnlockFactor::Recovery(&old_recovery)),
            Err(VaultError::WrongFactor)
        ));
        let reopened = Vault::open(&path, UnlockFactor::Recovery(&new_recovery)).unwrap();
        assert_eq!(reopened.entries().len(), 0);
        drop(reopened);
        cleanup(&path);
    }

    #[test]
    fn regenerate_recovery_requires_current_password() {
        let path = temp_path("regenerate-wrong");
        let pw = "pw regenerate two";
        let (mut vault, old_recovery) = Vault::create(&path, pw).unwrap();
        assert!(matches!(
            vault.regenerate_recovery("wrong pw"),
            Err(VaultError::WrongFactor)
        ));
        drop(vault);

        let reopened = Vault::open(&path, UnlockFactor::Recovery(&old_recovery)).unwrap();
        assert_eq!(reopened.entries().len(), 0);
        drop(reopened);
        cleanup(&path);
    }

    #[test]
    fn merge_remote_combines_entries() {
        let path_a = temp_path("merge-a");
        let path_b = temp_path("merge-b");
        let (mut a, _recovery) = Vault::create(&path_a, "password merge 1").unwrap();
        a.add_entry(Entry::new(
            "A".into(),
            "https://a.example".into(),
            "ua".into(),
            "pa".into(),
        ))
        .unwrap();
        fs::copy(&path_a, &path_b).unwrap();
        let mut b = Vault::open(&path_b, UnlockFactor::Password("password merge 1")).unwrap();

        a.add_entry(Entry::new(
            "B".into(),
            "https://b.example".into(),
            "ub".into(),
            "pb".into(),
        ))
        .unwrap();
        b.add_entry(Entry::new(
            "C".into(),
            "https://c.example".into(),
            "uc".into(),
            "pc".into(),
        ))
        .unwrap();

        let remote = fs::read(&path_b).unwrap();
        let report = a.merge_remote(&remote, None).unwrap();
        assert_eq!(report.added, 1);
        assert_eq!(report.conflicts, 0);
        assert_eq!(a.entries().len(), 3);
        for platform in ["A", "B", "C"] {
            assert!(a.entries().iter().any(|entry| entry.platform == platform));
        }

        drop(a);
        drop(b);
        cleanup(&path_a);
        cleanup(&path_b);
    }

    #[test]
    fn merge_remote_keeps_conflicting_copy() {
        let path_a = temp_path("conflict-a");
        let path_b = temp_path("conflict-b");
        let (mut a, _recovery) = Vault::create(&path_a, "password conflict").unwrap();
        a.add_entry(Entry::new(
            "X".into(),
            "https://x.example".into(),
            "ux".into(),
            "original".into(),
        ))
        .unwrap();
        fs::copy(&path_a, &path_b).unwrap();
        let mut b = Vault::open(&path_b, UnlockFactor::Password("password conflict")).unwrap();

        let mut edited_a = a.entries()[0].clone();
        edited_a.password = "from-a".into();
        a.update_entry(edited_a).unwrap();
        let mut edited_b = b.entries()[0].clone();
        edited_b.password = "from-b".into();
        b.update_entry(edited_b).unwrap();

        let remote = fs::read(&path_b).unwrap();
        let report = a.merge_remote(&remote, None).unwrap();
        assert_eq!(report.conflicts, 1);
        assert_eq!(a.entries().len(), 2);
        assert!(a
            .entries()
            .iter()
            .any(|entry| entry.platform.contains("冲突副本")));

        drop(a);
        drop(b);
        cleanup(&path_a);
        cleanup(&path_b);
    }

    #[test]
    fn merge_with_remote_sha_is_idempotent() {
        let path_a = temp_path("idem-a");
        let path_b = temp_path("idem-b");
        let (mut a, _recovery) = Vault::create(&path_a, "password idem").unwrap();
        a.add_entry(Entry::new(
            "Y".into(),
            "https://y.example".into(),
            "uy".into(),
            "original".into(),
        ))
        .unwrap();
        fs::copy(&path_a, &path_b).unwrap();
        let mut b = Vault::open(&path_b, UnlockFactor::Password("password idem")).unwrap();

        let mut edited_a = a.entries()[0].clone();
        edited_a.password = "from-a".into();
        a.update_entry(edited_a).unwrap();
        let mut edited_b = b.entries()[0].clone();
        edited_b.password = "from-b".into();
        b.update_entry(edited_b).unwrap();

        let remote = fs::read(&path_b).unwrap();
        let first = a.merge_remote(&remote, Some("sha-1")).unwrap();
        assert_eq!(first.conflicts, 1);
        let count = a.entries().len();

        let second = a.merge_remote(&remote, Some("sha-1")).unwrap();
        assert_eq!(second.conflicts, 0);
        assert_eq!(a.entries().len(), count);

        drop(a);
        drop(b);
        cleanup(&path_a);
        cleanup(&path_b);
    }

    #[test]
    fn rollback_is_rejected() {
        let path = temp_path("rollback");
        let (mut vault, _recovery) = Vault::create(&path, "password rollback").unwrap();
        let old = fs::read(&path).unwrap();
        vault
            .change_password("password rollback", "password rollback 2")
            .unwrap();
        drop(vault);

        fs::write(&path, old).unwrap();
        assert!(matches!(
            Vault::open(&path, UnlockFactor::Password("password rollback")),
            Err(VaultError::RolledBack)
        ));
        cleanup(&path);
    }

    #[test]
    fn legacy_header_without_epoch_opens() {
        let path = temp_path("legacy");
        let (mut vault, _recovery) = Vault::create(&path, "password legacy").unwrap();
        vault
            .add_entry(Entry::new(
                "Legacy".into(),
                "https://legacy.example".into(),
                "old".into(),
                "secret".into(),
            ))
            .unwrap();

        let mut header = serde_json::to_value(&vault.header).unwrap();
        header.as_object_mut().unwrap().remove("epoch");
        let header_bytes = serde_json::to_vec(&header).unwrap();
        let digest = digest_of(&header_bytes);
        let body_bytes = serde_json::to_vec(&vault.body).unwrap();
        let sealed = aead::seal(vault.key.as_array(), &digest, &body_bytes).unwrap();

        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&(header_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&header_bytes);
        out.extend_from_slice(&sealed);
        fs::write(&path, out).unwrap();
        drop(vault);

        let reopened = Vault::open(&path, UnlockFactor::Password("password legacy")).unwrap();
        assert_eq!(reopened.header.epoch, 0);
        assert_eq!(reopened.entries().len(), 1);
        drop(reopened);
        cleanup(&path);
    }

    #[test]
    fn reenroll_replaces_stale_machine_record() {
        let path = temp_path("reenroll");
        let pw = "pw reenroll";
        let (vault, recovery) = Vault::create(&path, pw).unwrap();

        // Simulate a lost TPM key: the machine record exists but cannot be
        // unsealed, so the user has to re-enroll with password + recovery.
        let raw = fs::read(&path).unwrap();
        let (mut header, _sealed, _digest) = parse_file(&raw).unwrap();
        header.machines[0].sealed_share = B64.encode(b"TPM1broken");
        let header_bytes = serde_json::to_vec(&header).unwrap();
        let digest = digest_of(&header_bytes);
        let body_bytes = serde_json::to_vec(&vault.body).unwrap();
        let sealed_body = aead::seal(vault.key.as_array(), &digest, &body_bytes).unwrap();
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&(header_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&header_bytes);
        out.extend_from_slice(&sealed_body);
        fs::write(&path, out).unwrap();
        drop(vault);

        assert!(matches!(
            Vault::open(&path, UnlockFactor::Password(pw)),
            Err(VaultError::MachineNotEnrolled)
        ));

        let reopened =
            Vault::open(&path, UnlockFactor::PasswordAndRecovery(pw, &recovery)).unwrap();
        assert_eq!(reopened.machines().len(), 1);
        assert!(reopened.machines()[0].current);
        drop(reopened);

        let reopened = Vault::open(&path, UnlockFactor::Password(pw)).unwrap();
        assert_eq!(reopened.machines().len(), 1);
        drop(reopened);
        cleanup(&path);
    }
}
