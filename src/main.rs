//! Butler tray app: lightweight system-tray icon and menu driving the worker thread.
//! Supports CLI commands (`--help`, `--version`, `--init`, `--check-config`, `--preview`, `--undo`).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use butler::autostart;
use butler::cli;
use butler::config::{AppPaths, Config};
use butler::instance::{mutex_name_for, SingleInstanceGuard};
use butler::journal::Batch;
use butler::tray_model::{ConfirmLivePrompt, TrayIconKind, TrayModel};
use butler::watcher::{log_line, Cmd, Msg, Status, Worker};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::Duration;
use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::run_return::EventLoopExtRunReturn;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

enum UserEvent {
    Menu(MenuEvent),
    Status(Status),
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn message_box(text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK};
    let t = wide(std::ffi::OsStr::new(text));
    let c = wide(std::ffi::OsStr::new("ButlerWin"));
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            t.as_ptr(),
            c.as_ptr(),
            MB_OK | MB_ICONWARNING,
        )
    };
}

fn confirm_box(text: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONINFORMATION, MB_YESNO,
    };
    let t = wide(std::ffi::OsStr::new(text));
    let c = wide(std::ffi::OsStr::new("Butler — Enable Live Sorting"));
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            t.as_ptr(),
            c.as_ptr(),
            MB_YESNO | MB_ICONINFORMATION | MB_DEFBUTTON2,
        ) == IDYES
    }
}

fn open_in_default_app(path: &Path) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let verb = wide(std::ffi::OsStr::new("open"));
    let file = wide(path.as_os_str());
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
}

/// Show a one-shot informational Windows balloon next to the tray icon.
fn balloon_info(icon: &TrayIcon, text: &str) {
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_INFO, NIIF_INFO, NIM_MODIFY, NOTIFYICONDATAW,
    };
    fn put(to: &mut [u16], s: &str) {
        let last = to.len() - 1;
        to[..last]
            .iter_mut()
            .zip(s.encode_utf16())
            .for_each(|(t, c)| *t = c);
    }
    // SAFETY: plain-data struct valid when zeroed, which also NUL-terminates string buffers.
    let mut n: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    n.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    n.hWnd = icon.window_handle();
    n.uFlags = NIF_INFO;
    n.dwInfoFlags = NIIF_INFO;
    put(&mut n.szInfoTitle, "ButlerWin");
    put(&mut n.szInfo, text);
    for id in 0..8 {
        n.uID = id;
        // SAFETY: `n` is initialized and outlives the call.
        if unsafe { Shell_NotifyIconW(NIM_MODIFY, &n) } != 0 {
            return;
        }
    }
}

fn make_icon(kind: TrayIconKind) -> Icon {
    Icon::from_rgba(butler::tray_model::make_icon_rgba(kind), 32, 32).expect("icon")
}

fn fill(menu: &Submenu, items: Vec<(String, String)>) {
    while menu.remove_at(0).is_some() {}
    let any = !items.is_empty();
    for (id, label) in items {
        let _ = menu.append(&MenuItem::with_id(id, label, true, None));
    }
    menu.set_enabled(any);
}

struct Tray {
    icon: TrayIcon,
    status: MenuItem,
    mode_toggle: MenuItem,
    sweep_desktop: MenuItem,
    resume_item: MenuItem,
    autostart_item: CheckMenuItem,
    profile_menu: Submenu,
    recent_menu: Submenu,
    not_sorted_menu: Submenu,
    profile_items: Vec<(Option<String>, CheckMenuItem)>,
    model: TrayModel,
}

impl Tray {
    fn build(model: TrayModel) -> Tray {
        let status = MenuItem::with_id("status", model.status_text(), false, None);
        let mode_toggle = MenuItem::with_id("toggle_mode", model.mode_toggle_label(), true, None);
        let profile_menu = Submenu::new("Focus Profile", model.profile_menu_enabled());
        let resume_item = MenuItem::with_id("resume", "Resume", model.paused, None);
        let pause = Submenu::with_items(
            "Pause Sorting",
            true,
            &[
                &MenuItem::with_id("pause15", "15 minutes", true, None),
                &MenuItem::with_id("pause60", "1 hour", true, None),
                &MenuItem::with_id("pauseinf", "Until restart", true, None),
                &resume_item,
            ],
        )
        .expect("pause menu");
        let sweep_desktop = MenuItem::with_id(
            "sweep",
            "Sweep Desktop Now",
            model.sweep_desktop_enabled(),
            None,
        );
        let recent_menu = Submenu::new("Recent Moves (click to undo)", false);
        let not_sorted_menu = Submenu::new("Not Sorted / Preview", false);
        let autostart_item = CheckMenuItem::with_id(
            "autostart",
            "Start with Windows",
            model.autostart_menu_enabled(),
            model.autostart_enabled,
            None,
        );
        let menu = Menu::with_items(&[
            &status,
            &mode_toggle,
            &MenuItem::with_id("preview", "Preview Sorting Plan", true, None),
            &profile_menu,
            &recent_menu,
            &not_sorted_menu,
            &PredefinedMenuItem::separator(),
            &sweep_desktop,
            &MenuItem::with_id("rescue", "Rescue Downloads from Temp", true, None),
            &MenuItem::with_id("undo", "Undo Last Move", true, None),
            &pause,
            &PredefinedMenuItem::separator(),
            &autostart_item,
            &MenuItem::with_id("open", "Open rules.toml", true, None),
            &MenuItem::with_id("open_logs", "Open Data Folder", true, None),
            &MenuItem::with_id("reload", "Reload Config", true, None),
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id("quit", "Quit", true, None),
        ])
        .expect("menu");
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(model.tooltip_text(None))
            .with_icon(make_icon(model.icon_kind()))
            .build()
            .expect("tray icon");
        let mut t = Tray {
            icon,
            status,
            mode_toggle,
            sweep_desktop,
            resume_item,
            autostart_item,
            profile_menu,
            recent_menu,
            not_sorted_menu,
            profile_items: Vec::new(),
            model,
        };
        let profiles = t.model.profiles.clone();
        let active = t.model.active_profile.clone();
        t.set_profiles(&profiles, active);
        t
    }

    fn sync_ui(&self) {
        self.status.set_text(self.model.status_text());
        self.mode_toggle.set_text(self.model.mode_toggle_label());
        self.sweep_desktop
            .set_enabled(self.model.sweep_desktop_enabled());
        self.resume_item.set_enabled(self.model.paused);
        self.autostart_item
            .set_enabled(self.model.autostart_menu_enabled());
        self.autostart_item
            .set_checked(self.model.autostart_enabled);
        let _ = self.icon.set_icon(Some(make_icon(self.model.icon_kind())));
    }

    fn set_missing(&mut self, missing: Vec<String>) {
        self.model.missing = missing;
        self.sync_ui();
    }

    fn set_profiles(&mut self, profiles: &[String], active: Option<String>) {
        while self.profile_menu.remove_at(0).is_some() {}
        self.profile_items.clear();
        self.model.profiles = profiles.to_vec();
        let has_profiles = self.model.profile_menu_enabled();
        self.profile_menu.set_enabled(has_profiles);
        if has_profiles {
            let mut entries: Vec<Option<String>> = vec![None];
            entries.extend(profiles.iter().cloned().map(Some));
            for e in entries {
                let label = e.clone().unwrap_or_else(|| "None (standard routes)".into());
                let id = format!("profile:{}", e.as_deref().unwrap_or(""));
                let item = CheckMenuItem::with_id(id, label, true, e == active, None);
                let _ = self.profile_menu.append(&item);
                self.profile_items.push((e, item));
            }
        }
        self.set_active(active);
    }

    fn set_active(&mut self, active: Option<String>) {
        for (name, item) in &self.profile_items {
            item.set_checked(*name == active);
        }
        self.model.active_profile = active;
        self.sync_ui();
    }

    fn set_recent(&mut self, batches: Vec<Batch>) {
        self.model.recent = batches;
        fill(&self.recent_menu, self.model.recent_menu_items());
    }

    fn set_not_sorted(&mut self, files: Vec<(PathBuf, String)>) {
        self.model.not_sorted = files;
        fill(&self.not_sorted_menu, self.model.not_sorted_menu_items());
    }

    fn set_paused(&mut self, paused: bool) {
        self.model.paused = paused;
        self.sync_ui();
    }
}

fn shut_down(
    tx: &Sender<Msg>,
    handle: &mut Option<std::thread::JoinHandle<()>>,
    tray: &mut Option<Tray>,
) {
    MenuEvent::set_event_handler(None);
    if let Some(h) = handle.take() {
        let _ = tx.send(Msg::Cmd(Cmd::Quit));
        let _ = h.join();
    }
    *tray = None;
}

fn main() {
    if let Some(code) = cli::maybe_run() {
        std::process::exit(code);
    }
    let paths = match AppPaths::resolve() {
        Ok(paths) => paths,
        Err(e) => {
            message_box(&e);
            return;
        }
    };
    let mutex_name = mutex_name_for(&paths.dir, paths.is_sandboxed);
    let _instance = match SingleInstanceGuard::acquire(&mutex_name) {
        Some(g) => g,
        None => return,
    };
    let (cfg, first_run) = match Config::load_or_create_with_flag(&paths) {
        Ok(res) => res,
        Err(e) => {
            log_line(&paths, &format!("startup config error: {e}"));
            message_box(&format!(
                "Butler could not load {}:\n\n{e}",
                paths.rules.display()
            ));
            if paths.rules.exists() {
                open_in_default_app(&paths.rules);
            }
            return;
        }
    };
    let initial_profiles: Vec<String> = cfg.profiles.iter().map(|p| p.name.clone()).collect();
    let initial_dry_run = cfg.general.dry_run;
    let initial_enabled: Vec<String> = cfg
        .folders
        .iter()
        .filter(|f| f.enabled)
        .map(|f| f.name.clone())
        .collect();
    let sandboxed = paths.is_sandboxed;
    let initial_autostart = std::env::current_exe()
        .map(|exe| autostart::is_enabled_for(&exe, sandboxed))
        .unwrap_or(false);

    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e| {
        let _ = proxy.send_event(UserEvent::Menu(e));
    })));

    let status_proxy = std::sync::Mutex::new(event_loop.create_proxy());
    let on_status = Box::new(move |s| {
        if let Ok(p) = status_proxy.lock() {
            let _ = p.send_event(UserEvent::Status(s));
        }
    });
    let worker = match Worker::new(cfg, paths.clone(), on_status) {
        Ok(w) => w,
        Err(e) => {
            log_line(&paths, &format!("startup journal error: {e}"));
            message_box(&format!(
                "Butler could not open {}:\n\n{e}",
                paths.journal.display()
            ));
            return;
        }
    };
    let tx: Sender<Msg> = worker.sender();
    let mut worker_slot = Some(worker);
    let mut handle: Option<std::thread::JoinHandle<()>> = None;
    let mut tray: Option<Tray> = None;

    event_loop.run_return(move |event, _, control_flow| {
        let send = |c: Cmd| {
            let _ = tx.send(Msg::Cmd(c));
        };
        *control_flow = ControlFlow::Wait;
        match event {
            Event::NewEvents(StartCause::Init) => {
                let model = TrayModel::new(
                    initial_profiles.clone(),
                    initial_dry_run,
                    initial_enabled.clone(),
                    sandboxed,
                    initial_autostart,
                );
                let first_notice = first_run.then(|| model.first_run_balloon_text()).flatten();
                let built = Tray::build(model);
                if let Some(note) = first_notice {
                    balloon_info(&built.icon, note);
                }
                tray = Some(built);
                if let Some(w) = worker_slot.take() {
                    handle = Some(std::thread::spawn(move || w.run()));
                }
            }
            Event::UserEvent(UserEvent::Status(s)) => {
                let Some(t) = tray.as_mut() else { return };
                match s {
                    Status::Info(msg) => {
                        let _ = t.icon.set_tooltip(Some(t.model.tooltip_text(Some(&msg))));
                    }
                    Status::Config {
                        profiles,
                        active,
                        dry_run,
                        enabled_folders,
                    } => {
                        t.model.dry_run = dry_run;
                        t.model.enabled_folders = enabled_folders;
                        t.set_profiles(&profiles, active);
                    }
                    Status::Paused(p) => t.set_paused(p),
                    Status::Watching { missing } => t.set_missing(missing),
                    Status::Recent(b) => t.set_recent(b),
                    Status::NotSorted(f) => t.set_not_sorted(f),
                    Status::OpenFile(p) => open_in_default_app(&p),
                }
            }
            Event::UserEvent(UserEvent::Menu(e)) => {
                let id = e.id.0.as_str();
                match id {
                    "toggle_mode" => {
                        let currently_dry = tray.as_ref().is_some_and(|t| t.model.dry_run);
                        if currently_dry {
                            let prompt =
                                tray.as_ref().map(|t| t.model.confirm_enable_live_prompt());
                            match prompt {
                                Some(ConfirmLivePrompt::Ready(msg)) if confirm_box(&msg) => {
                                    send(Cmd::SetDryRun(false));
                                }
                                Some(ConfirmLivePrompt::NoEnabledFolders(msg)) => {
                                    message_box(&msg);
                                }
                                _ => {}
                            }
                        } else {
                            send(Cmd::SetDryRun(true));
                        }
                    }
                    "sweep" => send(Cmd::SweepDesktop),
                    "undo" => send(Cmd::Undo),
                    "rescue" => send(Cmd::RescueTemp),
                    "preview" => send(Cmd::Preview),
                    "pause15" => send(Cmd::Pause(Some(Duration::from_secs(15 * 60)))),
                    "pause60" => send(Cmd::Pause(Some(Duration::from_secs(60 * 60)))),
                    "pauseinf" => send(Cmd::Pause(None)),
                    "resume" => send(Cmd::Resume),
                    "autostart" => {
                        if let Ok(exe) = std::env::current_exe() {
                            let next = !autostart::is_enabled_for(&exe, sandboxed);
                            match autostart::set_enabled(&exe, next, sandboxed) {
                                Ok(()) => {
                                    if let Some(t) = tray.as_mut() {
                                        t.model.autostart_enabled = next;
                                        t.sync_ui();
                                    }
                                }
                                Err(err) => message_box(&format!(
                                    "Could not update Windows Startup:\n\n{err}"
                                )),
                            }
                        }
                    }
                    "open" => open_in_default_app(&paths.rules),
                    "open_logs" => open_in_default_app(&paths.dir),
                    "reload" => send(Cmd::Reload),
                    "quit" => {
                        shut_down(&tx, &mut handle, &mut tray);
                        *control_flow = ControlFlow::Exit;
                    }
                    _ => {
                        if let Some(b) = id.strip_prefix("undo:").and_then(|b| b.parse().ok()) {
                            send(Cmd::UndoBatch(b));
                        } else if let Some(dir) =
                            id.strip_prefix("show:").and_then(|p| Path::new(p).parent())
                        {
                            open_in_default_app(dir);
                        } else if let Some(name) = id.strip_prefix("profile:") {
                            let name = (!name.is_empty()).then(|| name.to_string());
                            if let Some(t) = tray.as_mut() {
                                t.set_active(name.clone());
                            }
                            send(Cmd::SetProfile(name));
                        }
                    }
                }
            }
            Event::LoopDestroyed => {
                shut_down(&tx, &mut handle, &mut tray);
            }
            _ => {}
        }
    });
}
