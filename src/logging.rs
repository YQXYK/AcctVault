use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use log::{Level, LevelFilter, Metadata, Record};

const MAX_BYTES: u64 = 2 * 1024 * 1024;
const KEEP_OLD: usize = 3;

struct State {
    file: File,
    size: u64,
}

struct FileLogger {
    path: PathBuf,
    state: Mutex<State>,
}

pub fn log_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("ACCTVAULT_HOME") {
        return PathBuf::from(home).join("logs");
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("AcctVault").join("logs")
}

pub fn log_path() -> PathBuf {
    log_dir().join("acctvault.log")
}

pub fn init() -> Result<()> {
    let dir = log_dir();
    fs::create_dir_all(&dir).context("cannot create log directory")?;
    let path = log_path();
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .context("cannot open log file")?;
    let size = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    let logger = FileLogger {
        path,
        state: Mutex::new(State { file, size }),
    };
    log::set_boxed_logger(Box::new(logger)).map_err(|error| anyhow::anyhow!(error))?;
    log::set_max_level(if cfg!(debug_assertions) {
        LevelFilter::Debug
    } else {
        LevelFilter::Info
    });
    install_panic_hook();
    log::info!("=== AcctVault {} started ===", env!("CARGO_PKG_VERSION"));
    Ok(())
}

pub fn open_dir() -> Result<()> {
    let dir = log_dir();
    fs::create_dir_all(&dir)?;
    std::process::Command::new("explorer")
        .arg(&dir)
        .spawn()
        .context("cannot open log directory")?;
    Ok(())
}

impl log::Log for FileLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        if metadata.target().starts_with("acctvault") {
            metadata.level() <= log::max_level()
        } else {
            metadata.level() <= Level::Warn
        }
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let timestamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        let line = format!(
            "{} {:<5} [{}] {}\n",
            timestamp,
            record.level(),
            record.target(),
            record.args()
        );
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.size + line.len() as u64 > MAX_BYTES {
            rotate(&self.path, &mut state);
        }
        let _ = state.file.write_all(line.as_bytes());
        let _ = state.file.flush();
        state.size += line.len() as u64;
        #[cfg(debug_assertions)]
        eprint!("{line}");
    }

    fn flush(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let _ = state.file.flush();
    }
}

fn rotate(path: &Path, state: &mut State) {
    let _ = state.file.flush();
    for index in (1..KEEP_OLD).rev() {
        let from = path.with_file_name(format!("acctvault.{index}.log"));
        let to = path.with_file_name(format!("acctvault.{}.log", index + 1));
        if from.exists() {
            let _ = fs::remove_file(&to);
            let _ = fs::rename(&from, &to);
        }
    }
    let first = path.with_file_name("acctvault.1.log");
    let _ = fs::remove_file(&first);
    let _ = fs::rename(path, &first);
    if let Ok(file) = OpenOptions::new().create(true).append(true).open(path) {
        state.file = file;
        state.size = 0;
    }
}

fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("panic: {info}");
        previous(info);
    }));
}
