#![windows_subsystem = "windows"]

use eframe::egui;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
use winreg::RegKey;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APP_NAME: &str = "Prozorko";
const TITLE: &str = "Prozorko - čekač programa";
static QUIT: AtomicBool = AtomicBool::new(false);

// ---------- Tray ----------

fn show_window(hwnd: isize) {
    let h = hwnd as HWND;
    unsafe {
        ShowWindow(h, SW_SHOW);
        ShowWindow(h, SW_RESTORE);
        SetForegroundWindow(h);
    }
}

fn hide_window(hwnd: isize) {
    unsafe {
        ShowWindow(hwnd as HWND, SW_HIDE);
    }
}

type AnyError = Box<dyn std::error::Error + Send + Sync>;

// Handleri rade i dok je prozor sakriven (tada se update() ne poziva)
fn create_tray(hwnd: isize) -> Result<TrayIcon, AnyError> {
    let open = MenuItem::new("Otvori", true, None);
    let quit = MenuItem::new("Ugasi", true, None);
    let menu = Menu::new();
    menu.append(&open)?;
    menu.append(&quit)?;

    let (open_id, quit_id) = (open.id().clone(), quit.id().clone());
    MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
        if e.id == open_id {
            show_window(hwnd);
        } else if e.id == quit_id {
            QUIT.store(true, Ordering::SeqCst);
            show_window(hwnd);
            unsafe {
                PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0);
            }
        }
    }));
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = e
        {
            show_window(hwnd);
        }
    }));

    // Ikonica 32x32: plavi kvadrat sa belim "prozorom"
    let mut rgba = Vec::with_capacity(32 * 32 * 4);
    for y in 0..32 {
        for x in 0..32 {
            let white = (6..26).contains(&x) && (8..24).contains(&y);
            let px: [u8; 4] = if white { [255, 255, 255, 255] } else { [30, 110, 220, 255] };
            rgba.extend_from_slice(&px);
        }
    }

    Ok(TrayIconBuilder::new()
        .with_tooltip(APP_NAME)
        .with_icon(Icon::from_rgba(rgba, 32, 32)?)
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .build()?)
}

// ---------- Konfiguracija ----------

#[derive(Clone, PartialEq)]
struct Target {
    exe: String,
    borderless: bool,
}

#[derive(Clone, PartialEq)]
struct Config {
    targets: Vec<Target>,
    monitor: usize,
    delay: u64,
}

fn config_path() -> std::path::PathBuf {
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
    std::path::Path::new(&base).join(APP_NAME).join("config.txt")
}

fn load_config() -> Config {
    // Podrazumevano: prvi monitor koji nije glavni
    let second = monitors().iter().position(|m| !m.primary).unwrap_or(0);
    let mut cfg = Config { targets: Vec::new(), monitor: second, delay: 3 };
    let text = std::fs::read_to_string(config_path()).unwrap_or_default();
    for line in text.lines() {
        match line.split_once('=') {
            Some(("monitor", v)) => cfg.monitor = v.parse().unwrap_or(second),
            Some(("delay", v)) => cfg.delay = v.parse().unwrap_or(3),
            Some(("app", v)) => {
                if let Some((exe, b)) = v.split_once('|') {
                    cfg.targets.push(Target { exe: exe.into(), borderless: b == "1" });
                }
            }
            _ => {}
        }
    }
    cfg
}

fn save_config(cfg: &Config) -> std::io::Result<()> {
    let mut out = format!("monitor={}\ndelay={}\n", cfg.monitor, cfg.delay);
    for t in &cfg.targets {
        out += &format!("app={}|{}\n", t.exe, t.borderless as u8);
    }
    let path = config_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, out)
}

// ---------- Autostart ----------

fn run_key() -> std::io::Result<RegKey> {
    RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(RUN_KEY, KEY_READ | KEY_WRITE)
}

fn autostart_enabled() -> bool {
    run_key().and_then(|k| k.get_value::<String, _>(APP_NAME)).is_ok()
}

fn set_autostart(on: bool) -> std::io::Result<()> {
    let key = run_key()?;
    if on {
        let exe = std::env::current_exe()?;
        key.set_value(APP_NAME, &format!("\"{}\" --minimized", exe.display()))
    } else {
        key.delete_value(APP_NAME)
    }
}

// ---------- Windows API ----------

struct Monitor {
    full: RECT,
    work: RECT,
    primary: bool,
}

unsafe extern "system" fn monitor_cb(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    let list = &mut *(data as *mut Vec<Monitor>);
    let mut info: MONITORINFO = std::mem::zeroed();
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(h, &mut info) != 0 {
        list.push(Monitor {
            full: info.rcMonitor,
            work: info.rcWork,
            primary: info.dwFlags & 1 != 0,
        });
    }
    1
}

fn monitors() -> Vec<Monitor> {
    let mut list: Vec<Monitor> = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(monitor_cb),
            &mut list as *mut _ as LPARAM,
        );
    }
    list
}

struct Window {
    hwnd: isize,
    exe: String,
}

unsafe fn exe_name(pid: u32) -> Option<String> {
    let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    if process.is_null() {
        return None;
    }
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len);
    CloseHandle(process);
    if ok == 0 {
        return None;
    }
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    path.rsplit('\\').next().map(|s| s.to_lowercase())
}

unsafe extern "system" fn window_cb(hwnd: HWND, data: LPARAM) -> BOOL {
    let list = &mut *(data as *mut Vec<Window>);
    // Samo pravi glavni prozori: vidljivi, sa naslovom, bez vlasnika
    if IsWindowVisible(hwnd) == 0
        || GetWindowTextLengthW(hwnd) == 0
        || !GetWindow(hwnd, GW_OWNER).is_null()
        || GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0
    {
        return 1;
    }
    let mut r: RECT = std::mem::zeroed();
    GetWindowRect(hwnd, &mut r);
    if IsIconic(hwnd) == 0 && (r.right - r.left < 300 || r.bottom - r.top < 200) {
        return 1;
    }
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if let Some(exe) = exe_name(pid) {
        list.push(Window { hwnd: hwnd as isize, exe });
    }
    1
}

fn windows() -> Vec<Window> {
    let mut list: Vec<Window> = Vec::new();
    unsafe {
        EnumWindows(Some(window_cb), &mut list as *mut _ as LPARAM);
    }
    list
}

fn move_window(hwnd: isize, m: &Monitor, borderless: bool) {
    let h = hwnd as HWND;
    unsafe {
        ShowWindow(h, SW_RESTORE);
        if borderless {
            let style = GetWindowLongPtrW(h, GWL_STYLE);
            SetWindowLongPtrW(h, GWL_STYLE, style & !((WS_CAPTION | WS_THICKFRAME) as isize));
            let r = m.full;
            SetWindowPos(h, HWND_TOP, r.left, r.top, r.right - r.left, r.bottom - r.top,
                SWP_FRAMECHANGED | SWP_SHOWWINDOW);
        } else {
            let r = m.work;
            SetWindowPos(h, HWND_TOP, r.left, r.top, r.right - r.left, r.bottom - r.top,
                SWP_SHOWWINDOW);
            ShowWindow(h, SW_MAXIMIZE);
        }
    }
}

// ---------- Nit koja čeka programe ----------

fn watch(shared: Arc<Mutex<Config>>) {
    // hwnd -> (kad je prvi put viđen, da li je već prebačen)
    let mut seen: HashMap<isize, (Instant, bool)> = HashMap::new();
    loop {
        let cfg = shared.lock().unwrap().clone();
        let found: Vec<(isize, bool)> = windows()
            .iter()
            .filter_map(|w| {
                let t = cfg.targets.iter().find(|t| t.exe == w.exe)?;
                Some((w.hwnd, t.borderless))
            })
            .collect();
        seen.retain(|h, _| found.iter().any(|f| f.0 == *h));
        let mons = monitors();
        for (hwnd, borderless) in found {
            let entry = seen.entry(hwnd).or_insert((Instant::now(), false));
            if entry.1 || entry.0.elapsed().as_secs() < cfg.delay {
                continue;
            }
            if let Some(m) = mons.get(cfg.monitor) {
                move_window(hwnd, m, borderless);
                entry.1 = true;
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

// ---------- UI ----------

struct App {
    shared: Arc<Mutex<Config>>,
    running: BTreeSet<String>,
    input: String,
    autostart: bool,
    start_hidden: bool,
    first_frame_done: bool,
    hwnd: isize,
    _tray: TrayIcon,
    error: String,
}

fn running_apps() -> BTreeSet<String> {
    let me = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    windows().into_iter().map(|w| w.exe).filter(|e| Some(e) != me.as_ref()).collect()
}

fn add_target(cfg: &mut Config, name: &str) {
    let mut exe = name.trim().to_lowercase();
    if exe.is_empty() || exe.contains('|') {
        return;
    }
    if !exe.ends_with(".exe") {
        exe += ".exe";
    }
    if !cfg.targets.iter().any(|t| t.exe == exe) {
        cfg.targets.push(Target { exe, borderless: false });
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        // X samo sakrije u tray, osim kad je izabrano "Ugasi"
        if ctx.input(|i| i.viewport().close_requested()) && !QUIT.load(Ordering::SeqCst) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            hide_window(self.hwnd);
        }
        // eframe sam prikaže prozor posle prvog frejma, pa krijemo tek u drugom
        if self.start_hidden {
            if self.first_frame_done {
                hide_window(self.hwnd);
                self.start_hidden = false;
            } else {
                self.first_frame_done = true;
                ctx.request_repaint();
            }
        }
        let old = self.shared.lock().unwrap().clone();
        let mut cfg = old.clone();

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Programi koji se čekaju");
            let mut remove = None;
            egui::ScrollArea::vertical().id_salt("targets").max_height(180.0).show(ui, |ui| {
                for (i, t) in cfg.targets.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        if ui.button("✖").clicked() {
                            remove = Some(i);
                        }
                        ui.checkbox(&mut t.borderless, "bez okvira");
                        ui.label(&t.exe);
                    });
                }
                if cfg.targets.is_empty() {
                    ui.label("Još ništa nije odabrano.");
                }
            });
            if let Some(i) = remove {
                cfg.targets.remove(i);
            }

            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.input).hint_text("npr. discord.exe"));
                if ui.button("Dodaj").clicked() {
                    add_target(&mut cfg, &self.input);
                    self.input.clear();
                }
            });

            ui.separator();
            ui.horizontal(|ui| {
                ui.label("Trenutno upaljeni:");
                if ui.button("Osveži").clicked() {
                    self.running = running_apps();
                }
            });
            egui::ScrollArea::vertical().id_salt("running").max_height(180.0).show(ui, |ui| {
                for exe in &self.running {
                    let mut on = cfg.targets.iter().any(|t| &t.exe == exe);
                    if ui.checkbox(&mut on, exe).changed() {
                        if on {
                            add_target(&mut cfg, exe);
                        } else {
                            cfg.targets.retain(|t| &t.exe != exe);
                        }
                    }
                }
            });

            ui.separator();
            let labels: Vec<String> = monitors()
                .iter()
                .enumerate()
                .map(|(i, m)| {
                    format!(
                        "Monitor {}: {}x{} (x={}){}",
                        i + 1,
                        m.full.right - m.full.left,
                        m.full.bottom - m.full.top,
                        m.full.left,
                        if m.primary { " - glavni" } else { "" }
                    )
                })
                .collect();
            egui::ComboBox::from_label("Gde da ide")
                .selected_text(labels.get(cfg.monitor).map_or("nije povezan", |s| s.as_str()))
                .show_ui(ui, |ui| {
                    for (i, label) in labels.iter().enumerate() {
                        ui.selectable_value(&mut cfg.monitor, i, label);
                    }
                });
            ui.add(egui::Slider::new(&mut cfg.delay, 0..=30).text("sekundi čekanja"));
            if ui.checkbox(&mut self.autostart, "Pali se uz Windows").changed() {
                if let Err(e) = set_autostart(self.autostart) {
                    self.error = format!("Autostart nije uspeo: {e}");
                    self.autostart = autostart_enabled();
                }
            }
            ui.label("X ga spušta u tray. Za gašenje: desni klik na ikonicu, pa Ugasi.");
            ui.colored_label(egui::Color32::RED, &self.error);
        });

        if cfg != old {
            if let Err(e) = save_config(&cfg) {
                self.error = format!("Ne mogu da sačuvam: {e}");
            }
            *self.shared.lock().unwrap() = cfg;
        }
    }
}

fn main() -> eframe::Result {
    let hidden = std::env::args().any(|a| a == "--minimized");

    // Ako već radi, samo prikaži postojeći prozor
    let title: Vec<u16> = TITLE.encode_utf16().chain(Some(0)).collect();
    let old = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
    if !old.is_null() {
        if !hidden {
            show_window(old as isize);
        }
        return Ok(());
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(TITLE)
            .with_inner_size([460.0, 640.0]),
        ..Default::default()
    };
    eframe::run_native(
        APP_NAME,
        options,
        Box::new(move |cc| {
            let hwnd = match cc.window_handle().map(|h| h.as_raw()) {
                Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
                _ => return Err("Nema Windows prozora".into()),
            };
            let tray = create_tray(hwnd)?;
            let shared = Arc::new(Mutex::new(load_config()));
            let for_thread = shared.clone();
            std::thread::spawn(move || watch(for_thread));
            Ok(Box::new(App {
                shared,
                running: running_apps(),
                input: String::new(),
                autostart: autostart_enabled(),
                start_hidden: hidden,
                first_frame_done: false,
                hwnd,
                _tray: tray,
                error: String::new(),
            }))
        }),
    )
}
