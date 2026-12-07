#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use acctvault::app::App;
use eframe::egui;
use windows::core::w;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, SetEvent, EVENT_MODIFY_STATE,
};

struct Instance {
    secondary: bool,
    mutex: Option<isize>,
    show_event: Option<isize>,
}

fn acquire_instance() -> Instance {
    unsafe {
        match CreateMutexW(None, true, w!("Local\\AcctVaultSingleton")) {
            Ok(mutex) => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    if let Ok(event) =
                        OpenEventW(EVENT_MODIFY_STATE, false, w!("Local\\AcctVaultShow"))
                    {
                        let _ = SetEvent(event);
                    }
                    Instance {
                        secondary: true,
                        mutex: None,
                        show_event: None,
                    }
                } else {
                    let show_event = CreateEventW(None, false, false, w!("Local\\AcctVaultShow"))
                        .ok()
                        .map(|handle| handle.0 as isize);
                    Instance {
                        secondary: false,
                        mutex: Some(mutex.0 as isize),
                        show_event,
                    }
                }
            }
            Err(_) => Instance {
                secondary: false,
                mutex: None,
                show_event: None,
            },
        }
    }
}

fn main() -> eframe::Result {
    if let Err(error) = acctvault::logging::init() {
        eprintln!("logging init failed: {error}");
    }
    log::info!("process starting");

    let instance = acquire_instance();
    if instance.secondary {
        log::info!("secondary instance exiting");
        return Ok(());
    }
    let _mutex = instance.mutex;

    let autostart = std::env::args().any(|arg| arg == "--autostart");
    let show_event = instance.show_event;

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1000.0, 680.0])
            .with_min_inner_size([820.0, 540.0])
            .with_position([80.0, 80.0])
            .with_icon(egui::IconData {
                rgba: acctvault::app::icon_rgba_size(64),
                width: 64,
                height: 64,
            })
            .with_title("账户密匣")
            .with_visible(!autostart),
        ..Default::default()
    };

    eframe::run_native(
        "AcctVault",
        options,
        Box::new(move |cc| Ok(Box::new(App::new(cc, autostart, show_event)))),
    )
}
