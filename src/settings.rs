use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::machine;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub github_owner: String,
    #[serde(default)]
    pub github_repo: String,
    #[serde(default)]
    pub github_path: String,
    #[serde(default)]
    pub github_branch: String,
    #[serde(default)]
    pub auto_sync: bool,
    #[serde(default)]
    pub autostart: bool,
    #[serde(default = "default_auto_lock")]
    pub auto_lock_minutes: u32,
    #[serde(default = "default_true")]
    pub update_check: bool,
    #[serde(default)]
    pub last_update_check: i64,
    #[serde(default)]
    pub latest_release: Option<String>,
    #[serde(default)]
    pub latest_release_url: Option<String>,
    #[serde(default)]
    pub token_sealed: String,
    #[serde(default)]
    pub proxy: String,
    #[serde(default)]
    pub theme: crate::theme::ThemeMode,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            github_owner: String::new(),
            github_repo: "acctvault-vault".into(),
            github_path: "vault.av".into(),
            github_branch: "main".into(),
            auto_sync: true,
            autostart: false,
            auto_lock_minutes: default_auto_lock(),
            update_check: true,
            last_update_check: 0,
            latest_release: None,
            latest_release_url: None,
            token_sealed: String::new(),
            proxy: "http://127.0.0.1:7890".into(),
            theme: crate::theme::ThemeMode::Light,
        }
    }
}

fn default_auto_lock() -> u32 {
    10
}

fn default_true() -> bool {
    true
}

impl Settings {
    pub fn path() -> PathBuf {
        if let Some(home) = std::env::var_os("ACCTVAULT_HOME") {
            return PathBuf::from(home).join("settings.json");
        }
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("AcctVault").join("settings.json")
    }

    pub fn load() -> Self {
        let path = Self::path();
        fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec_pretty(self)?;
        fs::write(&path, bytes).context("cannot write settings")?;
        Ok(())
    }

    pub fn set_token(&mut self, token: &str) -> Result<()> {
        if token.is_empty() {
            self.token_sealed.clear();
            return Ok(());
        }
        let sealed = machine::protect_for_machine(token.as_bytes())?;
        self.token_sealed = B64.encode(sealed);
        Ok(())
    }

    pub fn token(&self) -> Option<String> {
        if self.token_sealed.is_empty() {
            return None;
        }
        let sealed = B64.decode(&self.token_sealed).ok()?;
        let raw = machine::unprotect_for_machine(&sealed).ok()?;
        String::from_utf8(raw).ok()
    }

    pub fn sync_config(&self) -> Option<crate::github::SyncConfig> {
        let token = self.token()?;
        if token.trim().is_empty() || self.github_owner.trim().is_empty() {
            return None;
        }
        Some(crate::github::SyncConfig {
            token,
            owner: self.github_owner.clone(),
            repo: if self.github_repo.is_empty() {
                "acctvault-vault".into()
            } else {
                self.github_repo.clone()
            },
            path: if self.github_path.is_empty() {
                "vault.av".into()
            } else {
                self.github_path.clone()
            },
            branch: if self.github_branch.is_empty() {
                "main".into()
            } else {
                self.github_branch.clone()
            },
            auto_sync: self.auto_sync,
            proxy: self.proxy.clone(),
        })
    }
}
