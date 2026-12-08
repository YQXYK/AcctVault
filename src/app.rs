use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, FontFamily, FontId, Margin, Rect, RichText, Sense, Stroke, Vec2,
};
use image::RgbaImage;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use zeroize::{Zeroize, Zeroizing};

#[cfg(windows)]
use arboard::SetExtWindows;

use crate::autostart;
use crate::extract::Draft;
use crate::github;
use crate::icons::{self, Icon};
use crate::markdown;
use crate::ocr;
use crate::settings::Settings;
use crate::theme::{self, Palette, ThemeMode};
use crate::update;
use crate::vault::{Entry, UnlockFactor, Vault, VaultError};

enum Mode {
    Setup,
    Recovery,
    Unlock,
    Main,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UnlockTab {
    Password,
    Recovery,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Github,
    Security,
    About,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MainPage {
    Vault,
    Settings,
    Devices,
}

#[derive(Clone, Default)]
struct EditForm {
    id: Option<String>,
    platform: String,
    url: String,
    username: String,
    password: String,
    note: String,
    tags: String,
    custom_fields: Vec<(String, String)>,
}

impl EditForm {
    fn from_entry(entry: &Entry) -> Self {
        Self {
            id: Some(entry.id.clone()),
            platform: entry.platform.clone(),
            url: entry.url.clone(),
            username: entry.username.clone(),
            password: entry.password.clone(),
            note: entry.note.clone(),
            tags: entry.tags.join(", "),
            custom_fields: entry.custom_fields.clone(),
        }
    }

    fn from_draft(draft: &Draft) -> Self {
        Self {
            id: None,
            platform: draft.platform.clone(),
            url: draft.url.clone(),
            username: draft.username.clone(),
            password: draft.password.clone(),
            note: draft.note.clone(),
            tags: String::new(),
            custom_fields: Vec::new(),
        }
    }

    fn tags(&self) -> Vec<String> {
        self.tags
            .split(',')
            .map(|tag| tag.trim())
            .filter(|tag| !tag.is_empty())
            .map(|tag| tag.to_string())
            .collect()
    }
}

impl Drop for EditForm {
    fn drop(&mut self) {
        self.password.zeroize();
    }
}

enum Overlay {
    None,
    OcrBusy,
    Confirm { form: EditForm, raw: String },
    Edit(EditForm),
    Delete(String),
    ExportWarn,
}

enum Task {
   Ocr(Result<(String, Vec<ocr::Line>), String>),
    SyncFetched(Result<Option<github::RemoteFile>, String>),
    SyncPushed(Result<Option<String>, String>),
    Whoami(Result<String, String>),
    Bind(Result<github::BindResult, String>),
    UpdateChecked(Result<Option<update::Release>, String>),
}

struct TrayIds {
    show: MenuId,
    shot: MenuId,
    quit: MenuId,
}

pub struct App {
    vault: Option<Vault>,
    vault_path: PathBuf,
    mode: Mode,
    overlay: Overlay,
    settings: Settings,
    theme: ThemeMode,
    applied_theme: Option<ThemeMode>,
    settings_tab: SettingsTab,
    page: MainPage,

    setup_password: String,
    setup_confirm: String,
    setup_error: String,
    recovery_code: Option<String>,
    recovery_saved: bool,

    unlock_tab: UnlockTab,
    unlock_password: String,
    unlock_code: String,
    unlock_error: String,
    machine_enrolled: bool,

    search: String,
    selected: Option<String>,
    reveal_password: bool,

    token_input: String,
    revoke_password: String,
    revoke_code: String,
    change_old: String,
    change_new: String,
    change_confirm: String,
    recovery_password: String,
    new_recovery: Option<String>,
    export_confirm: String,

    status: Option<(String, Instant, bool)>,
    latest_release: Option<update::Release>,
    update_checking: bool,
    syncing: bool,
    sync_force: bool,
    pending_sync_message: Option<String>,
    pending_base: Option<(u64, Vec<Entry>)>,
    binding: bool,
    gh_installed: bool,

    clipboard_secret: String,
    clipboard_clear_at: Option<Instant>,

    tx: Sender<Task>,
    rx: Receiver<Task>,

    #[allow(dead_code)]
    tray: Option<tray_icon::TrayIcon>,
    hotkey_manager: Option<global_hotkey::GlobalHotKeyManager>,
    hotkey_label: String,
    show_flag: Arc<AtomicBool>,
    capture_flag: Arc<AtomicBool>,
    hwnd: Option<isize>,
    titlebar_check: Instant,
    last_activity: Instant,

    quitting: bool,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        autostart_mode: bool,
        show_event: Option<isize>,
    ) -> Self {
        let settings = Settings::load();
        let theme = settings.theme;
        theme::install_fonts(&cc.egui_ctx);
        theme::apply(&cc.egui_ctx, theme);
        let vault_path = Vault::default_path();
        let exists = Vault::exists(&vault_path);
        let machine_enrolled = exists && Vault::machine_enrolled(&vault_path);
        let mode = if exists { Mode::Unlock } else { Mode::Setup };
        let latest_release = settings.latest_release.as_deref().and_then(|tag| {
            let version = update::Version::parse(tag)?;
            (version > update::current_version()).then(|| update::Release {
                version,
                tag: tag.to_string(),
                html_url: settings.latest_release_url.clone().unwrap_or_default(),
                published_at: String::new(),
                zip_name: None,
            })
        });
        log::info!(
            "app init: theme={:?}, vault_exists={exists}, machine_enrolled={machine_enrolled}",
            theme
        );

        let (tx, rx) = channel();
        let (tray, tray_ids) = setup_tray();
        let (hotkey_manager, hotkey_id, hotkey_label) = setup_hotkey();
        let hwnd = window_handle(cc);
        set_titlebar_dark(hwnd, theme.is_dark());

        if autostart_mode && tray.is_some() {
            cc.egui_ctx
                .send_viewport_cmd(egui::ViewportCommand::Visible(false));
            trim_working_set();
        }

        let show_flag = Arc::new(AtomicBool::new(false));
        let capture_flag = Arc::new(AtomicBool::new(false));
        spawn_listeners(
            cc.egui_ctx.clone(),
            hotkey_id,
            tray_ids.as_ref(),
            hwnd,
            show_flag.clone(),
            capture_flag.clone(),
        );

        if let Some(event) = show_event {
            let flag = show_flag.clone();
            let ctx = cc.egui_ctx.clone();
            std::thread::spawn(move || loop {
                let handle = windows::Win32::Foundation::HANDLE(event as *mut core::ffi::c_void);
                let result = unsafe {
                    windows::Win32::System::Threading::WaitForSingleObject(
                        handle,
                        windows::Win32::System::Threading::INFINITE,
                    )
                };
                if result == windows::Win32::Foundation::WAIT_OBJECT_0 {
                    show_window_direct(hwnd);
                    flag.store(true, Ordering::SeqCst);
                    ctx.request_repaint();
                }
            });
        }

        Self {
            vault: None,
            vault_path,
            mode,
            overlay: Overlay::None,
            settings,
            theme,
            applied_theme: Some(theme),
            settings_tab: SettingsTab::Github,
            page: MainPage::Vault,
            setup_password: String::new(),
            setup_confirm: String::new(),
            setup_error: String::new(),
            recovery_code: None,
            recovery_saved: false,
            unlock_tab: UnlockTab::Password,
            unlock_password: String::new(),
            unlock_code: String::new(),
            unlock_error: String::new(),
            machine_enrolled,
            search: String::new(),
            selected: None,
            reveal_password: false,
            token_input: String::new(),
            revoke_password: String::new(),
            revoke_code: String::new(),
            change_old: String::new(),
            change_new: String::new(),
            change_confirm: String::new(),
            recovery_password: String::new(),
            new_recovery: None,
            export_confirm: String::new(),
            status: None,
            latest_release,
            update_checking: false,
            syncing: false,
            sync_force: false,
            pending_sync_message: None,
            pending_base: None,
            binding: false,
            gh_installed: github::gh_available(),
            clipboard_secret: String::new(),
            clipboard_clear_at: None,
            tx,
            rx,
            tray,
            hotkey_manager,
            hotkey_label,
            show_flag,
            capture_flag,
            hwnd,
            titlebar_check: Instant::now(),
            last_activity: Instant::now(),
            quitting: false,
        }
    }

    fn set_status(&mut self, message: impl Into<String>, ok: bool) {
        self.status = Some((message.into(), Instant::now(), ok));
    }

    fn copy_secret(&mut self, ctx: &egui::Context, text: String) {
        let copied = arboard::Clipboard::new()
            .and_then(|mut clipboard| {
                clipboard
                    .set()
                    .exclude_from_monitoring()
                    .text(text.clone())
            });
        match copied {
            Ok(()) => {
                self.clipboard_secret.zeroize();
                self.clipboard_secret = text;
                self.clipboard_clear_at = Some(Instant::now() + Duration::from_secs(30));
                ctx.request_repaint_after(Duration::from_secs(30));
                self.set_status("已复制，30 秒后自动清除剪贴板", true);
            }
            Err(error) => {
                log::warn!("clipboard write failed: {error}");
                self.set_status("复制失败", false);
            }
        }
    }

    fn tick_clipboard(&mut self, ctx: &egui::Context) {
        let Some(at) = self.clipboard_clear_at else {
            return;
        };
        let now = Instant::now();
        if now < at {
            ctx.request_repaint_after(at - now);
            return;
        }
        self.clear_own_clipboard();
    }

    fn clear_own_clipboard(&mut self) {
        if self.clipboard_clear_at.is_none() {
            self.clipboard_secret.zeroize();
            return;
        }
        if let Ok(mut clipboard) = arboard::Clipboard::new() {
            let ours = clipboard
                .get_text()
                .map(|text| text == self.clipboard_secret)
                .unwrap_or(false);
            if ours {
                let _ = clipboard.clear();
            }
        }
        self.clipboard_secret.zeroize();
        self.clipboard_clear_at = None;
    }

    fn lock(&mut self, ctx: &egui::Context) {
        if self.vault.take().is_none() {
            return;
        }
        log::info!("vault locked");
        self.mode = Mode::Unlock;
        self.overlay = Overlay::None;
        self.selected = None;
        self.reveal_password = false;
        self.search.clear();
        self.unlock_password.zeroize();
        self.unlock_code.zeroize();
        self.unlock_error.clear();
        self.change_old.zeroize();
        self.change_new.zeroize();
        self.change_confirm.zeroize();
        self.recovery_password.zeroize();
        if let Some(mut code) = self.new_recovery.take() {
            code.zeroize();
        }
        self.revoke_password.zeroize();
        self.revoke_code.zeroize();
        self.token_input.zeroize();
        self.pending_base = None;
        self.sync_force = false;
        self.machine_enrolled = Vault::machine_enrolled(&self.vault_path);
        self.clear_own_clipboard();
        self.set_status("已锁定，需要重新解锁", true);
        ctx.request_repaint();
    }

    fn palette(&self) -> Palette {
        Palette::for_mode(self.theme)
    }

    fn toggle_theme(&mut self, ctx: &egui::Context) {
        self.theme = self.theme.toggle();
        log::info!("theme switched to {:?}", self.theme);
        self.settings.theme = self.theme;
        theme::apply(ctx, self.theme);
        self.applied_theme = Some(self.theme);
        set_titlebar_dark(self.hwnd, self.theme.is_dark());
        let _ = self.settings.save();
    }

    fn show_window(&self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn poll_events(&mut self, ctx: &egui::Context) {
        if self.show_flag.swap(false, Ordering::SeqCst) {
            self.show_window(ctx);
        }
        if self.capture_flag.swap(false, Ordering::SeqCst) {
            self.import_image_dialog(ctx);
        }
    }

    fn poll_tasks(&mut self, ctx: &egui::Context) {
        while let Ok(task) = self.rx.try_recv() {
            match task {
               Task::Ocr(Ok((text, lines))) => {
                   if !matches!(self.mode, Mode::Main) {
                       continue;
                   }
                   log::info!(
                       "ocr completed: {} chars, {} lines",
                       text.chars().count(),
                       lines.len()
                   );
                   let draft = Draft::from_lines(&lines);
                   let empty = draft.platform.is_empty()
                       && draft.url.is_empty()
                       && draft.username.is_empty()
                       && draft.password.is_empty();
                   if empty && text.trim().is_empty() {
                       log::warn!("ocr produced no text");
                       self.overlay = Overlay::None;
                       self.set_status("没有从图片中识别到文字，换一张更清晰的截图试试", false);
                       return;
                   }
                   if empty {
                       log::warn!("ocr text found but no account fields matched");
                   }
                   self.overlay = Overlay::Confirm {
                       form: EditForm::from_draft(&draft),
                       raw: text,
                   };
               }
                Task::Ocr(Err(error)) => {
                    if !matches!(self.mode, Mode::Main) {
                        continue;
                    }
                    log::warn!("ocr failed: {error}");
                    self.overlay = Overlay::None;
                    self.set_status(format!("识别失败：{error}"), false);
                }
                Task::SyncFetched(Ok(remote)) => self.on_sync_fetched(ctx, remote),
                Task::SyncFetched(Err(error)) => {
                    log::warn!("sync fetch failed: {error}");
                    self.syncing = false;
                    self.set_status(format!("同步失败：{error}"), false);
                }
                Task::SyncPushed(Ok(sha)) => {
                    log::info!("sync completed");
                    let mut base_saved = false;
                    if let Some(vault) = &self.vault {
                        let result = if let Some((epoch, entries)) = self.pending_base.take() {
                            vault.save_sync_base_entries(sha.as_deref(), epoch, &entries)
                        } else {
                            vault.save_sync_base(sha.as_deref())
                        };
                        base_saved = result.is_ok();
                    }
                    self.syncing = false;
                    let message = self
                        .pending_sync_message
                        .take()
                        .unwrap_or_else(|| "已同步到 GitHub 私有仓库".into());
                    self.set_status(message, true);
                    let dirty = base_saved
                        && sha.is_some()
                        && self
                            .vault
                            .as_ref()
                            .map(|vault| !vault.sync_clean())
                            .unwrap_or(false);
                    if dirty {
                        self.begin_sync(ctx);
                    }
                }
                Task::SyncPushed(Err(error)) => {
                    log::warn!("sync push failed: {error}");
                    self.syncing = false;
                    self.pending_sync_message = None;
                    self.pending_base = None;
                    self.set_status(format!("同步失败：{error}"), false);
                }
                Task::Whoami(Ok(user)) => {
                    log::info!("github connection ok");
                    self.set_status(format!("GitHub 连接成功，账号 {user}"), true);
                }
                Task::Whoami(Err(error)) => {
                    log::warn!("github connection failed: {error}");
                    self.set_status(format!("GitHub 连接失败：{error}"), false);
                }
                Task::Bind(Ok(result)) => {
                    log::info!(
                        "github bind ok: owner={}, repo={}, branch={}",
                        result.owner,
                        result.repo,
                        result.branch
                    );
                    self.binding = false;
                    self.settings.github_owner = result.owner.clone();
                    self.settings.github_repo = result.repo.clone();
                    self.settings.github_branch = result.branch.clone();
                    self.settings.github_path = "vault.av".into();
                   // Save the token from the bind result (covers both gh flow and manual entry)
                   if !result.token.is_empty() {
                       if let Err(error) = self.settings.set_token(&result.token) {
                           self.set_status(format!("令牌保存失败：{error}"), false);
                           return;
                       }
                    }
                   self.token_input.clear();
                    let _ = self.settings.save();
                    self.set_status(
                        "GitHub 绑定成功，已自动创建私有仓库并上传说明文档",
                        true,
                    );
                }
                Task::Bind(Err(error)) => {
                    log::warn!("github bind failed: {error}");
                    self.binding = false;
                    self.set_status(format!("GitHub 绑定失败：{error}"), false);
                }
                Task::UpdateChecked(Ok(release)) => {
                    self.update_checking = false;
                    self.latest_release = release.clone();
                    self.settings.latest_release = release.as_ref().map(|r| r.tag.clone());
                    self.settings.latest_release_url =
                        release.as_ref().map(|r| r.html_url.clone());
                    let _ = self.settings.save();
                    let announced = self
                        .status
                        .as_ref()
                        .map(|(message, at, _)| {
                            message.contains("检查更新") && at.elapsed() < Duration::from_secs(5)
                        })
                        .unwrap_or(false);
                    match &release {
                        Some(release) => {
                            log::info!("update available: {}", release.tag);
                            if announced {
                                self.set_status(
                                    format!("发现新版本 {}", release.tag),
                                    true,
                                );
                            }
                        }
                        None => {
                            log::info!("already on the latest release");
                            if announced {
                                self.set_status(
                                    format!("已是最新版本 {}", update::current_version()),
                                    true,
                                );
                            }
                        }
                    }
                }
                Task::UpdateChecked(Err(error)) => {
                    self.update_checking = false;
                    log::warn!("update check failed: {error}");
                    if self
                        .status
                        .as_ref()
                        .map(|(message, at, _)| {
                            message.contains("检查更新") && at.elapsed() < Duration::from_secs(3)
                        })
                        .unwrap_or(false)
                    {
                        self.set_status(format!("检查更新失败：{error}"), false);
                    }
                }
            }
        }
    }

    fn handle_close(&mut self, ctx: &egui::Context) {
        if ctx.input(|input| input.viewport().close_requested()) && !self.quitting {
            if self.tray.is_none() && self.hotkey_manager.is_none() {
                log::info!("closing app because tray and hotkey are unavailable");
                self.quitting = true;
                return;
            }
            log::debug!("window hidden to tray");
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            trim_working_set();
        }
    }

    fn import_image_dialog(&mut self, ctx: &egui::Context) {
        if self.vault.is_none() {
            self.set_status("请先解锁保险库", false);
            return;
        }
        if !matches!(self.overlay, Overlay::None) {
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .add_filter("图片", &["png", "jpg", "jpeg", "bmp"])
            .pick_file()
        else {
            return;
        };
        self.import_image_path(ctx, &path);
    }

    fn import_image_path(&mut self, ctx: &egui::Context, path: &Path) {
        log::info!("image import requested");
        match image::open(path) {
            Ok(image) => self.run_ocr(ctx, image.to_rgba8()),
            Err(error) => {
                log::warn!("image load failed: {error}");
                self.set_status("无法读取这张图片", false);
            }
        }
    }

    fn paste_image(&mut self, ctx: &egui::Context) {
        if self.vault.is_none() {
            self.set_status("请先解锁保险库", false);
            return;
        }
        let clipboard = arboard::Clipboard::new();
        let image = clipboard.and_then(|mut clipboard| clipboard.get_image());
        match image {
            Ok(data) => {
                let width = data.width as u32;
                let height = data.height as u32;
                match RgbaImage::from_raw(width, height, data.bytes.into_owned()) {
                    Some(image) => {
                        log::info!("image pasted from clipboard");
                        self.run_ocr(ctx, image);
                    }
                    None => self.set_status("剪贴板图片格式无法识别", false),
                }
            }
            Err(error) => {
                log::warn!("clipboard image unavailable: {error}");
                self.set_status("剪贴板中没有图片", false);
            }
        }
    }

    fn run_ocr(&mut self, ctx: &egui::Context, image: RgbaImage) {
        if image.width() == 0 || image.height() == 0 {
            self.set_status("图片尺寸无效", false);
            return;
        }
        self.overlay = Overlay::OcrBusy;
        self.page = MainPage::Vault;
        log::info!("image OCR started: {}x{}", image.width(), image.height());
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
           let result = ocr::recognize_lines(&image)
               .map(|lines| {
                   let text = lines
                       .iter()
                       .map(|line| line.text.as_str())
                       .collect::<Vec<_>>()
                       .join("\n");
                   (text, lines)
               })
               .map_err(|e| e.to_string());
            let _ = tx.send(Task::Ocr(result));
            ctx.request_repaint();
        });
    }
    fn maybe_sync(&mut self, ctx: &egui::Context) {
        if self.syncing || !self.settings.auto_sync {
            return;
        }
        self.begin_sync(ctx);
    }

    fn maybe_check_update(&mut self, ctx: &egui::Context) {
        if self.update_checking || !self.settings.update_check {
            return;
        }
        if !update_check_due(self.settings.last_update_check, chrono::Utc::now().timestamp()) {
            return;
        }
        self.start_update_check(ctx);
    }

    fn start_update_check(&mut self, ctx: &egui::Context) {
        if self.update_checking {
            return;
        }
        self.update_checking = true;
        self.settings.last_update_check = chrono::Utc::now().timestamp();
        let _ = self.settings.save();
        let proxy = self.settings.proxy.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = update::check(&proxy).map_err(|error| error.to_string());
            let _ = tx.send(Task::UpdateChecked(result));
            ctx.request_repaint();
        });
    }

    fn begin_sync(&mut self, ctx: &egui::Context) {
        if self.syncing {
            return;
        }
        let Some(config) = self.settings.sync_config() else {
            return;
        };
        log::info!("sync started (fetching remote)");
        self.syncing = true;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = github::fetch_remote(&config).map_err(|e| e.to_string());
            let _ = tx.send(Task::SyncFetched(result));
            ctx.request_repaint();
        });
    }

    fn on_sync_fetched(&mut self, ctx: &egui::Context, remote: Option<github::RemoteFile>) {
        let Some(config) = self.settings.sync_config() else {
            self.syncing = false;
            return;
        };
        if self.vault.is_none() {
            self.syncing = false;
            return;
        }

        let force = std::mem::take(&mut self.sync_force);
        let mut message = "已同步到 GitHub 私有仓库".to_string();

        if !force {
            if let Some(remote) = &remote {
                let base_sha = self
                    .vault
                    .as_ref()
                    .and_then(|vault| vault.sync_base_sha());
                let already_synced = base_sha.as_deref() == Some(remote.sha.as_str());
                let clean = self
                    .vault
                    .as_ref()
                    .map(|vault| vault.sync_clean())
                    .unwrap_or(false);
                if already_synced && clean {
                    self.syncing = false;
                    self.set_status("已是最新，无需同步", true);
                    return;
                }
                if !already_synced {
                    let result = self
                        .vault
                        .as_mut()
                        .expect("vault checked above")
                        .merge_remote(&remote.content, Some(&remote.sha));
                    match result {
                        Ok(report) => {
                            if report.changed() {
                                message = format!(
                                    "已合并远端改动：新增 {}、更新 {}、删除 {}、冲突 {}",
                                    report.added, report.updated, report.deleted, report.conflicts
                                );
                                if report.conflicts > 0 {
                                    message.push_str("（冲突条目已保留副本）");
                                }
                            }
                            if report.adopted_remote_keys {
                                message.push_str("；已采用远端的密码/恢复码设置");
                            }
                        }
                        Err(error) => {
                            log::warn!("sync merge rejected: {error}");
                            self.syncing = false;
                            self.set_status(format!("同步已跳过：{error}"), false);
                            return;
                        }
                    }
                }
            }
        }

        let Ok(bytes) = std::fs::read(&self.vault_path) else {
            log::warn!("sync skipped: cannot read vault file");
            self.syncing = false;
            self.set_status("同步失败：无法读取本地保险库", false);
            return;
        };
        let expected = remote.map(|remote| remote.sha);
        if let Some(vault) = &self.vault {
            self.pending_base = Some((vault.epoch(), vault.entries().to_vec()));
        }
        self.pending_sync_message = Some(message);
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result =
                github::push_vault(&config, &bytes, expected.as_deref()).map_err(|e| e.to_string());
            let _ = tx.send(Task::SyncPushed(result));
            ctx.request_repaint();
        });
    }

    fn try_unlock(&mut self, ctx: &egui::Context) {
        let factor = match self.unlock_tab {
            UnlockTab::Password => UnlockFactor::Password(&self.unlock_password),
            UnlockTab::Recovery => UnlockFactor::Recovery(&self.unlock_code),
        };
        match Vault::open(&self.vault_path, factor) {
            Ok(vault) => {
                self.vault = Some(vault);
                self.mode = Mode::Main;
                self.unlock_password.clear();
                self.unlock_code.clear();
                self.unlock_error.clear();
                log::info!("vault unlocked");
                self.maybe_sync(ctx);
            }
            Err(error) => {
                log::warn!("unlock failed: {error}");
                self.unlock_error = error.to_string();
            }
        }
    }

    fn create_vault(&mut self) {
        if self.setup_password.is_empty() {
            self.setup_error = String::from("请输入主密码");
            return;
        }
        if self.setup_password != self.setup_confirm {
            self.setup_error = "两次输入的密码不一致".into();
            return;
        }
        match Vault::create(&self.vault_path, &self.setup_password) {
            Ok((vault, code)) => {
                self.vault = Some(vault);
                self.mode = Mode::Recovery;
                self.recovery_code = Some(code);
                self.recovery_saved = false;
                self.setup_password.clear();
                self.setup_confirm.clear();
                self.setup_error.clear();
                log::info!("vault created");
            }
            Err(error) => {
                log::warn!("vault creation failed: {error}");
                self.setup_error = error.to_string();
            }
        }
    }

    fn save_new_entry(&mut self, form: &EditForm, ctx: &egui::Context) {
        let Some(vault) = &mut self.vault else {
            return;
        };
        let mut entry = Entry::new(
            form.platform.trim().to_string(),
            form.url.trim().to_string(),
            form.username.trim().to_string(),
            form.password.clone(),
        );
        entry.note = form.note.trim().to_string();
        entry.tags = form.tags();
        entry.custom_fields = form.custom_fields.clone();
        let id = entry.id.clone();
        match vault.add_entry(entry) {
            Ok(()) => {
                log::info!("entry saved: {id}");
                self.selected = Some(id);
                self.overlay = Overlay::None;
                self.maybe_sync(ctx);
            }
            Err(error) => {
                log::warn!("entry save failed: {error}");
                self.set_status(format!("保存失败：{error}"), false)
            }
        }
    }

    fn save_edit(&mut self, form: &EditForm, ctx: &egui::Context) {
        let Some(vault) = &mut self.vault else {
            return;
        };
        let Some(id) = &form.id else {
            self.set_status("条目不存在", false);
            return;
        };
        let Some(entry) = vault.entries().iter().find(|e| &e.id == id).cloned() else {
            self.set_status("条目不存在", false);
            return;
        };
        let mut entry = entry;
        entry.platform = form.platform.trim().to_string();
        entry.url = form.url.trim().to_string();
        entry.username = form.username.trim().to_string();
        entry.password = form.password.clone();
        entry.note = form.note.trim().to_string();
        entry.tags = form.tags();
        entry.custom_fields = form.custom_fields.clone();
        match vault.update_entry(entry) {
            Ok(()) => {
                log::info!("entry updated: {id}");
                self.overlay = Overlay::None;
                self.maybe_sync(ctx);
            }
            Err(error) => {
                log::warn!("entry update failed: {error}");
                self.set_status(format!("保存失败：{error}"), false)
            }
        }
    }

    fn save_settings(&mut self) {
        if !self.token_input.trim().is_empty() {
            if let Err(error) = self.settings.set_token(self.token_input.trim()) {
                self.set_status(format!("令牌保存失败：{error}"), false);
                return;
            }
            self.token_input.clear();
        }
        match self.settings.save() {
            Ok(()) => {
                log::info!("settings saved");
                let _ = autostart::set_enabled(self.settings.autostart);
                self.set_status("设置已保存", true);
            }
            Err(error) => {
                log::warn!("settings save failed: {error}");
                self.set_status(format!("设置保存失败：{error}"), false)
            }
        }
    }

    fn test_github(&mut self, ctx: &egui::Context) {
        let token = if self.token_input.trim().is_empty() {
            self.settings.token()
        } else {
            Some(self.token_input.trim().to_string())
        };
        let Some(token) = token else {
            log::warn!("github test skipped: token missing");
            self.set_status("请先填写 GitHub 访问令牌", false);
            return;
        };
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        log::info!("github connection test requested");
        let proxy = self.settings.proxy.clone();
        std::thread::spawn(move || {
            let result = github::whoami(&token, &proxy).map_err(|e| e.to_string());
            let _ = tx.send(Task::Whoami(result));
            ctx.request_repaint();
        });
    }

    fn bind_github(&mut self, ctx: &egui::Context) {
        // If gh CLI is installed and no token was manually entered, use browser auth
        if self.gh_installed
            && self.token_input.trim().is_empty()
            && self.settings.token().is_none()
        {
            log::info!("github bind via gh CLI browser flow");
            self.binding = true;
            let tx = self.tx.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let result = github::bind_via_gh().map_err(|e| e.to_string());
                let _ = tx.send(Task::Bind(result));
                ctx.request_repaint();
            });
            return;
        }
        let token = if self.token_input.trim().is_empty() {
            self.settings.token()
        } else {
            Some(self.token_input.trim().to_string())
        };
        let Some(token) = token else {
            log::warn!("github bind skipped: token missing");
            self.set_status("请先填写 GitHub 访问令牌或安装 gh CLI", false);
            return;
        };
        self.binding = true;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let proxy = self.settings.proxy.clone();
        log::info!("github bind requested (manual token)");
        std::thread::spawn(move || {
            let result = github::bind(&token, &proxy).map_err(|e| e.to_string());
            let _ = tx.send(Task::Bind(result));
            ctx.request_repaint();
        });
    }

    fn sync_now(&mut self, ctx: &egui::Context) {
        log::info!("manual sync requested");
        if !self.token_input.trim().is_empty() {
            if let Err(error) = self.settings.set_token(self.token_input.trim()) {
                self.set_status(format!("令牌保存失败：{error}"), false);
                return;
            }
            self.token_input.clear();
        }
        let _ = self.settings.save();
        if self.settings.sync_config().is_none() {
            self.set_status("请先填写 GitHub 令牌和用户名", false);
            return;
        }
        if self.syncing {
            self.set_status("同步正在进行中", false);
            return;
        }
        self.begin_sync(ctx);
    }

    fn export_markdown(&mut self) {
        let Some(vault) = &self.vault else {
            return;
        };
        let content = Zeroizing::new(markdown::render_all(vault.entries()));
        let Some(path) = rfd::FileDialog::new()
            .set_file_name("accounts.md")
            .add_filter("Markdown", &["md"])
            .save_file()
        else {
            return;
        };
        match std::fs::write(&path, content.as_bytes()) {
            Ok(()) => {
                log::info!("markdown exported");
                self.set_status(format!("已导出到 {}", path.display()), true)
            }
            Err(error) => {
                log::warn!("markdown export failed: {error}");
                self.set_status(format!("导出失败：{error}"), false)
            }
        }
    }

    fn export_backup(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_file_name("vault-backup.av")
            .add_filter("AcctVault", &["av"])
            .save_file()
        else {
            return;
        };
        match std::fs::copy(&self.vault_path, &path) {
            Ok(_) => {
                log::info!("encrypted backup exported");
                self.set_status(format!("已导出加密备份到 {}", path.display()), true);
            }
            Err(error) => {
                log::warn!("backup export failed: {error}");
                self.set_status(format!("导出失败：{error}"), false);
            }
        }
    }

    #[cfg(any())]
    fn ui_status(&mut self, ctx: &egui::Context) {
        let Some((message, at, ok)) = &self.status else {
            return;
        };
        if at.elapsed() > Duration::from_secs(5) {
            self.status = None;
            return;
        }
        let color = if *ok { OK } else { ERR };
        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(message).color(color));
            });
        });
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.clear_own_clipboard();
        self.setup_password.zeroize();
        self.setup_confirm.zeroize();
        self.unlock_password.zeroize();
        self.unlock_code.zeroize();
        self.change_old.zeroize();
        self.change_new.zeroize();
        self.change_confirm.zeroize();
        self.recovery_password.zeroize();
        self.revoke_password.zeroize();
        self.revoke_code.zeroize();
        self.token_input.zeroize();
        if let Some(mut code) = self.recovery_code.take() {
            code.zeroize();
        }
        if let Some(mut code) = self.new_recovery.take() {
            code.zeroize();
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.applied_theme != Some(self.theme) {
            theme::apply(ctx, self.theme);
            self.applied_theme = Some(self.theme);
            set_titlebar_dark(self.hwnd, self.theme.is_dark());
        }
        if self.titlebar_check.elapsed() > Duration::from_secs(1) {
            set_titlebar_dark(self.hwnd, self.theme.is_dark());
            self.titlebar_check = Instant::now();
        }
        if ctx.input(|input| !input.events.is_empty()) {
            self.last_activity = Instant::now();
        }
        if matches!(self.mode, Mode::Main)
            && auto_lock_due(self.settings.auto_lock_minutes, self.last_activity.elapsed())
        {
            self.lock(ctx);
        }
        self.poll_events(ctx);
        self.poll_tasks(ctx);
        self.maybe_check_update(ctx);
        self.tick_clipboard(ctx);
        self.handle_close(ctx);

        if self.vault.is_some()
            && matches!(self.overlay, Overlay::None)
            && self.page == MainPage::Vault
        {
            let dropped = ctx.input(|input| input.raw.dropped_files.clone());
            if let Some(file) = dropped.first() {
                if let Some(path) = &file.path {
                    self.import_image_path(ctx, path);
                } else if let Some(bytes) = &file.bytes {
                    if let Ok(image) = image::load_from_memory(bytes.as_ref()) {
                        self.run_ocr(ctx, image.to_rgba8());
                    }
                }
            }
            let paste = ctx.input(|input| {
                input.key_pressed(egui::Key::V) && (input.modifiers.command || input.modifiers.ctrl)
            });
            if paste && ctx.memory(|memory| memory.focused().is_none()) {
                self.paste_image(ctx);
            }
        }

        match self.mode {
            Mode::Setup => self.ui_setup(ctx),
            Mode::Recovery => self.ui_recovery(ctx),
            Mode::Unlock => self.ui_unlock(ctx),
            Mode::Main => self.ui_main(ctx),
        }

        self.ui_overlays(ctx);
        self.ui_status(ctx);
        ctx.request_repaint_after(Duration::from_millis(400));
    }
}

#[cfg(any())]
fn edit_form(ui: &mut egui::Ui, form: &mut EditForm) {
    egui::Grid::new("entry_form")
        .num_columns(2)
        .spacing([14.0, 8.0])
        .show(ui, |ui| {
            ui.label("平台");
            ui.add(egui::TextEdit::singleline(&mut form.platform).desired_width(380.0));
            ui.end_row();
            ui.label("网址");
            ui.add(egui::TextEdit::singleline(&mut form.url).desired_width(380.0));
            ui.end_row();
            ui.label("账号");
            ui.add(egui::TextEdit::singleline(&mut form.username).desired_width(380.0));
            ui.end_row();
            ui.label("密码");
            ui.add(
                egui::TextEdit::singleline(&mut form.password)
                    .password(true)
                    .desired_width(380.0),
            );
            ui.end_row();
            ui.label("标签");
            ui.add(
                egui::TextEdit::singleline(&mut form.tags)
                    .hint_text("逗号分隔")
                    .desired_width(380.0),
            );
            ui.end_row();
            ui.label("备注");
            ui.add(
                egui::TextEdit::multiline(&mut form.note)
                    .desired_rows(3)
                    .desired_width(380.0),
            );
            ui.end_row();
        });
}

#[cfg(any())]
fn restore_window(ctx: &egui::Context) {
    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(true));
    ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
        egui::WindowLevel::Normal,
    ));
    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(1000.0, 680.0)));
    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
}

fn window_handle(cc: &eframe::CreationContext<'_>) -> Option<isize> {
    let handle = cc.window_handle().ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
        _ => None,
    }
}

fn show_window_direct(hwnd: Option<isize>) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{SetForegroundWindow, ShowWindow, SW_SHOW};
    let Some(raw) = hwnd else {
        return;
    };
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    unsafe {
        if !hwnd.is_invalid() {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

fn trim_working_set() {
    #[link(name = "psapi")]
    extern "system" {
        fn EmptyWorkingSet(hprocess: *mut core::ffi::c_void) -> i32;
    }
    unsafe {
        let process = windows::Win32::System::Threading::GetCurrentProcess();
        let _ = EmptyWorkingSet(process.0);
    }
}

fn set_titlebar_dark(hwnd: Option<isize>, dark: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWINDOWATTRIBUTE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    };
    let Some(raw) = hwnd else {
        return;
    };
    let value: i32 = if dark { 1 } else { 0 };
    let caption: u32 = if dark { 0x002A170F } else { 0x00FFF9F0 };
    let caption_text: u32 = if dark { 0x00FCFAF8 } else { 0x006E4A0C };
    unsafe {
        let hwnd = HWND(raw as *mut core::ffi::c_void);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &value as *const i32 as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(19),
            &value as *const i32 as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(35),
            &caption as *const u32 as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(36),
            &caption_text as *const u32 as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

fn spawn_listeners(
    ctx: egui::Context,
    hotkey_id: Option<u32>,
    tray_ids: Option<&TrayIds>,
    hwnd: Option<isize>,
    show_flag: Arc<AtomicBool>,
    capture_flag: Arc<AtomicBool>,
) {
    if let Some(id) = hotkey_id {
        let ctx = ctx.clone();
        let show_flag = show_flag.clone();
        std::thread::spawn(move || loop {
            if let Ok(event) = global_hotkey::GlobalHotKeyEvent::receiver().recv() {
                if event.id == id {
                    show_window_direct(hwnd);
                    show_flag.store(true, Ordering::SeqCst);
                    ctx.request_repaint();
                }
            }
        });
    }

    if let Some(ids) = tray_ids {
        let show_id = ids.show.clone();
        let shot_id = ids.shot.clone();
        let quit_id = ids.quit.clone();
        let menu_ctx = ctx.clone();
        let menu_show_flag = show_flag.clone();
        let menu_capture_flag = capture_flag.clone();
        std::thread::spawn(move || loop {
            if let Ok(event) = MenuEvent::receiver().recv() {
                if event.id == show_id {
                    show_window_direct(hwnd);
                    menu_show_flag.store(true, Ordering::SeqCst);
                    menu_ctx.request_repaint();
                } else if event.id == shot_id {
                    show_window_direct(hwnd);
                    menu_capture_flag.store(true, Ordering::SeqCst);
                    menu_ctx.request_repaint();
                } else if event.id == quit_id {
                    std::process::exit(0);
                }
            }
        });

        let tray_ctx = ctx;
        let tray_show_flag = show_flag;
        std::thread::spawn(move || loop {
            if let Ok(event) = tray_icon::TrayIconEvent::receiver().recv() {
                if matches!(
                    event,
                    tray_icon::TrayIconEvent::Click {
                        button: tray_icon::MouseButton::Left,
                        button_state: tray_icon::MouseButtonState::Up,
                        ..
                    }
                ) {
                    show_window_direct(hwnd);
                    tray_show_flag.store(true, Ordering::SeqCst);
                    tray_ctx.request_repaint();
                }
            }
        });
    }
}

fn setup_tray() -> (Option<tray_icon::TrayIcon>, Option<TrayIds>) {
    let menu = Menu::new();
    let show = MenuItem::new("打开账户密匣", true, None);
    let shot = MenuItem::new("图片识别", true, None);
    let quit = MenuItem::new("退出", true, None);
    let separator = PredefinedMenuItem::separator();
    if menu
        .append_items(&[&show, &separator, &shot, &quit])
        .is_err()
    {
        return (None, None);
    }
    let ids = TrayIds {
        show: show.id().clone(),
        shot: shot.id().clone(),
        quit: quit.id().clone(),
    };
    let icon = match tray_icon::Icon::from_rgba(icon_rgba(), 32, 32) {
        Ok(icon) => Some(icon),
        Err(_) => None,
    };
    let built = icon.and_then(|icon| {
        match tray_icon::TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("账户密匣 AcctVault")
            .with_icon(icon)
            .build()
        {
            Ok(tray) => Some(tray),
            Err(_) => None,
        }
    });
    match built {
        Some(tray) => {
            log::info!("tray initialized");
            (Some(tray), Some(ids))
        }
        None => {
            log::warn!("tray unavailable");
            (None, None)
        }
    }
}

static LOGO_PNG: &[u8] = include_bytes!("../assets/logo.png");

pub fn icon_rgba_size(size: u32) -> Vec<u8> {
    if let Ok(img) = image::load_from_memory(LOGO_PNG) {
        let resized = img.resize_exact(size, size, image::imageops::FilterType::Lanczos3);
        return resized.to_rgba8().into_raw();
    }
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    for px in rgba.chunks_exact_mut(4) {
        px[0] = 47;
        px[1] = 111;
        px[2] = 235;
        px[3] = 255;
    }
    rgba
}

pub fn icon_rgba() -> Vec<u8> {
    icon_rgba_size(32)
}

fn logo_texture(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let id = egui::Id::new("acctvault_logo_texture");
    if let Some(tex) = ctx.data(|data| data.get_temp::<egui::TextureHandle>(id)) {
        return Some(tex);
    }
    let img = image::load_from_memory(LOGO_PNG).ok()?.to_rgba8();
    let color = egui::ColorImage::from_rgba_unmultiplied(
        [img.width() as usize, img.height() as usize],
        img.as_raw(),
    );
    let tex = ctx.load_texture("acctvault_logo", color, egui::TextureOptions::LINEAR);
    ctx.data_mut(|data| data.insert_temp(id, tex.clone()));
    Some(tex)
}

fn logo_widget(ui: &mut egui::Ui, size: f32) {
    if let Some(tex) = logo_texture(ui.ctx()) {
        ui.image((tex.id(), Vec2::splat(size)));
    } else {
        icons::widget(ui, Icon::Shield, size, Color32::from_rgb(47, 111, 235));
    }
}

fn setup_hotkey() -> (
    Option<global_hotkey::GlobalHotKeyManager>,
    Option<u32>,
    String,
) {
    use global_hotkey::hotkey::{Code, HotKey, Modifiers};
    let manager = match global_hotkey::GlobalHotKeyManager::new() {
        Ok(manager) => manager,
        Err(_) => return (None, None, String::new()),
    };

    let candidates = [
        (
            Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT,
            Code::KeyA,
            "Ctrl+Alt+Shift+A",
        ),
        (Modifiers::CONTROL | Modifiers::ALT, Code::F9, "Ctrl+Alt+F9"),
        (
            Modifiers::CONTROL | Modifiers::SHIFT,
            Code::F9,
            "Ctrl+Shift+F9",
        ),
    ];
    for (mods, code, label) in candidates {
        let hotkey = HotKey::new(Some(mods), code);
        let id = hotkey.id();
        if manager.register(hotkey).is_ok() {
            log::info!("hotkey registered: {label}");
            return (Some(manager), Some(id), label.to_string());
        }
    }
    log::warn!("hotkey registration failed");
    (None, None, String::new())
}

fn short_id(id: &str) -> String {
    let cleaned: String = id.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    cleaned.chars().take(8).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ButtonKind {
    Primary,
    Secondary,
    Danger,
}

fn modal_frame(p: &Palette) -> egui::Frame {
    egui::Frame::default()
        .fill(p.surface)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(egui::CornerRadius::same(16))
        .inner_margin(Margin::same(20))
}

fn field_label(ui: &mut egui::Ui, text: &str, p: &Palette) {
    ui.label(
        RichText::new(text)
            .size(12.0)
            .family(FontFamily::Name("semibold".into()))
            .color(p.text_muted),
    );
}

fn text_field(
    ui: &mut egui::Ui,
    value: &mut String,
    hint: &str,
    password: bool,
    p: &Palette,
    width: f32,
) -> egui::Response {
    let frame = egui::Frame::default()
        .fill(p.input_bg)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 9));
    let inner = frame.show(ui, |ui| {
        ui.set_width((width - 24.0).max(80.0));
        ui.add(
            egui::TextEdit::singleline(value)
                .frame(false)
                .password(password)
                .hint_text(hint)
                .text_color(p.text)
                .desired_width(f32::INFINITY),
        )
    });
    if inner.inner.has_focus() {
        ui.painter().rect_stroke(
            inner.response.rect.expand(1.0),
            egui::CornerRadius::same(11),
            Stroke::new(2.0_f32, p.focus),
            egui::StrokeKind::Outside,
        );
    }
    inner.inner
}

fn password_field(ui: &mut egui::Ui, value: &mut String, p: &Palette, width: f32) {
    let id = egui::Id::new("entry_password_visible");
    let mut visible = ui
        .ctx()
        .data(|data| data.get_temp::<bool>(id))
        .unwrap_or(false);
    let frame = egui::Frame::default()
        .fill(p.input_bg)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 9));
    let inner = frame.show(ui, |ui| {
        ui.set_width((width - 24.0).max(80.0));
        ui.horizontal(|ui| {
            let toggle = 26.0;
            let text_width = (ui.available_width() - toggle - 6.0).max(40.0);
            ui.add_sized(
                [text_width, ui.spacing().interact_size.y],
                egui::TextEdit::singleline(value)
                    .frame(false)
                    .password(!visible)
                    .hint_text("密码")
                    .text_color(p.text)
                    .desired_width(text_width),
            );
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                let icon = if visible { Icon::EyeOff } else { Icon::Eye };
                if icon_button(ui, icon, p, toggle, false).clicked() {
                    visible = !visible;
                }
            });
        });
    });
    ui.ctx().data_mut(|data| data.insert_temp(id, visible));
   if inner.response.hovered() {
        ui.painter().rect_stroke(
            inner.response.rect.expand(1.0),
            egui::CornerRadius::same(11),
            Stroke::new(1.0_f32, p.border_strong),
            egui::StrokeKind::Outside,
        );
    }
}

fn multiline_field(
    ui: &mut egui::Ui,
    value: &mut String,
    hint: &str,
    p: &Palette,
    width: f32,
) -> egui::Response {
    let frame = egui::Frame::default()
        .fill(p.input_bg)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 9));
    let inner = frame.show(ui, |ui| {
        ui.set_width((width - 24.0).max(80.0));
        ui.add(
            egui::TextEdit::multiline(value)
                .frame(false)
                .hint_text(hint)
                .text_color(p.text)
                .desired_rows(3)
                .desired_width(f32::INFINITY),
        )
    });
    if inner.inner.has_focus() {
        ui.painter().rect_stroke(
            inner.response.rect.expand(1.0),
            egui::CornerRadius::same(11),
            Stroke::new(2.0_f32, p.focus),
            egui::StrokeKind::Outside,
        );
    }
    inner.inner
}

fn button_colors(kind: ButtonKind, hovered: bool, p: &Palette) -> (Color32, Color32, Color32) {
    match kind {
        ButtonKind::Primary => (
            if hovered { p.accent_hover } else { p.accent },
            p.on_accent,
            Color32::TRANSPARENT,
        ),
        ButtonKind::Secondary => (
            if hovered { p.hover } else { p.surface_alt },
            p.text,
            p.border,
        ),
        ButtonKind::Danger => (
            if hovered {
                Color32::from_rgba_unmultiplied(p.danger.r(), p.danger.g(), p.danger.b(), 24)
            } else {
                p.surface
            },
            p.danger,
            Color32::from_rgba_unmultiplied(p.danger.r(), p.danger.g(), p.danger.b(), 90),
        ),
    }
}

fn action_button(
    ui: &mut egui::Ui,
    icon: Icon,
    text: &str,
    kind: ButtonKind,
    p: &Palette,
) -> egui::Response {
    let font = FontId::new(14.0, FontFamily::Proportional);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font.clone(), p.text);
    let width = galley.size().x + 32.0 + 18.0 + 8.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 40.0), Sense::click());
    let (bg, fg, border) = button_colors(kind, response.hovered(), p);
    if bg != Color32::TRANSPARENT {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(10), bg);
    }
    if border != Color32::TRANSPARENT {
        ui.painter().rect_stroke(
            rect,
            egui::CornerRadius::same(10),
            Stroke::new(1.0_f32, border),
            egui::StrokeKind::Inside,
        );
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            egui::CornerRadius::same(12),
            Stroke::new(2.0_f32, p.focus),
            egui::StrokeKind::Outside,
        );
    }
    let icon_rect = Rect::from_center_size(
        egui::pos2(rect.left() + 17.0, rect.center().y),
        Vec2::splat(16.0),
    );
    icons::paint(ui.painter(), icon_rect, icon, fg, 1.6);
    ui.painter().text(
        egui::pos2(rect.left() + 32.0, rect.center().y),
        Align2::LEFT_CENTER,
        text,
        font,
        fg,
    );
    response
}

fn full_button(
    ui: &mut egui::Ui,
    icon: Icon,
    text: &str,
    kind: ButtonKind,
    p: &Palette,
) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 44.0), Sense::click());
    let (bg, fg, border) = button_colors(kind, response.hovered(), p);
    if bg != Color32::TRANSPARENT {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(11), bg);
    }
    if border != Color32::TRANSPARENT {
        ui.painter().rect_stroke(
            rect,
            egui::CornerRadius::same(11),
            Stroke::new(1.0_f32, border),
            egui::StrokeKind::Inside,
        );
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            egui::CornerRadius::same(13),
            Stroke::new(2.0_f32, p.focus),
            egui::StrokeKind::Outside,
        );
    }
    let font = FontId::new(14.0, FontFamily::Proportional);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font.clone(), fg);
    let total = 16.0 + 8.0 + galley.size().x;
    let start = rect.center().x - total / 2.0;
    let icon_rect =
        Rect::from_center_size(egui::pos2(start + 8.0, rect.center().y), Vec2::splat(16.0));
    icons::paint(ui.painter(), icon_rect, icon, fg, 1.6);
    ui.painter().text(
        egui::pos2(start + 24.0, rect.center().y),
        Align2::LEFT_CENTER,
        text,
        font,
        fg,
    );
    response
}

fn icon_button(
    ui: &mut egui::Ui,
    icon: Icon,
    p: &Palette,
    size: f32,
    danger: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    if response.hovered() {
        ui.painter().rect_filled(
            rect,
            egui::CornerRadius::same(8),
            if danger {
                Color32::from_rgba_unmultiplied(p.danger.r(), p.danger.g(), p.danger.b(), 24)
            } else {
                p.hover
            },
        );
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(1.0),
            egui::CornerRadius::same(9),
            Stroke::new(2.0_f32, p.focus),
            egui::StrokeKind::Outside,
        );
    }
    let color = if danger {
        p.danger
    } else if response.hovered() {
        p.text
    } else {
        p.text_muted
    };
    icons::paint(ui.painter(), rect.shrink(size * 0.28), icon, color, 1.6);
    response
}

fn nav_item(
    ui: &mut egui::Ui,
    icon: Icon,
    text: &str,
    selected: bool,
    p: &Palette,
) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 40.0), Sense::click());
    if selected {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(10), p.selected);
        ui.painter().rect_filled(
            Rect::from_min_size(
                egui::pos2(rect.left(), rect.top() + 9.0),
                Vec2::new(3.0, rect.height() - 18.0),
            ),
            egui::CornerRadius::same(2),
            p.accent,
        );
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(10), p.hover);
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(1.0),
            egui::CornerRadius::same(11),
            Stroke::new(2.0_f32, p.focus),
            egui::StrokeKind::Outside,
        );
    }
    let icon_rect = Rect::from_center_size(
        egui::pos2(rect.left() + 21.0, rect.center().y),
        Vec2::splat(18.0),
    );
    icons::paint(
        ui.painter(),
        icon_rect,
        icon,
        if selected { p.accent } else { p.text_muted },
        1.7,
    );
    ui.painter().text(
        egui::pos2(rect.left() + 40.0, rect.center().y),
        Align2::LEFT_CENTER,
        text,
        FontId::new(14.0, FontFamily::Proportional),
        if selected { p.text } else { p.text_muted },
    );
    response
}

fn search_field(ui: &mut egui::Ui, value: &mut String, p: &Palette, width: f32) -> egui::Response {
    let frame = egui::Frame::default()
        .fill(p.input_bg)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(Margin::symmetric(10, 7));
    let inner = frame.show(ui, |ui| {
        ui.horizontal(|ui| {
            icons::widget(ui, Icon::Search, 16.0, p.text_faint);
            ui.add(
                egui::TextEdit::singleline(value)
                    .frame(false)
                    .hint_text("搜索平台、账号或网址")
                    .text_color(p.text)
                    .desired_width(width - 44.0),
            )
        })
        .inner
    });
    if inner.inner.has_focus() {
        ui.painter().rect_stroke(
            inner.response.rect.expand(1.0),
            egui::CornerRadius::same(11),
            Stroke::new(2.0_f32, p.focus),
            egui::StrokeKind::Outside,
        );
    }
    inner.inner
}

fn theme_toggle(ui: &mut egui::Ui, mode: ThemeMode, p: &Palette) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 40.0), Sense::click());
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(10), p.hover);
    }
    let icon = if mode.is_dark() {
        Icon::Moon
    } else {
        Icon::Sun
    };
    icons::paint(
        ui.painter(),
        Rect::from_center_size(
            egui::pos2(rect.left() + 21.0, rect.center().y),
            Vec2::splat(18.0),
        ),
        icon,
        p.text_muted,
        1.7,
    );
    ui.painter().text(
        egui::pos2(rect.left() + 40.0, rect.center().y),
        Align2::LEFT_CENTER,
        mode.label(),
        FontId::new(13.0, FontFamily::Proportional),
        p.text_muted,
    );
    let track = Rect::from_center_size(
        egui::pos2(rect.right() - 24.0, rect.center().y),
        Vec2::new(36.0, 20.0),
    );
    ui.painter()
        .rect_filled(track, egui::CornerRadius::same(10), p.border_strong);
    let knob_x = if mode.is_dark() {
        track.right() - 10.0
    } else {
        track.left() + 10.0
    };
    ui.painter()
        .circle_filled(egui::pos2(knob_x, track.center().y), 7.0, p.accent);
    response.clicked()
}

fn chip(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::default()
        .fill(bg)
        .corner_radius(egui::CornerRadius::same(255))
        .inner_margin(Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.0).color(fg));
        });
}

fn error_line(ui: &mut egui::Ui, text: &str, p: &Palette) {
    ui.horizontal(|ui| {
        icons::widget(ui, Icon::Alert, 15.0, p.danger);
        ui.label(RichText::new(text).size(12.5).color(p.danger));
    });
}

fn callout(ui: &mut egui::Ui, icon: Icon, text: &str, color: Color32, p: &Palette) {
    egui::Frame::default()
        .fill(Color32::from_rgba_unmultiplied(
            color.r(),
            color.g(),
            color.b(),
            18,
        ))
        .stroke(Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 70),
        ))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                icons::widget(ui, icon, 16.0, color);
                ui.label(RichText::new(text).size(12.0).color(p.text));
            });
        });
}

fn about_page(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    settings: &Settings,
    latest: Option<&update::Release>,
    p: &Palette,
) {
    ui.label(
        RichText::new("关于账户密匣")
            .size(17.0)
            .family(FontFamily::Name("semibold".into()))
            .color(p.text),
    );
    ui.add_space(12.0);

    egui::Frame::default()
        .fill(p.surface)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(egui::CornerRadius::same(14))
        .inner_margin(Margin::same(18))
        .show(ui, |ui| {
            ui.set_width(ui.available_width().min(620.0));
            ui.horizontal(|ui| {
                logo_widget(ui, 40.0);
                ui.add_space(10.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("账户密匣 AcctVault")
                            .size(17.0)
                            .family(FontFamily::Name("semibold".into()))
                            .color(p.text),
                    );
                    ui.label(
                        RichText::new(format!("版本 {}", update::current_version()))
                            .size(11.5)
                            .color(p.text_muted),
                    );
                });
            });
            ui.add_space(12.0);
            ui.label(
                RichText::new("Windows 桌面账号保险库。截图识别、人工确认，密文只保存在本机并同步到自己的 GitHub 私有仓库。")
                    .size(11.5)
                    .color(p.text_muted),
            );
        });

    ui.add_space(12.0);
    egui::Frame::default()
        .fill(p.surface)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(egui::CornerRadius::same(14))
        .inner_margin(Margin::same(18))
        .show(ui, |ui| {
            ui.set_width(ui.available_width().min(620.0));
            ui.label(
                RichText::new("链接与反馈")
                    .size(13.5)
                    .family(FontFamily::Name("semibold".into()))
                    .color(p.text),
            );
            ui.add_space(8.0);
            ui.hyperlink_to(
                RichText::new("GitHub 仓库").size(11.5).color(p.link),
                "https://github.com/YQXYK/AcctVault",
            );
            ui.hyperlink_to(
                RichText::new("发行版与更新").size(11.5).color(p.link),
                "https://github.com/YQXYK/AcctVault/releases",
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if icon_button(ui, Icon::Copy, p, 26.0, false).clicked() {
                    ctx.copy_text("1038624531".to_string());
                }
                ui.label(
                    RichText::new("反馈 QQ 群：1038624531")
                        .size(11.5)
                        .color(p.text_muted),
                );
            });
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!(
                    "运行日志：{}",
                    crate::logging::log_path().display()
                ))
                .size(10.5)
                .color(p.text_faint),
            );
        });

    ui.add_space(12.0);
    egui::Frame::default()
        .fill(p.surface)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(egui::CornerRadius::same(14))
        .inner_margin(Margin::same(18))
        .show(ui, |ui| {
            ui.set_width(ui.available_width().min(620.0));
            ui.label(
                RichText::new("更新")
                    .size(13.5)
                    .family(FontFamily::Name("semibold".into()))
                    .color(p.text),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new(match latest {
                    Some(release) => format!("发现新版本 {}", release.tag),
                    None => "当前已是最新版本".to_string(),
                })
                .size(11.5)
                .color(if latest.is_some() { p.accent } else { p.text_muted }),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "自动检查：{}（每天最多一次）",
                    if settings.update_check { "开启" } else { "关闭" }
                ))
                .size(10.5)
                .color(p.text_faint),
            );
        });

    ui.add_space(12.0);
    callout(
        ui,
        Icon::Alert,
        "本项目未经第三方安全审计。请自行评估风险，并始终保留恢复码与独立备份。",
        p.warning,
        p,
    );
}

fn password_strength(password: &str) -> (u8, &'static str) {
    let mut score = 0u8;
    let len = password.chars().count();
    if len >= 8 {
        score += 1;
    }
    if len >= 12 {
        score += 1;
    }
    if password.chars().any(|c| c.is_lowercase()) && password.chars().any(|c| c.is_uppercase()) {
        score += 1;
    }
    if password.chars().any(|c| c.is_ascii_digit()) {
        score += 1;
    }
    if password.chars().any(|c| !c.is_ascii_alphanumeric()) {
        score += 1;
    }
    let score = score.min(4);
    let label = match score {
        0 | 1 => "弱",
        2 => "一般",
        3 => "良好",
        _ => "强",
    };
    (score, label)
}

fn auto_lock_due(minutes: u32, idle: Duration) -> bool {
    minutes > 0 && idle >= Duration::from_secs(u64::from(minutes) * 60)
}

const UPDATE_INTERVAL_SECS: i64 = 24 * 60 * 60;

fn update_check_due(last_check: i64, now: i64) -> bool {
    // A clock set into the future should not block checks forever.
    last_check <= 0 || now < last_check || now - last_check >= UPDATE_INTERVAL_SECS
}

fn strength_meter(ui: &mut egui::Ui, score: u8, label: &str, p: &Palette) {
    ui.horizontal(|ui| {
        for index in 0..4 {
            let color = if index < score {
                match score {
                    0 | 1 => p.danger,
                    2 => p.warning,
                    _ => p.accent,
                }
            } else {
                p.border
            };
            let (rect, _) = ui.allocate_exact_size(Vec2::new(52.0, 4.0), Sense::hover());
            ui.painter()
                .rect_filled(rect, egui::CornerRadius::same(2), color);
        }
        ui.label(RichText::new(label).size(11.0).color(p.text_muted));
    });
}

fn avatar_color(platform: &str) -> Color32 {
    let palette = [
        Color32::from_rgb(37, 99, 235),
        Color32::from_rgb(124, 58, 237),
        Color32::from_rgb(190, 18, 60),
        Color32::from_rgb(194, 65, 12),
        Color32::from_rgb(3, 105, 161),
        Color32::from_rgb(21, 128, 61),
        Color32::from_rgb(109, 40, 217),
        Color32::from_rgb(180, 83, 9),
    ];
    let sum: usize = platform.bytes().map(|b| b as usize).sum();
    palette[sum % palette.len()]
}

fn initial(platform: &str) -> String {
    platform
        .trim()
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect::<String>())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "?".to_string())
}

fn paint_avatar(painter: &egui::Painter, rect: Rect, platform: &str) {
    painter.rect_filled(
        rect,
        egui::CornerRadius::same((rect.width() * 0.28) as u8),
        avatar_color(platform),
    );
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        initial(platform),
        FontId::new(rect.width() * 0.4, FontFamily::Name("semibold".into())),
        Color32::WHITE,
    );
}

fn kpi_card(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    value: &str,
    hint: &str,
    p: &Palette,
    width: f32,
) {
    ui.allocate_ui_with_layout(
        Vec2::new(width, 52.0),
        egui::Layout::left_to_right(Align::Center),
        |ui| {
            egui::Frame::default()
                .fill(p.surface)
                .stroke(Stroke::new(1.0_f32, p.border))
                .corner_radius(egui::CornerRadius::same(12))
                .inner_margin(Margin::symmetric(12, 9))
                .show(ui, |ui| {
                    ui.set_width((width - 24.0).max(80.0));
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
                    ui.painter()
                        .rect_filled(rect, egui::CornerRadius::same(7), p.selected);
                    icons::paint(ui.painter(), rect.shrink(6.0), icon, p.accent, 1.6);
                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.add(
                            egui::Label::new(
                                RichText::new(label)
                                    .size(10.5)
                                    .color(p.text_muted),
                            )
                            .truncate(),
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(value)
                                    .size(15.0)
                                    .family(FontFamily::Name("semibold".into()))
                                    .color(p.text),
                            )
                            .truncate(),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(RichText::new(hint).size(10.0).color(p.text_faint))
                                .truncate(),
                        );
                    });
                });
        },
    );
}

fn entry_row(ui: &mut egui::Ui, entry: &Entry, selected: bool, p: &Palette) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 64.0), Sense::click());
    let bg = if selected {
        p.selected
    } else if response.hovered() {
        p.surface_alt
    } else {
        p.surface
    };
    ui.painter()
        .rect_filled(rect, egui::CornerRadius::same(12), bg);
    ui.painter().rect_stroke(
        rect,
        egui::CornerRadius::same(12),
        Stroke::new(1.0_f32, if selected { p.accent } else { p.border }),
        egui::StrokeKind::Inside,
    );
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            egui::CornerRadius::same(14),
            Stroke::new(2.0_f32, p.focus),
            egui::StrokeKind::Outside,
        );
    }
    if selected {
        ui.painter().rect_filled(
            Rect::from_min_size(
                egui::pos2(rect.left(), rect.top() + 12.0),
                Vec2::new(3.0, rect.height() - 24.0),
            ),
            egui::CornerRadius::same(2),
            p.accent,
        );
    }
    let avatar_rect = Rect::from_center_size(
        egui::pos2(rect.left() + 36.0, rect.center().y),
        Vec2::splat(36.0),
    );
    paint_avatar(ui.painter(), avatar_rect, &entry.platform);
    let platform = if entry.platform.is_empty() {
        "未命名平台"
    } else {
        &entry.platform
    };
    ui.painter().text(
        egui::pos2(rect.left() + 62.0, rect.center().y - 9.0),
        Align2::LEFT_CENTER,
        platform,
        FontId::new(14.5, FontFamily::Name("semibold".into())),
        p.text,
    );
    ui.painter().text(
        egui::pos2(rect.left() + 62.0, rect.center().y + 11.0),
        Align2::LEFT_CENTER,
        &entry.username,
        FontId::new(12.0, FontFamily::Proportional),
        p.text_muted,
    );
   if !entry.note.trim().is_empty() {
       let font = FontId::new(11.5, FontFamily::Proportional);
       let note_right = rect.right() - 110.0;
       let note_left = rect.left() + rect.width() * 0.60;
       let avail = note_right - note_left;
       if avail > 60.0 {
           let first_line = entry
               .note
               .lines()
               .map(str::trim)
               .find(|line| !line.is_empty())
               .unwrap_or("");
           let full = format!("备注：{first_line}");
           let mut shown = String::new();
           for ch in full.chars() {
               let mut candidate = shown.clone();
               candidate.push(ch);
               candidate.push('…');
               if ui
                   .painter()
                   .layout_no_wrap(candidate, font.clone(), p.text_faint)
                   .size()
                   .x
                   > avail
               {
                   break;
               }
               shown.push(ch);
           }
           let text = if shown.chars().count() < full.chars().count() {
               format!("{shown}…")
           } else {
               full
           };
           ui.painter().text(
               egui::pos2(note_right, rect.center().y),
               Align2::RIGHT_CENTER,
               text,
               font,
               p.text_faint,
           );
       }
   }
   if !entry.tags.is_empty() {
       let chip_font = FontId::new(11.0, FontFamily::Proportional);
       let row_end = rect.left() + rect.width() * 0.58;
       let mut x = rect.left() + 450.0;
       let y = rect.center().y;
       let mut drawn = 0usize;
       for tag in &entry.tags {
           let label = format!("#{tag}");
           let text_w = ui
               .painter()
               .layout_no_wrap(label.clone(), chip_font.clone(), p.text_muted)
               .size()
               .x;
           let chip_w = text_w + 14.0;
           let reserve = if drawn + 1 < entry.tags.len() { 36.0 } else { 0.0 };
           if x + chip_w + reserve > row_end {
               break;
           }
           let chip_rect =
               Rect::from_center_size(egui::pos2(x + chip_w * 0.5, y), Vec2::new(chip_w, 20.0));
           ui.painter().rect_filled(
               chip_rect,
               egui::CornerRadius::same(10),
               p.surface_alt,
           );
           ui.painter().rect_stroke(
               chip_rect,
               egui::CornerRadius::same(10),
               Stroke::new(1.0_f32, p.border),
               egui::StrokeKind::Inside,
           );
           ui.painter().text(
               chip_rect.center(),
               Align2::CENTER_CENTER,
               label,
               chip_font.clone(),
               p.text_muted,
           );
           x += chip_w + 6.0;
           drawn += 1;
       }
       let hidden = entry.tags.len().saturating_sub(drawn);
       if hidden > 0 {
           let label = format!("+{hidden}");
           let text_w = ui
               .painter()
               .layout_no_wrap(label.clone(), chip_font.clone(), p.text_muted)
               .size()
               .x;
           let chip_w = text_w + 14.0;
           if x + chip_w <= row_end {
               let chip_rect = Rect::from_center_size(
                   egui::pos2(x + chip_w * 0.5, y),
                   Vec2::new(chip_w, 20.0),
               );
               ui.painter().rect_filled(
                   chip_rect,
                   egui::CornerRadius::same(10),
                   p.surface,
               );
               ui.painter().rect_stroke(
                   chip_rect,
                   egui::CornerRadius::same(10),
                   Stroke::new(1.0_f32, p.border),
                   egui::StrokeKind::Inside,
               );
               ui.painter().text(
                   chip_rect.center(),
                   Align2::CENTER_CENTER,
                   label,
                   chip_font.clone(),
                   p.text_muted,
               );
           }
       }
   }
    let date = entry.updated_at.get(0..10).unwrap_or("");
    ui.painter().text(
        egui::pos2(rect.right() - 34.0, rect.center().y),
        Align2::RIGHT_CENTER,
        date,
        FontId::new(11.0, FontFamily::Proportional),
        p.text_faint,
    );
    icons::paint(
        ui.painter(),
        Rect::from_center_size(
            egui::pos2(rect.right() - 18.0, rect.center().y),
            Vec2::splat(14.0),
        ),
        Icon::ChevronRight,
        p.text_faint,
        1.5,
    );
    response
}

fn auth_brand(ui: &mut egui::Ui, p: &Palette, mode: ThemeMode) {
    let rect = ui.max_rect().expand2(Vec2::new(32.0, 8.0));
    let painter = ui.painter_at(rect);
    let dark = mode.is_dark();
    let text = if dark {
        Color32::from_rgb(235, 242, 255)
    } else {
        Color32::from_rgb(12, 74, 110)
    };
    let muted = if dark {
        Color32::from_rgb(148, 170, 202)
    } else {
        Color32::from_rgb(51, 65, 85)
    };
    let panel_bg = if dark {
        p.brand
    } else {
        Color32::from_rgb(240, 246, 255)
    };
    painter.rect_filled(rect, 0.0, panel_bg);
    ui.add_space(30.0);
    ui.vertical(|ui| {
        logo_widget(ui, 44.0);
        ui.add_space(12.0);
        ui.label(
            RichText::new("账户密匣")
                .size(21.0)
                .family(FontFamily::Name("semibold".into()))
                .color(text),
        );
        ui.label(
            RichText::new("ACCTVAULT")
                .size(9.5)
                .family(FontFamily::Name("semibold".into()))
                .color(muted),
        );
    });
    ui.add_space(96.0);
    ui.label(
        RichText::new("你的账户，\n只有你能打开。")
            .size(31.0)
            .family(FontFamily::Name("semibold".into()))
            .color(text),
    );
    ui.add_space(14.0);
    ui.label(
        RichText::new("导入图片、双因子加密、密文同步。\n密码不会离开这台电脑。")
            .size(14.0)
            .color(muted),
    );
    ui.add_space(34.0);
    for (title, desc) in [
        ("双因子门限", "密码、恢复码与本机绑定"),
        ("恢复码兜底", "换机时用密码 + 恢复码"),
        ("密文同步", "GitHub 上只存加密文件"),
    ] {
        ui.label(
            RichText::new(title)
                .size(13.5)
                .family(FontFamily::Name("semibold".into()))
                .color(text),
        );
        ui.label(RichText::new(desc).size(11.5).color(muted));
        ui.add_space(14.0);
    }
}

fn auth_shell(
    app: &mut App,
    ctx: &egui::Context,
    title: &str,
    subtitle: &str,
    card_height: f32,
    body: impl FnOnce(&mut App, &mut egui::Ui),
) {
    let p = app.palette();
    if ctx.screen_rect().width() >= 860.0 {
        egui::SidePanel::left("auth_brand")
            .exact_width(360.0)
            .resizable(false)
            .frame(
                egui::Frame::default()
                    .fill(p.brand)
                    .inner_margin(Margin::symmetric(28, 0)),
            )
            .show(ctx, |ui| auth_brand(ui, &p, app.theme));
    }
    egui::CentralPanel::default()
        .frame(
            egui::Frame::default()
                .fill(p.bg)
                .inner_margin(Margin::symmetric(20, 20)),
        )
        .show(ctx, |ui| {
            egui::Area::new(egui::Id::new("auth_theme"))
                .anchor(Align2::RIGHT_TOP, Vec2::new(-22.0, 18.0))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    ui.allocate_ui_with_layout(
                        Vec2::new(150.0, 40.0),
                        egui::Layout::top_down(Align::Min),
                        |ui| {
                            if theme_toggle(ui, app.theme, &p) {
                                app.toggle_theme(ctx);
                            }
                        },
                    );
                });
            let top = ((ui.available_height() - card_height) * 0.42).max(28.0);
            ui.add_space(top);
            ui.vertical_centered(|ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(400.0, 0.0),
                    egui::Layout::top_down(Align::Min),
                    |ui| {
                        egui::Frame::default()
                            .fill(p.surface)
                            .stroke(Stroke::new(1.0_f32, p.border))
                            .corner_radius(egui::CornerRadius::same(18))
                            .inner_margin(Margin::same(28))
                            .show(ui, |ui| {
                                ui.set_width(344.0);
                                ui.label(
                                    RichText::new(title)
                                        .size(26.0)
                                        .family(FontFamily::Name("semibold".into()))
                                        .color(p.text),
                                );
                                ui.add_space(6.0);
                                ui.label(RichText::new(subtitle).size(13.0).color(p.text_muted));
                                ui.add_space(22.0);
                                body(app, ui);
                            });
                    },
                );
            });
        });
}

impl App {
    fn ui_setup(&mut self, ctx: &egui::Context) {
        auth_shell(
            self,
            ctx,
            "创建保险库",
            "设置一个只有你知道的主密码",
            470.0,
            |app, ui| {
                let p = app.palette();
                field_label(ui, "主密码", &p);
                text_field(
                    ui,
                    &mut app.setup_password,
                    "至少 8 个字符",
                    true,
                    &p,
                    344.0,
                );
                let (score, label) = password_strength(&app.setup_password);
                ui.add_space(6.0);
                strength_meter(ui, score, label, &p);
                ui.add_space(14.0);
                field_label(ui, "确认主密码", &p);
                text_field(
                    ui,
                    &mut app.setup_confirm,
                    "再次输入主密码",
                    true,
                    &p,
                    344.0,
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new("密码只用于本地解密，建议混合大小写、数字和符号。")
                        .size(11.5)
                        .color(p.text_faint),
                );
                if !app.setup_error.is_empty() {
                    ui.add_space(10.0);
                    error_line(ui, &app.setup_error, &p);
                }
                ui.add_space(18.0);
                if full_button(ui, Icon::Shield, "创建保险库", ButtonKind::Primary, &p).clicked()
                {
                    app.create_vault();
                }
            },
        );
    }

    fn ui_recovery(&mut self, ctx: &egui::Context) {
        auth_shell(
            self,
            ctx,
            "保存恢复码",
            "这是找回账户的唯一备用钥匙",
            520.0,
            |app, ui| {
                let p = app.palette();
                callout(
                    ui,
                    Icon::Alert,
                    "恢复码只显示一次，程序不会保存明文。",
                    p.warning,
                    &p,
                );
                ui.add_space(14.0);
                egui::Frame::default()
                    .fill(p.surface_alt)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .corner_radius(egui::CornerRadius::same(12))
                    .inner_margin(Margin::same(14))
                    .show(ui, |ui| {
                        ui.set_width(316.0);
                        ui.label(
                            RichText::new(app.recovery_code.clone().unwrap_or_default())
                                .monospace()
                                .size(11.5)
                                .color(p.text),
                        );
                    });
                ui.add_space(10.0);
                if action_button(ui, Icon::Copy, "复制恢复码", ButtonKind::Secondary, &p).clicked()
                {
                    if let Some(code) = &app.recovery_code {
                        ui.ctx().copy_text(code.clone());
                        app.set_status("恢复码已复制", true);
                    }
                }
                ui.add_space(16.0);
                ui.checkbox(&mut app.recovery_saved, "我已抄写并妥善保存恢复码");
                if !app.setup_error.is_empty() {
                    ui.add_space(10.0);
                    error_line(ui, &app.setup_error, &p);
                }
                ui.add_space(16.0);
                if full_button(ui, Icon::Lock, "进入保险库", ButtonKind::Primary, &p).clicked()
                {
                    if app.recovery_saved {
                        app.mode = Mode::Main;
                    } else {
                        app.setup_error = "请先确认已保存恢复码".into();
                    }
                }
            },
        );
    }

    fn ui_unlock(&mut self, ctx: &egui::Context) {
        auth_shell(
            self,
            ctx,
            "解锁保险库",
            "输入密码或恢复码继续",
            500.0,
            |app, ui| {
                let p = app.palette();
                if app.machine_enrolled {
                    chip(ui, "本机已登记 · 密码或恢复码", p.success_text, p.selected);
                } else {
                    chip(
                        ui,
                        "新设备 · 需要密码 + 恢复码",
                        p.warning_text,
                        Color32::from_rgba_unmultiplied(
                            p.warning.r(),
                            p.warning.g(),
                            p.warning.b(),
                            24,
                        ),
                    );
                }
                ui.add_space(16.0);
                if app.machine_enrolled {
                    egui::Frame::default()
                        .fill(p.surface_alt)
                        .corner_radius(egui::CornerRadius::same(10))
                        .inner_margin(Margin::same(3))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                for (value, label) in [
                                    (UnlockTab::Password, "用密码"),
                                    (UnlockTab::Recovery, "用恢复码"),
                                ] {
                                    let selected = app.unlock_tab == value;
                                    let (rect, response) = ui.allocate_exact_size(
                                        Vec2::new(166.0, 34.0),
                                        Sense::click(),
                                    );
                                    if selected {
                                        ui.painter().rect_filled(
                                            rect,
                                            egui::CornerRadius::same(8),
                                            p.surface,
                                        );
                                        ui.painter().rect_stroke(
                                            rect,
                                            egui::CornerRadius::same(8),
                                            Stroke::new(1.0_f32, p.border),
                                            egui::StrokeKind::Inside,
                                        );
                                    }
                                    ui.painter().text(
                                        rect.center(),
                                        Align2::CENTER_CENTER,
                                        label,
                                        FontId::new(13.0, FontFamily::Proportional),
                                        if selected { p.text } else { p.text_muted },
                                    );
                                    if response.clicked() {
                                        app.unlock_tab = value;
                                    }
                                }
                            });
                        });
                    ui.add_space(14.0);
                }
                if app.machine_enrolled && app.unlock_tab == UnlockTab::Password {
                    field_label(ui, "主密码", &p);
                    text_field(ui, &mut app.unlock_password, "输入主密码", true, &p, 344.0);
                } else if app.machine_enrolled {
                    field_label(ui, "恢复码", &p);
                    text_field(
                        ui,
                        &mut app.unlock_code,
                        "XXXX-XXXX-XXXX-XXXX",
                        false,
                        &p,
                        344.0,
                    );
                } else {
                    field_label(ui, "主密码", &p);
                    text_field(ui, &mut app.unlock_password, "输入主密码", true, &p, 344.0);
                    ui.add_space(12.0);
                    field_label(ui, "恢复码", &p);
                    text_field(
                        ui,
                        &mut app.unlock_code,
                        "XXXX-XXXX-XXXX-XXXX",
                        false,
                        &p,
                        344.0,
                    );
                }
                if !app.unlock_error.is_empty() {
                    ui.add_space(10.0);
                    error_line(ui, &app.unlock_error, &p);
                }
                ui.add_space(18.0);
                if full_button(ui, Icon::Lock, "解锁", ButtonKind::Primary, &p).clicked() {
                    app.try_unlock(ctx);
                }
                ui.add_space(10.0);
                ui.label(
                    RichText::new("密码和恢复码同时丢失将无法恢复数据。")
                        .size(11.0)
                        .color(p.text_faint),
                );
            },
        );
    }

    fn ui_main(&mut self, ctx: &egui::Context) {
        let p = self.palette();
        let count = self
            .vault
            .as_ref()
            .map(|vault| vault.entries().len())
            .unwrap_or(0);

        egui::SidePanel::left("nav")
            .exact_width(208.0)
            .resizable(false)
            .frame(
                egui::Frame::default()
                    .fill(p.sidebar)
                    .inner_margin(Margin::symmetric(12, 16)),
            )
            .show(ctx, |ui| self.sidebar(ui, ctx, &p));

        match self.page {
            MainPage::Vault => {
                if self.selected.is_some() {
                    egui::SidePanel::right("detail")
                        .exact_width(340.0)
                        .resizable(false)
                        .frame(
                            egui::Frame::default()
                                .fill(p.surface)
                                .inner_margin(Margin::symmetric(18, 16)),
                        )
                        .show(ctx, |ui| self.detail_panel(ui, ctx, &p));
                }
                egui::CentralPanel::default()
                    .frame(
                        egui::Frame::default()
                            .fill(p.bg)
                            .inner_margin(Margin::symmetric(20, 16)),
                    )
                    .show(ctx, |ui| self.main_content(ui, ctx, &p, count));
            }
            MainPage::Settings => {
                egui::CentralPanel::default()
                    .frame(
                        egui::Frame::default()
                            .fill(p.bg)
                            .inner_margin(Margin::symmetric(24, 18)),
                    )
                    .show(ctx, |ui| self.settings_page(ui, ctx, &p));
            }
            MainPage::Devices => {
                egui::CentralPanel::default()
                    .frame(
                        egui::Frame::default()
                            .fill(p.bg)
                            .inner_margin(Margin::symmetric(24, 18)),
                    )
                    .show(ctx, |ui| self.devices_page(ui, ctx, &p));
            }
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, p: &Palette) {
        ui.horizontal(|ui| {
            logo_widget(ui, 30.0);
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("账户密匣")
                        .size(17.0)
                        .family(FontFamily::Name("semibold".into()))
                        .color(p.text),
                );
                ui.label(
                    RichText::new("ACCTVAULT")
                        .size(9.0)
                        .family(FontFamily::Name("semibold".into()))
                        .color(p.text_faint),
                );
            });
        });
        ui.add_space(24.0);
        ui.label(
            RichText::new("工作区")
                .size(10.0)
                .family(FontFamily::Name("semibold".into()))
                .color(p.text_faint),
        );
        ui.add_space(6.0);
        if nav_item(ui, Icon::Lock, "保险库", self.page == MainPage::Vault, p).clicked() {
            self.page = MainPage::Vault;
        }
        if nav_item(ui, Icon::Image, "图片识别", false, p).clicked() {
            self.import_image_dialog(ctx);
        }
        if nav_item(ui, Icon::Devices, "设备", self.page == MainPage::Devices, p).clicked() {
            self.page = MainPage::Devices;
        }
        if nav_item(
            ui,
            Icon::Settings,
            "设置",
            self.page == MainPage::Settings,
            p,
        )
        .clicked()
        {
            self.settings_tab = SettingsTab::Github;
            self.page = MainPage::Settings;
        }

        ui.with_layout(egui::Layout::bottom_up(Align::Min), |ui| {
            if nav_item(ui, Icon::X, "退出", false, p).clicked() {
                self.quitting = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ui.add_space(4.0);
            if nav_item(ui, Icon::Lock, "锁定", false, p).clicked() {
                self.lock(ctx);
            }
            ui.add_space(4.0);
            if theme_toggle(ui, self.theme, p) {
                self.toggle_theme(ctx);
            }
            ui.add_space(10.0);
            let configured =
                !self.settings.token_sealed.is_empty() && !self.settings.github_owner.is_empty();
            egui::Frame::default()
                .fill(p.surface_alt)
                .stroke(Stroke::new(1.0_f32, p.border))
                .corner_radius(egui::CornerRadius::same(12))
                .inner_margin(Margin::same(12))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        icons::widget(
                            ui,
                            Icon::Cloud,
                            18.0,
                            if configured { p.success } else { p.text_faint },
                        );
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new("密文同步")
                                    .size(11.5)
                                    .family(FontFamily::Name("semibold".into()))
                                    .color(p.text),
                            );
                            ui.label(
                                RichText::new(if self.syncing {
                                    "同步中…"
                                } else if configured {
                                    "GitHub 已连接"
                                } else {
                                    "尚未配置"
                                })
                                .size(10.5)
                                .color(p.text_muted),
                            );
                        });
                    });
                });
            if let Some(release) = self.latest_release.as_ref() {
                ui.add_space(8.0);
                let label = format!("有新版本 {}", release.version);
                if nav_item(ui, Icon::Refresh, &label, false, p)
                    .on_hover_text("打开设置查看更新")
                    .clicked()
                {
                    self.settings_tab = SettingsTab::Security;
                    self.page = MainPage::Settings;
                }
            }
        });
    }

    fn settings_page(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, p: &Palette) {
        ui.label(
            RichText::new("设置")
                .size(26.0)
                .family(FontFamily::Name("semibold".into()))
                .color(p.text),
        );
        ui.label(
            RichText::new("GitHub 密文备份与本地安全")
                .size(12.0)
                .color(p.text_muted),
        );
        ui.add_space(18.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(170.0, ui.available_height()),
                egui::Layout::top_down(Align::Min),
                |ui| {
                    ui.set_width(160.0);
                    if nav_item(
                        ui,
                        Icon::Cloud,
                        "GitHub",
                        self.settings_tab == SettingsTab::Github,
                        p,
                    )
                    .clicked()
                    {
                        self.settings_tab = SettingsTab::Github;
                    }
                    if nav_item(
                        ui,
                        Icon::Lock,
                        "安全",
                        self.settings_tab == SettingsTab::Security,
                        p,
                    )
                    .clicked()
                    {
                        self.settings_tab = SettingsTab::Security;
                    }
                    if nav_item(
                        ui,
                        Icon::Info,
                        "关于",
                        self.settings_tab == SettingsTab::About,
                        p,
                    )
                    .clicked()
                    {
                        self.settings_tab = SettingsTab::About;
                    }
                },
            );
            ui.add_space(8.0);
            ui.separator();
            ui.add_space(8.0);
            let width = ui.available_width().min(620.0);
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), ui.available_height()),
                egui::Layout::top_down(Align::Min),
                |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.set_width(width);
                            self.settings_tab_content(ui, ctx, p);
                        });
                },
            );
        });
    }

    fn devices_page(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, p: &Palette) {
        ui.label(
            RichText::new("设备")
                .size(26.0)
                .family(FontFamily::Name("semibold".into()))
                .color(p.text),
        );
        ui.label(
            RichText::new("已登记设备与密钥撤销")
                .size(12.0)
                .color(p.text_muted),
        );
        ui.add_space(18.0);
        let machines = self
            .vault
            .as_ref()
            .map(|vault| vault.machines())
            .unwrap_or_default();
        if machines.is_empty() {
            ui.label(RichText::new("保险库未解锁").size(12.5).color(p.text_muted));
        } else {
            for machine in machines {
                egui::Frame::default()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .corner_radius(egui::CornerRadius::same(12))
                    .inner_margin(Margin::same(14))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width().min(620.0));
                        ui.horizontal(|ui| {
                            icons::widget(ui, Icon::Devices, 18.0, p.text_muted);
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(&machine.label)
                                        .size(13.0)
                                        .family(FontFamily::Name("semibold".into()))
                                        .color(p.text),
                                );
                                ui.label(
                                    RichText::new(short_id(&machine.id))
                                        .size(10.5)
                                        .color(p.text_faint),
                                );
                            });
                            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                if machine.current {
                                    chip(ui, "本机", p.success_text, p.selected);
                                }
                            });
                        });
                    });
                ui.add_space(8.0);
            }
        }

        ui.add_space(18.0);
        egui::Frame::default()
            .fill(p.surface)
            .stroke(Stroke::new(1.0_f32, p.border))
            .corner_radius(egui::CornerRadius::same(14))
            .inner_margin(Margin::same(18))
            .show(ui, |ui| {
                ui.set_width(ui.available_width().min(620.0));
                ui.label(
                    RichText::new("撤销其他设备")
                        .size(16.0)
                        .family(FontFamily::Name("semibold".into()))
                        .color(p.text),
                );
                ui.add_space(6.0);
                callout(
                    ui,
                    Icon::Alert,
                    "将轮换数据密钥并重新加密整个保险库，需要密码和恢复码。",
                    p.danger,
                    p,
                );
                ui.add_space(12.0);
                field_label(ui, "主密码", p);
                text_field(ui, &mut self.revoke_password, "输入主密码", true, p, 520.0);
                ui.add_space(10.0);
                field_label(ui, "恢复码", p);
                text_field(ui, &mut self.revoke_code, "输入恢复码", false, p, 520.0);
                ui.add_space(14.0);
                if action_button(ui, Icon::Refresh, "确认撤销", ButtonKind::Danger, p).clicked()
                {
                    let result = match &mut self.vault {
                        Some(vault) => {
                            vault.revoke_other_machines(&self.revoke_password, &self.revoke_code)
                        }
                        None => Err(VaultError::Other("保险库未解锁".into())),
                    };
                    match result {
                        Ok(()) => {
                            log::info!("machine revocation completed");
                            self.set_status("已撤销其他设备并轮换密钥", true);
                            self.sync_force = true;
                            self.begin_sync(ctx);
                        }
                        Err(error) => {
                            log::warn!("machine revocation failed: {error}");
                            self.set_status(format!("撤销失败：{error}"), false);
                        }
                    }
                }
            });
    }

    fn main_content(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, p: &Palette, count: usize) {
        let compact = ui.available_width() < 640.0;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("工作区 / 保险库")
                        .size(10.5)
                        .color(p.text_faint),
                );
                ui.add_space(2.0);
                ui.label(
                    RichText::new("保险库")
                        .size(26.0)
                        .family(FontFamily::Name("semibold".into()))
                        .color(p.text),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, Icon::Shield, p, 36.0, false)
                    .on_hover_text("导出加密备份")
                    .clicked()
                {
                    self.export_backup();
                }
                if icon_button(ui, Icon::External, p, 36.0, false)
                    .on_hover_text("导出 Markdown")
                    .clicked()
                {
                    self.export_confirm.clear();
                    self.overlay = Overlay::ExportWarn;
                }
                if action_button(ui, Icon::Plus, "新增", ButtonKind::Secondary, p).clicked() {
                    self.overlay = Overlay::Edit(EditForm::default());
                }
                if action_button(ui, Icon::Image, "导入图片", ButtonKind::Primary, p).clicked()
                {
                    self.import_image_dialog(ctx);
                }
                if icon_button(ui, Icon::Clipboard, p, 36.0, false)
                    .on_hover_text("粘贴图片 (Ctrl+V)")
                    .clicked()
                {
                    self.paste_image(ctx);
                }
                if !compact {
                    search_field(ui, &mut self.search, p, 210.0);
                }
            });
        });
        if compact {
            ui.add_space(10.0);
            search_field(ui, &mut self.search, p, ui.available_width());
        }

        ui.add_space(14.0);
        let gap = 12.0;
        let width = (ui.available_width() - gap * 2.0) / 3.0;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            kpi_card(
                ui,
                Icon::Key,
                "账户总数",
                &count.to_string(),
                "本地加密保存",
                p,
                width,
            );
            kpi_card(
                ui,
                Icon::Devices,
                "本机绑定",
                if self.machine_enrolled {
                    "已登记"
                } else {
                    "未登记"
                },
                "DPAPI / TPM",
                p,
                width,
            );
            let sync_label = if !self.settings.token_sealed.is_empty()
                && !self.settings.github_owner.is_empty()
            {
                if self.settings.auto_sync {
                    "自动同步"
                } else {
                    "手动同步"
                }
            } else {
                "未配置"
            };
            kpi_card(
                ui,
                Icon::Cloud,
                "密文备份",
                sync_label,
                "仅同步密文",
                p,
                width,
            );
        });

        ui.add_space(16.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("全部账户")
                    .size(14.0)
                    .family(FontFamily::Name("semibold".into()))
                    .color(p.text),
            );
            chip(ui, &count.to_string(), p.text_muted, p.surface_alt);
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new("按最近更新").size(10.5).color(p.text_faint));
            });
        });
        ui.add_space(8.0);

        let mut clicked: Option<String> = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let query = self.search.trim().to_lowercase();
                let mut shown = 0usize;
                if let Some(vault) = &self.vault {
                    for entry in vault.entries() {
                        if !query.is_empty() {
                            let haystack =
                               format!(
                                   "{} {} {} {}",
                                   entry.platform,
                                   entry.username,
                                   entry.url,
                                   entry.tags.join(" ")
                               )
                               .to_lowercase();
                            if !haystack.contains(&query) {
                                continue;
                            }
                        }
                        shown += 1;
                        let selected = self.selected.as_deref() == Some(entry.id.as_str());
                        if entry_row(ui, entry, selected, p).clicked() {
                            clicked = Some(entry.id.clone());
                        }
                        ui.add_space(8.0);
                    }
                }
                if shown == 0 {
                    ui.add_space(40.0);
                    ui.vertical_centered(|ui| {
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(96.0), Sense::hover());
                        ui.painter()
                            .circle_filled(rect.center(), 48.0, p.surface_alt);
                        ui.painter().circle_stroke(
                            rect.center(),
                            48.0,
                            Stroke::new(1.0_f32, p.border),
                        );
                        icons::paint(ui.painter(), rect.shrink(26.0), Icon::Shield, p.accent, 1.8);
                        ui.add_space(16.0);
                        ui.label(
                            RichText::new(if count == 0 {
                                "还没有账户"
                            } else {
                                "没有匹配的账户"
                            })
                            .size(18.0)
                            .family(FontFamily::Name("semibold".into()))
                            .color(p.text),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(if count == 0 {
                                "导入或粘贴图片，或手动新增一条"
                            } else {
                                "换个关键词再试试"
                            })
                            .size(12.5)
                            .color(p.text_muted),
                        );
                        if count == 0 {
                            ui.add_space(16.0);
                            ui.horizontal(|ui| {
                                if action_button(
                                    ui,
                                    Icon::Image,
                                    "导入图片",
                                    ButtonKind::Primary,
                                    p,
                                )
                                .clicked()
                                {
                                    self.import_image_dialog(ctx);
                                }
                                if action_button(
                                    ui,
                                    Icon::Clipboard,
                                    "粘贴图片",
                                    ButtonKind::Secondary,
                                    p,
                                )
                                .clicked()
                                {
                                    self.paste_image(ctx);
                                }
                                if action_button(
                                    ui,
                                    Icon::Plus,
                                    "手动新增",
                                    ButtonKind::Secondary,
                                    p,
                                )
                                .clicked()
                                {
                                    self.overlay = Overlay::Edit(EditForm::default());
                                }
                            });
                        }
                    });
                }
            });

        if let Some(id) = clicked {
            self.selected = Some(id);
            self.reveal_password = false;
        }
    }

    fn detail_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, p: &Palette) {
        let Some(entry) = self.selected.as_ref().and_then(|id| {
            self.vault
                .as_ref()
                .and_then(|vault| vault.entries().iter().find(|entry| &entry.id == id))
                .cloned()
        }) else {
            return;
        };

        ui.horizontal(|ui| {
            let (avatar_rect, _) = ui.allocate_exact_size(Vec2::splat(46.0), Sense::hover());
            paint_avatar(ui.painter(), avatar_rect, &entry.platform);
            ui.add_space(2.0);
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(if entry.platform.is_empty() {
                        "未命名平台"
                    } else {
                        &entry.platform
                    })
                    .size(19.0)
                    .family(FontFamily::Name("semibold".into()))
                    .color(p.text),
                );
                if entry.url.is_empty() {
                    ui.label(RichText::new("未填写网址").size(11.5).color(p.text_faint));
                } else {
                    ui.hyperlink_to(
                        RichText::new(&entry.url).size(11.5).color(p.link),
                        &entry.url,
                    );
                }
            });
            ui.with_layout(egui::Layout::right_to_left(Align::Min), |ui| {
                if icon_button(ui, Icon::X, p, 32.0, false).clicked() {
                    self.selected = None;
                }
            });
        });
        ui.add_space(14.0);
        ui.separator();
        ui.add_space(14.0);

        egui::Frame::default()
            .fill(p.surface_alt)
            .stroke(Stroke::new(1.0_f32, p.border))
            .corner_radius(egui::CornerRadius::same(12))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    field_label(ui, "账号", p);
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if icon_button(ui, Icon::Copy, p, 28.0, false).clicked() {
                            ctx.copy_text(entry.username.clone());
                            self.set_status("账号已复制", true);
                        }
                    });
                });
                ui.add_space(4.0);
                ui.label(RichText::new(&entry.username).size(14.0).color(p.text));
            });
        ui.add_space(8.0);

        egui::Frame::default()
            .fill(p.surface_alt)
            .stroke(Stroke::new(1.0_f32, p.border))
            .corner_radius(egui::CornerRadius::same(12))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    field_label(ui, "密码", p);
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if icon_button(ui, Icon::Copy, p, 28.0, false).clicked() {
                            self.copy_secret(ctx, entry.password.clone());
                        }
                        if icon_button(
                            ui,
                            if self.reveal_password {
                                Icon::EyeOff
                            } else {
                                Icon::Eye
                            },
                            p,
                            28.0,
                            false,
                        )
                        .clicked()
                        {
                            self.reveal_password = !self.reveal_password;
                        }
                    });
                });
                ui.add_space(4.0);
                let shown = if self.reveal_password {
                    entry.password.clone()
                } else {
                    "•".repeat(entry.password.chars().count().min(16))
                };
                ui.label(RichText::new(shown).monospace().size(14.0).color(p.text));
            });

        if !entry.tags.is_empty() {
            ui.add_space(14.0);
            field_label(ui, "标签", p);
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                for tag in &entry.tags {
                    chip(ui, tag, p.text_muted, p.surface_alt);
                }
            });
        }

       if !entry.custom_fields.is_empty() {
           ui.add_space(14.0);
           field_label(ui, "自定义词条", p);
           ui.add_space(4.0);
           for (key, val) in &entry.custom_fields {
               ui.horizontal(|ui| {
                   ui.label(
                       RichText::new(key)
                           .size(12.0)
                           .family(FontFamily::Name("semibold".into()))
                           .color(p.text_muted),
                   );
                   ui.label(RichText::new(val).size(13.0).color(p.text));
               });
               ui.add_space(2.0);
           }
       }

        if !entry.note.is_empty() {
            ui.add_space(14.0);
            field_label(ui, "备注", p);
            ui.add_space(4.0);
            ui.label(RichText::new(&entry.note).size(12.5).color(p.text_muted));
        }

        ui.add_space(14.0);
        ui.horizontal(|ui| {
            icons::widget(ui, Icon::Clock, 14.0, p.text_faint);
            ui.label(
                RichText::new(format!(
                    "创建 {}　更新 {}",
                    entry.created_at.get(0..10).unwrap_or(""),
                    entry.updated_at.get(0..10).unwrap_or("")
                ))
                .size(10.5)
                .color(p.text_faint),
            );
        });

        ui.add_space((ui.available_height() - 132.0).max(8.0));
        if full_button(ui, Icon::Edit, "编辑账户", ButtonKind::Primary, p).clicked() {
            self.overlay = Overlay::Edit(EditForm::from_entry(&entry));
        }
        ui.add_space(8.0);
        if full_button(ui, Icon::Trash, "删除账户", ButtonKind::Danger, p).clicked() {
            self.overlay = Overlay::Delete(entry.id.clone());
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            icons::widget(ui, Icon::Lock, 12.0, p.text_faint);
            ui.label(
                RichText::new("密码仅保存在加密保险库中")
                    .size(10.5)
                    .color(p.text_faint),
            );
        });
    }

    fn ui_overlays(&mut self, ctx: &egui::Context) {
        let p = self.palette();
        let current = std::mem::replace(&mut self.overlay, Overlay::None);
        let modal = !matches!(current, Overlay::None);
        if modal {
            egui::Area::new(egui::Id::new("modal_scrim"))
                .fixed_pos(egui::pos2(0.0, 0.0))
                .order(egui::Order::Middle)
                .show(ctx, |ui| {
                    let rect = ctx.screen_rect();
                    let _ = ui.allocate_rect(rect, Sense::click());
                    ui.painter().rect_filled(rect, 0.0, p.scrim);
                });
        }
        match current {
            Overlay::None => {}
            Overlay::OcrBusy => {
                self.overlay = Overlay::OcrBusy;
                egui::Window::new("识别中")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                    .frame(modal_frame(&p))
                    .show(ctx, |ui| {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new("正在识别图片中的账户信息…").size(13.0));
                        });
                    });
            }
            Overlay::Confirm { form, raw } => {
                self.entry_dialog(ctx, "确认识别结果", form, Some(raw), true, &p);
            }
            Overlay::Edit(form) => {
                self.entry_dialog(ctx, "编辑账户", form, None, false, &p);
            }
            #[cfg(any())]
            Overlay::Settings => {
                self.settings_dialog(ctx, &p);
            }
            Overlay::Delete(id) => {
                let mut keep = true;
                egui::Window::new("删除账户")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                    .frame(modal_frame(&p))
                    .show(ctx, |ui| {
                        ui.set_width(360.0);
                        callout(ui, Icon::Alert, "删除后无法恢复，确定继续？", p.danger, &p);
                        ui.add_space(16.0);
                        ui.horizontal(|ui| {
                            if action_button(ui, Icon::Trash, "删除", ButtonKind::Danger, &p)
                                .clicked()
                            {
                                if let Some(vault) = &mut self.vault {
                                    match vault.delete_entry(&id) {
                                        Ok(()) => {
                                            self.selected = None;
                                            self.set_status("条目已删除", true);
                                            self.maybe_sync(ctx);
                                        }
                                        Err(error) => {
                                            self.set_status(format!("删除失败：{error}"), false)
                                        }
                                    }
                                }
                                keep = false;
                            }
                            if action_button(ui, Icon::X, "取消", ButtonKind::Secondary, &p)
                                .clicked()
                            {
                                keep = false;
                            }
                        });
                    });
                if keep {
                    self.overlay = Overlay::Delete(id);
                }
            }
            #[cfg(any())]
            Overlay::Revoke => {
                let mut keep = true;
                egui::Window::new("撤销其他设备")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                    .frame(modal_frame(&p))
                    .show(ctx, |ui| {
                        ui.set_width(400.0);
                        callout(
                            ui,
                            Icon::Alert,
                            "将轮换数据密钥并重新加密整个保险库。",
                            p.danger,
                            &p,
                        );
                        ui.add_space(12.0);
                        field_label(ui, "主密码", &p);
                        text_field(ui, &mut self.revoke_password, "输入主密码", true, &p, 400.0);
                        ui.add_space(10.0);
                        field_label(ui, "恢复码", &p);
                        text_field(ui, &mut self.revoke_code, "输入恢复码", false, &p, 400.0);
                        ui.add_space(16.0);
                        ui.horizontal(|ui| {
                            if action_button(ui, Icon::Refresh, "确认撤销", ButtonKind::Danger, &p)
                                .clicked()
                            {
                                let result = match &mut self.vault {
                                    Some(vault) => vault.revoke_other_machines(
                                        &self.revoke_password,
                                        &self.revoke_code,
                                    ),
                                    None => Err(VaultError::Other("保险库未解锁".into())),
                                };
                                match result {
                                    Ok(()) => {
                                        self.set_status("已撤销其他设备并轮换密钥", true);
                                        self.maybe_sync(ctx);
                                        keep = false;
                                    }
                                    Err(error) => {
                                        self.set_status(format!("撤销失败：{error}"), false);
                                    }
                                }
                            }
                            if action_button(ui, Icon::X, "取消", ButtonKind::Secondary, &p)
                                .clicked()
                            {
                                keep = false;
                            }
                        });
                    });
                if keep {
                    self.overlay = Overlay::Revoke;
                }
            }
            Overlay::ExportWarn => {
                let mut keep = true;
                egui::Window::new("导出明文 Markdown")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                    .frame(modal_frame(&p))
                    .show(ctx, |ui| {
                        ui.set_width(380.0);
                        callout(
                            ui,
                            Icon::Alert,
                            "导出的文件是明文，包含密码。请只保存到信任的位置。",
                            p.danger,
                            &p,
                        );
                        ui.add_space(14.0);
                        ui.label(
                            RichText::new("输入 EXPORT 以确认")
                                .size(11.0)
                                .color(p.text_muted),
                        );
                        ui.add_space(4.0);
                        text_field(ui, &mut self.export_confirm, "EXPORT", false, &p, 380.0);
                        ui.add_space(14.0);
                        ui.horizontal(|ui| {
                            if action_button(ui, Icon::External, "继续导出", ButtonKind::Danger, &p)
                                .clicked()
                            {
                                if self.export_confirm.trim() == "EXPORT" {
                                    self.export_confirm.zeroize();
                                    self.export_markdown();
                                    keep = false;
                                } else {
                                    self.set_status("请输入 EXPORT 确认导出", false);
                                }
                            }
                            if action_button(ui, Icon::X, "取消", ButtonKind::Secondary, &p)
                                .clicked()
                            {
                                self.export_confirm.zeroize();
                                keep = false;
                            }
                        });
                    });
                if keep {
                    self.overlay = Overlay::ExportWarn;
                }
            }
        }
    }

    fn entry_dialog(
        &mut self,
        ctx: &egui::Context,
        title: &str,
        mut form: EditForm,
        raw: Option<String>,
        is_confirm: bool,
        p: &Palette,
    ) -> bool {
        let mut keep = true;
        let mut save = false;
        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(modal_frame(p))
            .show(ctx, |ui| {
                ui.set_width(520.0);
                ui.label(
                    RichText::new(title)
                        .size(20.0)
                        .family(FontFamily::Name("semibold".into()))
                        .color(p.text),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(if is_confirm {
                        "请核对并补全后再保存"
                    } else {
                        "修改后保存到加密保险库"
                    })
                    .size(12.0)
                    .color(p.text_muted),
                );
                if is_confirm {
                    ui.add_space(10.0);
                    callout(
                        ui,
                        Icon::Alert,
                        "识别原文可能包含截图中的其他敏感内容，请只保留需要的字段。",
                        p.warning,
                        p,
                    );
                }
                ui.add_space(16.0);
                edit_form(ui, &mut form, p);
                if let Some(raw) = &raw {
                    ui.add_space(10.0);
                    ui.collapsing("识别原文", |ui| {
                        ui.label(
                            RichText::new(raw.as_str())
                                .monospace()
                                .size(11.5)
                                .color(p.text_muted),
                        );
                    });
                }
                ui.add_space(18.0);
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    if action_button(ui, Icon::Check, "保存", ButtonKind::Primary, p).clicked() {
                        save = true;
                    }
                    if action_button(ui, Icon::X, "取消", ButtonKind::Secondary, p).clicked() {
                        keep = false;
                    }
                });
            });
        if save {
           if is_confirm || form.id.is_none() {
                self.save_new_entry(&form, ctx);
            } else {
                self.save_edit(&form, ctx);
            }
            keep = false;
        }
        if keep {
            self.overlay = if is_confirm {
                Overlay::Confirm {
                    form,
                    raw: raw.unwrap_or_default(),
                }
            } else {
                Overlay::Edit(form)
            };
        }
        keep
    }

    #[cfg(any())]
    fn settings_dialog(&mut self, ctx: &egui::Context, p: &Palette) {
        let mut keep = true;
        egui::Window::new("设置")
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(modal_frame(p))
            .show(ctx, |ui| {
                ui.set_width(720.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("设置")
                            .size(21.0)
                            .family(FontFamily::Name("semibold".into()))
                            .color(p.text),
                    );
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if icon_button(ui, Icon::X, p, 32.0, false).clicked() {
                            keep = false;
                        }
                    });
                });
                ui.add_space(12.0);
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(
                        Vec2::new(150.0, 500.0),
                        egui::Layout::top_down(Align::Min),
                        |ui| {
                            if nav_item(
                                ui,
                                Icon::Cloud,
                                "GitHub",
                                self.settings_tab == SettingsTab::Github,
                                p,
                            )
                            .clicked()
                            {
                                self.settings_tab = SettingsTab::Github;
                            }
                            if nav_item(
                                ui,
                                Icon::Lock,
                                "安全",
                                self.settings_tab == SettingsTab::Security,
                                p,
                            )
                            .clicked()
                            {
                                self.settings_tab = SettingsTab::Security;
                            }
                            if nav_item(
                                ui,
                                Icon::Devices,
                                "设备",
                                self.settings_tab == SettingsTab::Devices,
                                p,
                            )
                            .clicked()
                            {
                                self.settings_tab = SettingsTab::Devices;
                            }
                        },
                    );
                    ui.add_space(12.0);
                    ui.separator();
                    ui.add_space(12.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(520.0, 500.0),
                        egui::Layout::top_down(Align::Min),
                        |ui| {
                            egui::ScrollArea::vertical()
                                .max_height(500.0)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    self.settings_tab_content(ui, ctx, p);
                                });
                        },
                    );
                });
            });
        if keep {
            self.overlay = Overlay::Settings;
        }
    }

    fn update_settings_section(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, p: &Palette) {
        egui::Frame::default()
            .fill(p.surface)
            .stroke(Stroke::new(1.0_f32, p.border))
            .corner_radius(egui::CornerRadius::same(14))
            .inner_margin(Margin::same(18))
            .show(ui, |ui| {
                ui.set_width(ui.available_width().min(620.0));
                ui.label(
                    RichText::new("版本与更新")
                        .size(16.0)
                        .family(FontFamily::Name("semibold".into()))
                        .color(p.text),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!(
                        "当前版本 {}　最新版本 {}",
                        update::current_version(),
                        self.latest_release
                            .as_ref()
                            .map(|release| release.version.to_string())
                                .unwrap_or_else(|| "暂无新版本".into())
                    ))
                    .size(11.5)
                    .color(p.text_muted),
                );
                ui.add_space(10.0);
                if let Some(release) = self.latest_release.clone() {
                    callout(
                        ui,
                        Icon::Alert,
                        &format!("发现新版本 {}", release.tag),
                        p.accent,
                        p,
                    );
                    ui.add_space(8.0);
                    let url = if release.html_url.is_empty() {
                        "https://github.com/YQXYK/AcctVault/releases/latest"
                    } else {
                        release.html_url.as_str()
                    };
                    ui.hyperlink_to(
                        RichText::new("打开 Releases 页面下载").size(11.5).color(p.link),
                        url,
                    );
                    ui.add_space(4.0);
                    if let Some(zip) = &release.zip_name {
                        ui.label(
                            RichText::new(format!("发布包：{zip}")).size(11.0).color(p.text_faint),
                        );
                    }
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("下载后可用 Get-FileHash 校验 SHA-256。程序不会自动替换自身。")
                            .size(11.0)
                            .color(p.text_faint),
                    );
                    ui.add_space(10.0);
                }
                let mut enabled = self.settings.update_check;
                if ui.checkbox(&mut enabled, "自动检查更新（每天最多一次）").changed() {
                    self.settings.update_check = enabled;
                    let _ = self.settings.save();
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if action_button(ui, Icon::Refresh, "立即检查", ButtonKind::Secondary, p)
                        .clicked()
                    {
                        self.set_status("正在检查更新…", true);
                        self.start_update_check(ctx);
                    }
                    if self.update_checking {
                        ui.add(egui::Spinner::new());
                        ui.label(RichText::new("检查中…").size(11.0).color(p.text_muted));
                    }
                });
            });
    }

    fn settings_tab_content(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, p: &Palette) {
        match self.settings_tab {
            SettingsTab::Github => {
                let configured = !self.settings.token_sealed.is_empty()
                    && !self.settings.github_owner.is_empty();
                ui.label(
                    RichText::new("GitHub 密文备份")
                        .size(17.0)
                        .family(FontFamily::Name("semibold".into()))
                        .color(p.text),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("只上传 vault.av 密文，仓库自动创建为私有。")
                        .size(12.0)
                        .color(p.text_muted),
                );
                ui.add_space(12.0);
                ui.label(
                    RichText::new(if self.gh_installed {
                        "✓ 已检测到 gh CLI"
                    } else {
                        "未检测到 gh CLI（不影响绑定，令牌即可）"
                    })
                    .size(11.0)
                    .color(if self.gh_installed {
                        p.success_text
                    } else {
                        p.text_muted
                    }),
                );
                ui.add_space(14.0);
                if configured {
                    egui::Frame::default()
                        .fill(p.surface_alt)
                        .stroke(Stroke::new(1.0_f32, p.border))
                        .corner_radius(egui::CornerRadius::same(10))
                        .inner_margin(Margin::same(14))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                icons::widget(ui, Icon::Check, 18.0, p.success);
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new("已绑定 GitHub")
                                            .size(13.0)
                                            .family(FontFamily::Name("semibold".into()))
                                            .color(p.text),
                                    );
                                    ui.label(
                                        RichText::new(format!(
                                            "账号：{}　仓库：{}",
                                            self.settings.github_owner,
                                            self.settings.github_repo
                                        ))
                                        .size(11.0)
                                        .color(p.text_muted),
                                    );
                                });
                            });
                        });
                    ui.add_space(10.0);
                    ui.checkbox(&mut self.settings.auto_sync, "保存后自动同步");
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "仓库已自动创建为私有，并上传了说明文档，请勿删除该仓库。",
                        )
                        .size(11.0)
                        .color(p.text_muted),
                    );
                } else {
                    egui::Frame::default()
                        .fill(p.surface_alt)
                        .stroke(Stroke::new(1.0_f32, p.border))
                        .corner_radius(egui::CornerRadius::same(10))
                        .inner_margin(Margin::same(14))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                icons::widget(ui, Icon::Cloud, 18.0, p.text_muted);
                                ui.label(
                                    RichText::new(
                                        "尚未绑定。填写令牌后点击绑定，程序将自动创建私有仓库并上传说明文档。",
                                    )
                                    .size(11.5)
                                    .color(p.text_muted),
                                );
                            });
                        });
                }
                ui.add_space(10.0);
                // Manual token field: show if gh not installed, or user has typed a token, or already configured
                if !self.gh_installed || !self.token_input.is_empty() || configured {
                    field_label(ui, "访问令牌", p);
                    text_field(
                        ui,
                        &mut self.token_input,
                        if self.settings.token_sealed.is_empty() {
                            "ghp_... 或 github_pat_..."
                        } else {
                            "已保存，留空则不修改"
                        },
                        true,
                        p,
                        500.0,
                    );
                    ui.add_space(10.0);
                }
                field_label(ui, "代理", p);
                text_field(
                    ui,
                    &mut self.settings.proxy,
                    "http://127.0.0.1:7890",
                    false,
                    p,
                    500.0,
                );
                ui.add_space(14.0);
                if self.binding {
                    ui.label(
                        RichText::new("正在绑定…请在弹出的浏览器中完成 GitHub 授权")
                            .size(13.0)
                            .color(p.accent),
                    );
                }
                ui.horizontal(|ui| {
                    if !configured {
                        let bind_label = if self.gh_installed && self.token_input.trim().is_empty() {
                            "绑定 GitHub（浏览器授权）"
                        } else {
                            "绑定 GitHub"
                        };
                        if action_button(
                            ui,
                            Icon::Check,
                            bind_label,
                            ButtonKind::Primary,
                            p,
                        )
                        .clicked()
                        {
                            self.bind_github(ctx);
                        }
                   } else if !self.token_input.trim().is_empty() {
                       if action_button(
                           ui,
                           Icon::Check,
                           "保存设置",
                           ButtonKind::Primary,
                           p,
                       )
                       .clicked()
                       {
                           self.save_settings();
                       }
                    }
                    if action_button(ui, Icon::Cloud, "测试连接", ButtonKind::Secondary, p)
                        .clicked()
                    {
                        self.test_github(ctx);
                    }
                    if action_button(ui, Icon::Refresh, "立即同步", ButtonKind::Secondary, p)
                        .clicked()
                    {
                        self.sync_now(ctx);
                    }
                });
            }
            SettingsTab::Security => {
                ui.label(
                    RichText::new("启动与安全")
                        .size(17.0)
                        .family(FontFamily::Name("semibold".into()))
                        .color(p.text),
                );
                ui.add_space(12.0);
                if theme_toggle(ui, self.theme, p) {
                    self.toggle_theme(ctx);
                }
                ui.add_space(6.0);
                let mut autostart_enabled = self.settings.autostart;
                if ui
                    .checkbox(&mut autostart_enabled, "开机自启动（后台静默，不弹密码框）")
                    .changed()
                {
                    self.settings.autostart = autostart_enabled;
                    log::info!("autostart set to {autostart_enabled}");
                    if let Err(error) = autostart::set_enabled(autostart_enabled) {
                        self.set_status(format!("自启动设置失败：{error}"), false);
                    }
                }
                ui.add_space(10.0);
                let mut auto_lock = self.settings.auto_lock_minutes;
                if ui
                    .add(
                        egui::Slider::new(&mut auto_lock, 0..=120)
                            .text("无操作自动锁定（分钟，0 为关闭）"),
                    )
                    .changed()
                {
                    self.settings.auto_lock_minutes = auto_lock;
                    let _ = self.settings.save();
                }
                ui.add_space(12.0);
                callout(
                    ui,
                    Icon::Lock,
                    "关闭窗口会留在托盘，退出进程后密钥清零。",
                    p.accent,
                    p,
                );
                ui.add_space(12.0);
                field_label(ui, "运行状态", p);
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "系统托盘：{}　全局快捷键 {}：{}",
                        if self.tray.is_some() {
                            "已启用"
                        } else {
                            "初始化失败"
                        },
                        if self.hotkey_label.is_empty() {
                            "未设置"
                        } else {
                            &self.hotkey_label
                        },
                        if self.hotkey_manager.is_some() {
                            "已注册"
                        } else {
                            "注册失败"
                        }
                    ))
                    .size(12.0)
                    .color(p.text_muted),
                );
                ui.add_space(12.0);
                callout(
                    ui,
                    Icon::Alert,
                    "机器份额使用 Windows DPAPI，未直接调用 TPM 密封接口。",
                    p.warning,
                    p,
                );
                ui.add_space(14.0);
                egui::Frame::default()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .corner_radius(egui::CornerRadius::same(14))
                    .inner_margin(Margin::same(18))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width().min(620.0));
                        ui.label(
                            RichText::new("修改主密码")
                                .size(16.0)
                                .family(FontFamily::Name("semibold".into()))
                                .color(p.text),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("只重新包裹密码份额，条目数据不会重写。")
                                .size(11.0)
                                .color(p.text_muted),
                        );
                        ui.add_space(12.0);
                        field_label(ui, "当前主密码", p);
                        text_field(
                            ui,
                            &mut self.change_old,
                            "输入当前主密码",
                            true,
                            p,
                            520.0,
                        );
                        ui.add_space(10.0);
                        field_label(ui, "新主密码", p);
                        text_field(
                            ui,
                            &mut self.change_new,
                            "至少 8 个字符",
                            true,
                            p,
                            520.0,
                        );
                        ui.add_space(10.0);
                        field_label(ui, "确认新主密码", p);
                        text_field(
                            ui,
                            &mut self.change_confirm,
                            "再次输入新主密码",
                            true,
                            p,
                            520.0,
                        );
                        ui.add_space(14.0);
                        if action_button(ui, Icon::Lock, "修改主密码", ButtonKind::Primary, p)
                            .clicked()
                        {
                            if self.change_new != self.change_confirm {
                                self.set_status("两次输入的新密码不一致", false);
                            } else {
                                let result = match &mut self.vault {
                                    Some(vault) => vault.change_password(
                                        &self.change_old,
                                        &self.change_new,
                                    ),
                                    None => Err(VaultError::Other("保险库未解锁".into())),
                                };
                                match result {
                                    Ok(()) => {
                                        log::info!("master password changed");
                                        self.change_old.zeroize();
                                        self.change_new.zeroize();
                                        self.change_confirm.zeroize();
                                        self.set_status("主密码已修改", true);
                                        self.maybe_sync(ctx);
                                    }
                                    Err(error) => {
                                        log::warn!("change password failed: {error}");
                                        self.set_status(format!("修改失败：{error}"), false);
                                    }
                                }
                            }
                        }
                    });
                ui.add_space(14.0);
                egui::Frame::default()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .corner_radius(egui::CornerRadius::same(14))
                    .inner_margin(Margin::same(18))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width().min(620.0));
                        ui.label(
                            RichText::new("恢复码")
                                .size(16.0)
                                .family(FontFamily::Name("semibold".into()))
                                .color(p.text),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(
                                "重新生成后旧恢复码立即失效；已登记的其他设备不受影响。",
                            )
                            .size(11.0)
                            .color(p.text_muted),
                        );
                        ui.add_space(12.0);
                        field_label(ui, "主密码", p);
                        text_field(
                            ui,
                            &mut self.recovery_password,
                            "输入主密码",
                            true,
                            p,
                            520.0,
                        );
                        ui.add_space(14.0);
                        if action_button(
                            ui,
                            Icon::Refresh,
                            "重新生成恢复码",
                            ButtonKind::Secondary,
                            p,
                        )
                        .clicked()
                        {
                            let result = match &mut self.vault {
                                Some(vault) => vault
                                    .regenerate_recovery(&self.recovery_password),
                                None => Err(VaultError::Other("保险库未解锁".into())),
                            };
                            match result {
                                Ok(code) => {
                                    self.recovery_password.zeroize();
                                    self.new_recovery = Some(code);
                                    self.set_status("恢复码已重新生成，请立即抄写", true);
                                    self.maybe_sync(ctx);
                                }
                                Err(error) => {
                                    log::warn!("regenerate recovery failed: {error}");
                                    self.set_status(format!("生成失败：{error}"), false);
                                }
                            }
                        }
                        if let Some(code) = self.new_recovery.clone() {
                            ui.add_space(14.0);
                            callout(
                                ui,
                                Icon::Alert,
                                "新恢复码只显示这一次，请立即抄写。",
                                p.warning,
                                p,
                            );
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(&code).monospace().size(12.0).color(p.text),
                                );
                                if icon_button(ui, Icon::Copy, p, 26.0, false).clicked() {
                                    self.copy_secret(ctx, code.clone());
                                }
                                if action_button(
                                    ui,
                                    Icon::Check,
                                    "我已保存",
                                    ButtonKind::Secondary,
                                    p,
                                )
                                .clicked()
                                {
                                    if let Some(mut code) = self.new_recovery.take() {
                                        code.zeroize();
                                    }
                                }
                            });
                        }
                    });
                ui.add_space(14.0);
                field_label(ui, "运行日志", p);
                ui.add_space(4.0);
                ui.label(
                    RichText::new(crate::logging::log_path().display().to_string())
                        .size(11.0)
                        .color(p.text_faint),
                );
                ui.add_space(8.0);
                if action_button(ui, Icon::External, "打开日志目录", ButtonKind::Secondary, p)
                    .clicked()
                {
                    if let Err(error) = crate::logging::open_dir() {
                        log::warn!("cannot open log directory: {error}");
                        self.set_status(format!("无法打开日志目录：{error}"), false);
                    }
                }
                ui.add_space(18.0);
                self.update_settings_section(ui, ctx, p);
            }
            #[cfg(any())]
            SettingsTab::Devices => {
                ui.label(
                    RichText::new("已登记设备")
                        .size(17.0)
                        .family(FontFamily::Name("semibold".into()))
                        .color(p.text),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("本机份额由 DPAPI 绑定；撤销其他设备会轮换数据密钥。")
                        .size(12.0)
                        .color(p.text_muted),
                );
                ui.add_space(12.0);
                if let Some(vault) = &self.vault {
                    for machine in vault.machines() {
                        egui::Frame::default()
                            .fill(p.surface_alt)
                            .stroke(Stroke::new(1.0_f32, p.border))
                            .corner_radius(egui::CornerRadius::same(10))
                            .inner_margin(Margin::same(12))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    icons::widget(ui, Icon::Devices, 18.0, p.text_muted);
                                    ui.vertical(|ui| {
                                        ui.label(
                                            RichText::new(&machine.label)
                                                .size(12.5)
                                                .family(FontFamily::Name("semibold".into()))
                                                .color(p.text),
                                        );
                                        ui.label(
                                            RichText::new(short_id(&machine.id))
                                                .size(10.5)
                                                .color(p.text_faint),
                                        );
                                    });
                                    ui.with_layout(
                                        egui::Layout::right_to_left(Align::Center),
                                        |ui| {
                                            if machine.current {
                                                chip(ui, "本机", p.success_text, p.selected);
                                            }
                                        },
                                    );
                                });
                            });
                        ui.add_space(8.0);
                    }
                }
                ui.add_space(8.0);
                if action_button(ui, Icon::Refresh, "撤销其他设备", ButtonKind::Danger, p).clicked()
                {
                    self.revoke_password.clear();
                    self.revoke_code.clear();
                    self.overlay = Overlay::Revoke;
                }
            }
            SettingsTab::About => {
                let p = *p;
                about_page(ui, ctx, &self.settings, self.latest_release.as_ref(), &p);
            }
        }
        ui.add_space(24.0);
    }

    #[cfg(any())]
    fn draw_capture_overlay(&mut self, ctx: &egui::Context, p: &Palette) {
        let Some(image) = &self.shot else {
            self.cancel_capture(ctx);
            return;
        };
        if self.shot_texture.is_none() {
            let color_image = egui::ColorImage::from_rgba_unmultiplied(
                [image.width() as usize, image.height() as usize],
                image.as_raw(),
            );
            self.shot_texture =
                Some(ctx.load_texture("screenshot", color_image, egui::TextureOptions::LINEAR));
        }
        let Some(texture) = &self.shot_texture else {
            return;
        };
        let screen = ctx.screen_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("capture_layer"),
        ));
        painter.image(
            texture.id(),
            screen,
            Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        painter.rect_filled(screen, 0.0, Color32::from_black_alpha(130));

        let pointer = ctx.input(|input| input.pointer.interact_pos());
        if ctx.input(|input| input.pointer.any_pressed()) {
            self.drag_origin = pointer;
            self.selection = None;
        }
        if let (Some(origin), Some(current)) = (self.drag_origin, pointer) {
            if ctx.input(|input| input.pointer.any_down()) {
                self.selection = Some(Rect::from_two_pos(origin, current));
            }
        }
        if ctx.input(|input| input.pointer.any_released()) {
            if let (Some(origin), Some(current)) = (self.drag_origin.take(), pointer) {
                let rect = Rect::from_two_pos(origin, current);
                if rect.width() >= 12.0 && rect.height() >= 12.0 {
                    self.finish_selection(ctx, rect);
                    return;
                }
            }
        }
        if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.cancel_capture(ctx);
            return;
        }

        if let Some(selection) = self.selection {
            let uv = Rect::from_min_max(
                egui::pos2(
                    (selection.min.x - screen.min.x) / screen.width(),
                    (selection.min.y - screen.min.y) / screen.height(),
                ),
                egui::pos2(
                    (selection.max.x - screen.min.x) / screen.width(),
                    (selection.max.y - screen.min.y) / screen.height(),
                ),
            );
            painter.image(texture.id(), selection, uv, Color32::WHITE);
            painter.rect_stroke(
                selection,
                egui::CornerRadius::same(2),
                Stroke::new(2.0_f32, p.accent),
                egui::StrokeKind::Outside,
            );
            painter.text(
                selection.min + Vec2::new(0.0, -20.0),
                Align2::LEFT_BOTTOM,
                format!(
                    "{} × {}",
                    selection.width().round() as i32,
                    selection.height().round() as i32
                ),
                egui::FontId::proportional(13.0),
                Color32::WHITE,
            );
        }

        let pill = Rect::from_center_size(
            egui::pos2(screen.center().x, screen.top() + 44.0),
            Vec2::new(420.0, 38.0),
        );
        painter.rect_filled(
            pill,
            egui::CornerRadius::same(19),
            Color32::from_black_alpha(170),
        );
        painter.text(
            pill.center(),
            Align2::CENTER_CENTER,
            "拖动框选账户信息区域　·　Esc 取消",
            egui::FontId::proportional(14.0),
            Color32::WHITE,
        );
    }

    fn ui_status(&mut self, ctx: &egui::Context) {
        let Some((message, at, ok)) = &self.status else {
            return;
        };
        if at.elapsed() > Duration::from_secs(5) {
            self.status = None;
            return;
        }
        let p = self.palette();
        let message = message.clone();
        let ok = *ok;
        egui::Area::new(egui::Id::new("toast"))
            .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-20.0, -20.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::default()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .corner_radius(egui::CornerRadius::same(12))
                    .inner_margin(Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            icons::widget(
                                ui,
                                if ok { Icon::Check } else { Icon::Alert },
                                17.0,
                                if ok { p.success } else { p.danger },
                            );
                            ui.label(RichText::new(message).size(12.5).color(p.text));
                        });
                    });
            });
    }
}

fn edit_form(ui: &mut egui::Ui, form: &mut EditForm, p: &Palette) {
    egui::Grid::new("entry_form")
        .num_columns(2)
        .spacing([16.0, 10.0])
        .show(ui, |ui| {
            field_label(ui, "平台", p);
            text_field(ui, &mut form.platform, "例如 GitHub", false, p, 360.0);
            ui.end_row();
            field_label(ui, "网址", p);
            text_field(ui, &mut form.url, "https://", false, p, 360.0);
            ui.end_row();
            field_label(ui, "账号", p);
            text_field(ui, &mut form.username, "邮箱或用户名", false, p, 360.0);
            ui.end_row();
            field_label(ui, "密码", p);
            password_field(ui, &mut form.password, p, 360.0);
            ui.end_row();
            field_label(ui, "标签", p);
            text_field(ui, &mut form.tags, "逗号分隔", false, p, 360.0);
            ui.end_row();
            field_label(ui, "备注", p);
            multiline_field(ui, &mut form.note, "可选备注", p, 360.0);
            ui.end_row();
        });
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        field_label(ui, "自定义词条", p);
        ui.add_space(8.0);
        if icon_button(ui, Icon::Plus, p, 28.0, false).clicked() {
            form.custom_fields.push((String::new(), String::new()));
        }
    });
    ui.add_space(6.0);
    let mut remove_idx: Option<usize> = None;
    for (i, (key, val)) in form.custom_fields.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            text_field(ui, key, "字段名", false, p, 120.0);
            ui.add_space(6.0);
            text_field(ui, val, "内容", false, p, 222.0);
            ui.add_space(4.0);
            if icon_button(ui, Icon::Trash, p, 26.0, false).clicked() {
                remove_idx = Some(i);
            }
        });
        ui.add_space(4.0);
    }
    if let Some(i) = remove_idx {
        form.custom_fields.remove(i);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_lock_threshold() {
        assert!(!auto_lock_due(0, Duration::from_secs(3600)));
        assert!(!auto_lock_due(10, Duration::from_secs(599)));
        assert!(auto_lock_due(10, Duration::from_secs(600)));
    }

    #[test]
    fn update_check_interval() {
        let now = 1_800_000_000;
        assert!(update_check_due(0, now));
        assert!(!update_check_due(now - 60, now));
        assert!(update_check_due(now - 24 * 3600, now));
        assert!(update_check_due(now + 3600, now));
    }
}
