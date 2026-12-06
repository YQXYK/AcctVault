use anyhow::Result;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};

const API: &str = "https://api.github.com";
const USER_AGENT: &str = "AcctVault/0.1";

#[derive(Debug, thiserror::Error)]
pub enum GithubError {
    #[error("GitHub 认证失败，请检查令牌")]
    Unauthorized,
    #[error("GitHub 拒绝请求：{0}")]
    Api(String),
    #[error("网络错误：{0}")]
    Network(String),
}

impl From<anyhow::Error> for GithubError {
    fn from(v: anyhow::Error) -> Self {
        GithubError::Network(v.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncConfig {
    pub token: String,
    pub owner: String,
    pub repo: String,
    pub path: String,
    pub branch: String,
    #[serde(default)]
    pub auto_sync: bool,
    #[serde(default)]
    pub proxy: String,
}

impl SyncConfig {
    pub fn new(token: String, owner: String) -> Self {
        Self {
            token,
            repo: "acctvault-vault".into(),
            owner,
            path: "vault.av".into(),
            branch: "main".into(),
            auto_sync: true,
            proxy: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteFile {
    pub sha: String,
    pub content: Vec<u8>,
}

#[derive(Debug, Deserialize)]
struct User {
    login: String,
}

#[derive(Debug, Deserialize)]
struct ContentResponse {
    content: Option<String>,
    encoding: Option<String>,
    sha: String,
}

#[derive(Debug, Deserialize)]
struct RepoInfo {
    private: bool,
    #[serde(default)]
    default_branch: String,
}

fn request(agent: &ureq::Agent, token: &str, method: &str, url: &str) -> ureq::Request {
    let base = agent
        .request(method, url)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/vnd.github+json")
        .set("X-GitHub-Api-Version", "2022-11-28");
    if token.is_empty() {
        base
    } else {
        base.set("Authorization", &format!("Bearer {token}"))
    }
}

fn agent(proxy: &str) -> ureq::Agent {
    let mut builder = ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(10))
        .timeout_read(std::time::Duration::from_secs(30));
    if !proxy.trim().is_empty() {
        if let Ok(parsed) = ureq::Proxy::new(proxy.trim()) {
            builder = builder.proxy(parsed);
        }
    }
    builder.build()
}

fn map_error(err: ureq::Error) -> GithubError {
    match err {
        ureq::Error::Status(401, _) | ureq::Error::Status(403, _) => GithubError::Unauthorized,
        ureq::Error::Status(code, resp) => {
            let body = resp.into_string().unwrap_or_default();
            GithubError::Api(format!("HTTP {code}: {body}"))
        }
        ureq::Error::Transport(t) => GithubError::Network(t.to_string()),
    }
}

/// Result of a successful bind operation.
#[derive(Debug, Clone)]
pub struct BindResult {
    pub owner: String,
    pub repo: String,
    pub branch: String,
    pub token: String,
}

/// Check whether the `gh` CLI is available on PATH.
pub fn gh_available() -> bool {
    std::process::Command::new("gh")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
}

const DEFAULT_REPO: &str = "acctvault-vault";
const DEFAULT_BRANCH: &str = "main";

const REQUIRED_SCOPES: &str = "repo,read:user";

/// Check whether gh CLI is already authenticated.
pub fn gh_logged_in() -> bool {
    std::process::Command::new("gh")
        .args(["auth", "status"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Get the token from gh CLI (must be logged in).
pub fn gh_token() -> Result<String, GithubError> {
    let output = std::process::Command::new("gh")
        .args(["auth", "token"])
        .output()
        .map_err(|e| GithubError::Network(format!("无法执行 gh: {e}")))?;
    if !output.status.success() {
        return Err(GithubError::Api(
            String::from_utf8_lossy(&output.stderr).to_string(),
        ));
    }
    let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if token.is_empty() {
        return Err(GithubError::Api("gh auth token 返回空令牌".into()));
    }
    Ok(token)
}

/// Launch gh auth login --web to authenticate via browser.
/// This blocks until the user completes the browser auth flow.
/// Returns the token on success.
pub fn gh_login_web() -> Result<String, GithubError> {
    log::info!("launching gh auth login --web");
    let status = std::process::Command::new("gh")
        .args([
            "auth",
            "login",
            "--web",
            "--git-protocol",
            "https",
            "--scopes",
            REQUIRED_SCOPES,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .status()
        .map_err(|e| GithubError::Network(format!("无法执行 gh auth login: {e}")))?;
    if !status.success() {
        return Err(GithubError::Api("gh auth login 失败".into()));
    }
    gh_token()
}

/// Full bind flow using gh CLI: login via browser, then create repo + README.
pub fn bind_via_gh() -> Result<BindResult, GithubError> {
    let token = if gh_logged_in() {
        log::info!("gh already authenticated, reusing token");
        gh_token()?
    } else {
        gh_login_web()?
    };
    bind(&token, "")
}

const README_CONTENT: &str = "# AcctVault 加密备份仓库\n\
\n\
⚠️ **请勿删除此仓库！**\n\
\n\
本仓库由 AcctVault 自动创建，用于保存加密后的账户保险库文件 `vault.av`。\n\
\n\
- 仓库为**私有**，仅你本人可访问。\n\
- 文件 `vault.av` 是加密密文，没有 AcctVault 程序 + 你的密码 + 恢复码无法解密。\n\
- 删除本仓库将导致云端备份丢失，无法恢复。\n\
- 请勿手动修改或重命名 `vault.av`。\n";

/// Bind to GitHub: validate token, fetch username, create private repo,
/// and upload a README explaining the repo's purpose.
pub fn bind(token: &str, proxy: &str) -> Result<BindResult, GithubError> {
    // Validate token and get username
    let owner = whoami(token, proxy)?;
    let a = agent(proxy);

    let repo = DEFAULT_REPO;
    let url = format!("{API}/repos/{owner}/{repo}");

    // Check if repo already exists
    let branch = match request(&a, token, "GET", &url).call() {
        Ok(resp) => {
            let info: RepoInfo = resp
                .into_json()
                .map_err(|e| GithubError::Api(e.to_string()))?;
            if !info.private {
                return Err(GithubError::Api(
                    "同名仓库已存在但不是私有仓库，请先在 GitHub 上处理".into(),
                ));
            }
            log::info!("github bind: repo already exists, reusing");
            if info.default_branch.is_empty() {
                DEFAULT_BRANCH.to_string()
            } else {
                info.default_branch
            }
        }
        Err(ureq::Error::Status(404, _)) => {
            // Create the repo
            let body = serde_json::json!({
                "name": repo,
                "private": true,
                "auto_init": true,
                "description": "AcctVault encrypted vault backup — 请勿删除",
            });
            request(&a, token, "POST", &format!("{API}/user/repos"))
                .send_json(body)
                .map_err(map_error)?;
            log::info!("github bind: private repo created");
            DEFAULT_BRANCH.to_string()
        }
        Err(e) => return Err(map_error(e)),
    };

    // Upload README warning file
    let readme_url = format!("{API}/repos/{owner}/{repo}/contents/README.md");
    let readme_body = serde_json::json!({
        "message": "AcctVault: 添加仓库说明文档",
        "content": B64.encode(README_CONTENT.as_bytes()),
        "branch": branch,
    });
    // If README already exists, we need its SHA; otherwise just PUT.
    match request(&a, token, "GET", &readme_url)
        .query("ref", &branch)
        .call()
    {
        Ok(resp) => {
            let parsed: ContentResponse = resp
                .into_json()
                .map_err(|e| GithubError::Api(e.to_string()))?;
            let mut body = readme_body.clone();
            body["sha"] = serde_json::Value::String(parsed.sha);
            let _ = request(&a, token, "PUT", &readme_url).send_json(body);
        }
        Err(ureq::Error::Status(404, _)) => {
            let _ = request(&a, token, "PUT", &readme_url).send_json(readme_body);
        }
        Err(_) => {}
    }

    Ok(BindResult {
        owner,
        repo: repo.to_string(),
        branch,
        token: token.to_string(),
    })
}

pub fn whoami(token: &str, proxy: &str) -> Result<String, GithubError> {
    let resp = request(&agent(proxy), token, "GET", &format!("{API}/user"))
        .call()
        .map_err(map_error)?;
    let user: User = resp
        .into_json()
        .map_err(|e| GithubError::Api(e.to_string()))?;
    Ok(user.login)
}

pub fn ensure_private_repo(config: &SyncConfig) -> Result<(), GithubError> {
    let a = agent(&config.proxy);
    let url = format!("{API}/repos/{}/{}", config.owner, config.repo);
    match request(&a, &config.token, "GET", &url).call() {
        Ok(resp) => {
            let info: RepoInfo = resp
                .into_json()
                .map_err(|e| GithubError::Api(e.to_string()))?;
            if !info.private {
                return Err(GithubError::Api(
                    "同名仓库已存在但不是私有仓库，请改名或手动设为私有".into(),
                ));
            }
            Ok(())
        }
        Err(ureq::Error::Status(404, _)) => {
            let body = serde_json::json!({
                "name": config.repo,
                "private": true,
                "auto_init": true,
                "description": "AcctVault encrypted vault",
            });
            request(&a, &config.token, "POST", &format!("{API}/user/repos"))
                .send_json(body)
                .map_err(map_error)?;
            Ok(())
        }
        Err(e) => Err(map_error(e)),
    }
}

pub fn fetch_remote(config: &SyncConfig) -> Result<Option<RemoteFile>, GithubError> {
    let url = content_url(config);
    match request(&agent(&config.proxy), &config.token, "GET", &url)
        .query("ref", &config.branch)
        .call()
    {
        Ok(resp) => {
            let parsed: ContentResponse = resp
                .into_json()
                .map_err(|e| GithubError::Api(e.to_string()))?;
            let encoded = parsed.content.unwrap_or_default();
            let encoding = parsed.encoding.unwrap_or_else(|| "base64".into());
            let content = if encoding == "base64" {
                B64.decode(encoded.split_whitespace().collect::<String>())
                    .map_err(|e| GithubError::Api(e.to_string()))?
            } else {
                encoded.into_bytes()
            };
            Ok(Some(RemoteFile {
                sha: parsed.sha,
                content,
            }))
        }
        Err(ureq::Error::Status(404, _)) => Ok(None),
        Err(e) => Err(map_error(e)),
    }
}

pub fn push_remote(
    config: &SyncConfig,
    data: &[u8],
    message: &str,
    expected_sha: Option<&str>,
) -> Result<Option<String>, GithubError> {
    let mut body = serde_json::json!({
        "message": message,
        "content": B64.encode(data),
        "branch": config.branch,
    });
    if let Some(sha) = expected_sha {
        body["sha"] = serde_json::Value::String(sha.to_string());
    }
    let resp = request(
        &agent(&config.proxy),
        &config.token,
        "PUT",
        &content_url(config),
    )
    .send_json(body);
    match resp {
        Ok(r) => {
            let v: serde_json::Value =
                r.into_json().map_err(|e| GithubError::Api(e.to_string()))?;
            Ok(v.get("content")
                .and_then(|c| c.get("sha"))
                .and_then(|s| s.as_str())
                .map(|s| s.to_string()))
        }
        Err(ureq::Error::Status(409, _)) => {
            Err(GithubError::Api("远端已被更新，需要先拉取".into()))
        }
        Err(e) => Err(map_error(e)),
    }
}

fn content_url(config: &SyncConfig) -> String {
    format!(
        "{API}/repos/{}/{}/contents/{}",
        config.owner, config.repo, config.path
    )
}

pub fn validate_config(config: &SyncConfig) -> Result<(), GithubError> {
    if config.token.trim().is_empty() {
        return Err(GithubError::Api("GitHub 令牌为空".into()));
    }
    if config.owner.trim().is_empty() || config.repo.trim().is_empty() {
        return Err(GithubError::Api("仓库所有者或仓库名称为空".into()));
    }
    Ok(())
}

pub fn upload_vault(config: &SyncConfig, vault_bytes: &[u8]) -> Result<(), GithubError> {
    validate_config(config)?;
    ensure_private_repo(config)?;
    let remote = fetch_remote(config)?;
    let sha = remote.as_ref().map(|r| r.sha.clone());
    match push_remote(
        config,
        vault_bytes,
        "Update encrypted vault",
        sha.as_deref(),
    ) {
        Ok(_) => Ok(()),
        Err(GithubError::Api(message)) if message.contains("422") => {
            let branch = repo_default_branch(config)?;
            if branch == config.branch {
                return Err(GithubError::Api(message));
            }
            let mut fallback = config.clone();
            fallback.branch = branch;
            let remote = fetch_remote(&fallback)?;
            push_remote(
                &fallback,
                vault_bytes,
                "Update encrypted vault",
                remote.as_ref().map(|r| r.sha.as_str()),
            )?;
            Ok(())
        }
        Err(error) => Err(error),
    }
}

fn repo_default_branch(config: &SyncConfig) -> Result<String, GithubError> {
    let url = format!("{API}/repos/{}/{}", config.owner, config.repo);
    let resp = request(&agent(&config.proxy), &config.token, "GET", &url)
        .call()
        .map_err(map_error)?;
    let info: RepoInfo = resp
        .into_json()
        .map_err(|e| GithubError::Api(e.to_string()))?;
    if info.default_branch.is_empty() {
        Ok("main".into())
    } else {
        Ok(info.default_branch)
    }
}

pub fn download_vault(config: &SyncConfig) -> Result<Option<Vec<u8>>, GithubError> {
    validate_config(config)?;
    let remote = fetch_remote(config)?;
    Ok(remote.map(|r| r.content).filter(|c| !c.is_empty()))
}
