#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// Schreibt eine Zeile nach ~/Library/Logs/Fluester.log (und stderr).
macro_rules! logf {
    ($($arg:tt)*) => { crate::write_log(&format!($($arg)*)) };
}
pub(crate) use logf;

mod audio;
mod keys;
mod paste;

use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Mutex;
use std::time::Duration;

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, LogicalPosition, Manager};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Shortcut, ShortcutState};
use transcribe_rs::onnx::parakeet::ParakeetModel;
use transcribe_rs::onnx::Quantization;
use transcribe_rs::transcriber::{EnergyAdaptiveChunked, EnergyAdaptiveConfig, Transcriber};
use transcribe_rs::TranscribeOptions;

const MIN_SAMPLES: usize = audio::TARGET_RATE as usize * 3 / 10;

/// Die zwei Kurzbefehle der App.
#[derive(Clone, Copy, PartialEq)]
enum Role {
    /// Gedrückt halten = aufnehmen (Push-to-talk).
    Hold,
    /// Freihändig: Aufnahme läuft weiter, bis das Kürzel oder die Halten-Taste erneut gedrückt wird.
    Toggle,
}
const DEFAULT_HOLD: &str = "RightCommand";
const DEFAULT_TOGGLE: &str = "RightCommand+Space";

/// Welcher Kurzbefehl im Aufnahme-Modus gerade neu belegt wird (0 = Halten, 1 = Freihändig).
static CAPTURE_ROLE: AtomicU8 = AtomicU8::new(0);

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Idle,
    Recording,
    Transcribing,
}

struct Shortcuts {
    hold: String,
    toggle: String,
}

struct State {
    phase: Mutex<Phase>,
    /// Halten-Taste ist gerade unten (filtert Tastenwiederholung).
    key_down: AtomicBool,
    /// Aufnahme läuft freihändig weiter, auch wenn die Halten-Taste losgelassen wird.
    latched: AtomicBool,
    shortcuts: Mutex<Shortcuts>,
    audio: Sender<audio::Cmd>,
    jobs: Sender<Vec<f32>>,
    menu_items: Mutex<Option<MenuItems>>,
}

struct MenuItems {
    menu: Menu<tauri::Wry>,
    hold: MenuItem<tauri::Wry>,
    toggle: MenuItem<tauri::Wry>,
    /// Warnhinweis; steht nur im Menü, solange eine Berechtigung fehlt.
    access: MenuItem<tauri::Wry>,
    access_shown: bool,
}

pub fn write_log(msg: &str) {
    use std::io::Write;
    eprintln!("{msg}");
    let Some(home) = std::env::var_os("HOME") else { return };
    let path = PathBuf::from(home).join("Library/Logs/Fluester.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "[{secs}] {msg}");
    }
}

fn set_phase(app: &AppHandle, phase: Phase) {
    *app.state::<State>().phase.lock().unwrap() = phase;
    let name = match phase {
        Phase::Idle => "idle",
        Phase::Recording => "recording",
        Phase::Transcribing => "transcribing",
    };
    let _ = app.emit("state", name);
    // Knöpfe der Pille gibt es nur während der Aufnahme.
    keys::PILL_ACTIVE.store(phase == Phase::Recording, Ordering::SeqCst);
    if phase != Phase::Recording && keys::HOVER.swap(false, Ordering::SeqCst) {
        let _ = app.emit("hover", false);
    }
}

fn on_hover(app: &AppHandle, hover: bool) {
    let _ = app.emit("hover", hover);
}

/// Klick auf einen Knopf der Pille.
fn on_click(app: &AppHandle, click: keys::Click) {
    let state = app.state::<State>();
    if *state.phase.lock().unwrap() != Phase::Recording {
        return;
    }
    match click {
        keys::Click::Cancel => cancel_recording(app),
        // Anheften = freihändig weiterlaufen lassen. Erneuter Klick löst wieder
        // und beendet die Aufnahme, falls die Halten-Taste nicht gedrückt ist.
        keys::Click::Pin => {
            if !state.latched.load(Ordering::SeqCst) {
                logf!("Freihändig-Modus an (angeheftet)");
                set_latched(app, true);
            } else {
                set_latched(app, false);
                if !state.key_down.load(Ordering::SeqCst) {
                    stop_recording(app, true);
                }
            }
        }
    }
}

fn set_latched(app: &AppHandle, latched: bool) {
    app.state::<State>().latched.store(latched, Ordering::SeqCst);
    let _ = app.emit("latched", latched);
}

fn start_recording(app: &AppHandle, latched: bool) {
    let _ = app.state::<State>().audio.send(audio::Cmd::Start);
    let _ = app.global_shortcut().register("Escape");
    logf!("Aufnahme gestartet{}", if latched { " (freihändig)" } else { "" });
    set_latched(app, latched);
    set_phase(app, Phase::Recording);
}

fn stop_recording(app: &AppHandle, transcribe: bool) {
    let state = app.state::<State>();
    let _ = app.global_shortcut().unregister("Escape");
    if !transcribe {
        logf!("Aufnahme abgebrochen");
        let _ = state.audio.send(audio::Cmd::Cancel);
        return set_phase(app, Phase::Idle);
    }
    let (tx, rx) = channel();
    let _ = state.audio.send(audio::Cmd::Stop(tx));
    let samples = rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
    logf!("Aufnahme beendet: {:.1} s", samples.len() as f32 / audio::TARGET_RATE as f32);
    if samples.len() < MIN_SAMPLES {
        return set_phase(app, Phase::Idle);
    }
    set_phase(app, Phase::Transcribing);
    let _ = state.jobs.send(samples);
}

fn cancel_recording(app: &AppHandle) {
    let state = app.state::<State>();
    let phase = *state.phase.lock().unwrap();
    if phase == Phase::Recording {
        state.key_down.store(false, Ordering::SeqCst);
        stop_recording(app, false);
    }
}

/// Halten-Kurzbefehl gedrückt/losgelassen.
fn on_hold(app: &AppHandle, pressed: bool) {
    let state = app.state::<State>();
    let phase = *state.phase.lock().unwrap();
    let latched = state.latched.load(Ordering::SeqCst);

    if pressed {
        if state.key_down.swap(true, Ordering::SeqCst) {
            return; // Tastenwiederholung
        }
        match phase {
            Phase::Idle => start_recording(app, false),
            // Freihändige Aufnahme endet mit dem nächsten Druck auf die Halten-Taste.
            Phase::Recording if latched => stop_recording(app, true),
            _ => {}
        }
    } else {
        state.key_down.store(false, Ordering::SeqCst);
        if phase == Phase::Recording && !latched {
            stop_recording(app, true);
        }
    }
}

/// Freihändig-Kurzbefehl gedrückt.
fn on_toggle(app: &AppHandle) {
    let state = app.state::<State>();
    let phase = *state.phase.lock().unwrap();
    match phase {
        Phase::Idle => start_recording(app, true),
        Phase::Recording if !state.latched.load(Ordering::SeqCst) => {
            logf!("Freihändig-Modus an");
            set_latched(app, true);
        }
        Phase::Recording => stop_recording(app, true),
        Phase::Transcribing => {}
    }
}

/// Handler für Kurzbefehle, die über das System registriert sind (normale Kombinationen).
fn on_global_shortcut(app: &AppHandle, shortcut: &Shortcut, pressed: bool) {
    if shortcut.key == Code::Escape && shortcut.mods.is_empty() {
        if pressed {
            cancel_recording(app);
        }
        return;
    }
    let (hold, toggle) = {
        let s = app.state::<State>();
        let sc = s.shortcuts.lock().unwrap();
        (Shortcut::from_str(&sc.hold).ok(), Shortcut::from_str(&sc.toggle).ok())
    };
    if hold.as_ref() == Some(shortcut) {
        on_hold(app, pressed);
    } else if toggle.as_ref() == Some(shortcut) && pressed {
        on_toggle(app);
    }
}

/// Parakeet verarbeitet nur begrenzt lange Abschnitte am Stück (bei ~8 Minuten
/// brach die Inferenz ab). Längere Aufnahmen werden deshalb an Sprechpausen in
/// Stücke von etwa 45 s geteilt, einzeln transkribiert und wieder zusammengesetzt.
fn transcribe(model: &mut ParakeetModel, samples: &[f32]) -> Result<String, String> {
    let mut chunker = EnergyAdaptiveChunked::new(
        EnergyAdaptiveConfig {
            target_chunk_secs: 45.0,
            search_window_secs: 8.0,
            padding_secs: 0.2,
            ..Default::default()
        },
        TranscribeOptions::default(),
    );
    chunker
        .transcribe(model, samples)
        .map(|r| r.text.split_whitespace().collect::<Vec<_>>().join(" "))
        .map_err(|e| e.to_string())
}

/// Sicherungskopie der letzten Aufnahme (16 kHz, 16 bit, mono), damit bei einem
/// Fehler nichts verloren geht. Wird bei jeder Aufnahme überschrieben.
fn save_backup(app: &AppHandle, samples: &[f32]) -> Option<PathBuf> {
    let path = app.path().app_data_dir().ok()?.join("letzte-aufnahme.wav");
    std::fs::create_dir_all(path.parent()?).ok()?;
    let data_len = (samples.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&audio::TARGET_RATE.to_le_bytes());
    wav.extend_from_slice(&(audio::TARGET_RATE * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        wav.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    std::fs::write(&path, wav).ok()?;
    Some(path)
}

/// Lädt das Modell einmalig und arbeitet danach Aufnahmen der Reihe nach ab.
fn spawn_transcriber(app: AppHandle, model_dir: PathBuf) -> Sender<Vec<f32>> {
    let (tx, rx) = channel::<Vec<f32>>();
    std::thread::spawn(move || {
        let mut model = match ParakeetModel::load(&model_dir, &Quantization::Int8) {
            Ok(m) => Some(m),
            Err(e) => {
                logf!("Modell konnte nicht geladen werden ({}): {e}", model_dir.display());
                None
            }
        };
        for samples in rx {
            let backup = save_backup(&app, &samples);
            let started = std::time::Instant::now();
            let result = match model.as_mut() {
                Some(m) => transcribe(m, &samples),
                None => Err("Modell nicht geladen".into()),
            };
            logf!("Transkription dauerte {:.1?}", started.elapsed());
            if let (Err(_), Some(path)) = (&result, &backup) {
                logf!("Aufnahme gesichert unter {}", path.display());
            }
            let ok = match result {
                Ok(text) if text.is_empty() => {
                    logf!("Nichts erkannt (Stille?)");
                    true
                }
                Ok(text) => match paste::insert(&text) {
                    Ok(true) => {
                        logf!("{} Zeichen eingefügt", text.chars().count());
                        true
                    }
                    Ok(false) => {
                        logf!("Bedienungshilfen fehlen – Text liegt nur in der Zwischenablage");
                        paste::accessibility_granted(true);
                        false
                    }
                    Err(e) => {
                        logf!("Einfügen: {e}");
                        false
                    }
                },
                Err(e) => {
                    logf!("Transkription: {e}");
                    false
                }
            };
            if !ok {
                let _ = app.emit("state", "error");
                std::thread::sleep(Duration::from_millis(900));
            }
            set_phase(&app, Phase::Idle);
        }
    });
    tx
}

/// Hält den Status-Eintrag im Menü aktuell, damit fehlende Freigaben sichtbar sind.
fn watch_permissions(app: AppHandle) {
    std::thread::spawn(move || {
        let mut last = None;
        loop {
            let now = (paste::accessibility_granted(false), keys::TAP_ACTIVE.load(Ordering::SeqCst));
            if last != Some(now) {
                last = Some(now);
                logf!("Bedienungshilfen: {}, Tastatur-Lauscher: {}", now.0, now.1);
                let h = app.clone();
                let _ = app.run_on_main_thread(move || {
                    if let Some(items) = h.state::<State>().menu_items.lock().unwrap().as_mut() {
                        let missing = !now.0;
                        if missing && !items.access_shown {
                            let _ = items.menu.insert(&items.access, 0);
                        } else if !missing && items.access_shown {
                            let _ = items.menu.remove(&items.access);
                        }
                        items.access_shown = missing;
                    }
                });
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

fn model_dir(app: &AppHandle) -> PathBuf {
    let bundled = app.path().resource_dir().map(|d| d.join("model")).unwrap_or_default();
    if bundled.join("vocab.txt").exists() {
        bundled
    } else {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources/model")
    }
}

// ---------- Kurzbefehle ----------

fn valid(role: Role, s: &str) -> bool {
    keys::modifier_keycode(s).is_some()
        || Shortcut::from_str(s).is_ok()
        || (role == Role::Toggle && keys::sided_combo(s).is_some())
}

fn activate(app: &AppHandle, role: Role, s: &str) {
    if let Some(code) = keys::modifier_keycode(s) {
        match role {
            Role::Hold => keys::HOLD_MOD.store(code, Ordering::SeqCst),
            Role::Toggle => {
                keys::TOGGLE_KEY.store(-1, Ordering::SeqCst);
                keys::TOGGLE_MOD.store(code, Ordering::SeqCst);
            }
        }
    } else if let (Role::Toggle, Some((m, k))) = (role, keys::sided_combo(s)) {
        keys::TOGGLE_KEY.store(k, Ordering::SeqCst);
        keys::TOGGLE_MOD.store(m, Ordering::SeqCst);
    } else if let Err(e) = app.global_shortcut().register(s) {
        logf!("Kurzbefehl {s}: {e}");
    }
}

fn deactivate(app: &AppHandle, role: Role, s: &str) {
    match role {
        Role::Hold => keys::HOLD_MOD.store(-1, Ordering::SeqCst),
        Role::Toggle => keys::TOGGLE_MOD.store(-1, Ordering::SeqCst),
    }
    if Shortcut::from_str(s).is_ok() {
        let _ = app.global_shortcut().unregister(s);
    }
}

fn config_file(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_config_dir().ok().map(|d| d.join("config.json"))
}

fn load_config(app: &AppHandle) -> Shortcuts {
    let cfg = config_file(app)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .unwrap_or_default();
    let get = |key: &str, role, default: &str| {
        cfg[key].as_str().filter(|s| valid(role, s)).unwrap_or(default).to_string()
    };
    Shortcuts {
        hold: get("hold", Role::Hold, DEFAULT_HOLD),
        toggle: get("toggle", Role::Toggle, DEFAULT_TOGGLE),
    }
}

/// Setzt beide Kurzbefehle neu (Main-Thread), speichert sie und aktualisiert das Menü.
fn set_shortcuts(app: &AppHandle, hold: &str, toggle: &str) {
    let state = app.state::<State>();
    let mut sc = state.shortcuts.lock().unwrap();
    deactivate(app, Role::Hold, &sc.hold);
    deactivate(app, Role::Toggle, &sc.toggle);
    if valid(Role::Hold, hold) && valid(Role::Toggle, toggle) && hold != toggle {
        sc.hold = hold.to_string();
        sc.toggle = toggle.to_string();
        if let Some(path) = config_file(app) {
            let _ = std::fs::create_dir_all(path.parent().unwrap());
            let _ = std::fs::write(path, serde_json::json!({ "hold": hold, "toggle": toggle }).to_string());
        }
        logf!("Kurzbefehle: Halten {hold}, Freihändig {toggle}");
    } else {
        logf!("Kurzbefehl abgelehnt: Halten {hold}, Freihändig {toggle}");
    }
    activate(app, Role::Hold, &sc.hold);
    activate(app, Role::Toggle, &sc.toggle);
    if let Some(items) = state.menu_items.lock().unwrap().as_ref() {
        let _ = items.hold.set_text(format!("Halten: {} …", keys::label(&sc.hold)));
        let _ = items.toggle.set_text(format!("Toggle: {} …", keys::label(&sc.toggle)));
    };
}

/// Aufnahme-Modus: die nächste Taste/Kombination wird der neue Kurzbefehl für `role`.
fn begin_capture(app: &AppHandle, role: Role) {
    if !keys::TAP_ACTIVE.load(Ordering::SeqCst) {
        paste::accessibility_granted(true);
        let _ = app.emit("state", "error");
        let app = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(900));
            let _ = app.emit("state", "idle");
        });
        return;
    }
    cancel_recording(app);
    {
        let state = app.state::<State>();
        let sc = state.shortcuts.lock().unwrap();
        deactivate(app, Role::Hold, &sc.hold);
        deactivate(app, Role::Toggle, &sc.toggle);
    }
    CAPTURE_ROLE.store(role as u8, Ordering::SeqCst);
    keys::CAPTURING.store(true, Ordering::SeqCst);
    let _ = app.emit("state", "capture");
}

fn end_capture(app: &AppHandle, captured: Option<keys::Captured>) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let (mut hold, mut toggle) = {
            let s = handle.state::<State>();
            let sc = s.shortcuts.lock().unwrap();
            (sc.hold.clone(), sc.toggle.clone())
        };
        let for_toggle = CAPTURE_ROLE.load(Ordering::SeqCst) == Role::Toggle as u8;
        let new = captured.and_then(|c| match c {
            keys::Captured::Solo(name) => Some(name),
            keys::Captured::Combo { plain, sided } => {
                // „Taste bei gehaltener Halten-Taste“ nur fürs Freihändig-Kürzel und nur
                // mit der Halten-Taste selbst – sonst ein normaler Kurzbefehl.
                let with_hold_key = sided.filter(|s| for_toggle && s.split_once('+').is_some_and(|(m, _)| m == hold));
                with_hold_key.or(plain)
            }
        });
        if let Some(new) = new {
            if for_toggle { toggle = new } else { hold = new }
        }
        set_shortcuts(&handle, &hold, &toggle);
        let _ = handle.emit("state", "idle");
    });
}

fn build_tray(app: &AppHandle) -> tauri::Result<MenuItems> {
    let none = None::<&str>;
    // Klick auf einen der beiden Einträge belegt die Taste neu.
    let hold = MenuItem::with_id(app, "set:hold", "Halten: –", true, none)?;
    let toggle = MenuItem::with_id(app, "set:toggle", "Toggle: –", true, none)?;
    let access = MenuItem::with_id(app, "access", "⚠ Bedienungshilfen freigeben …", true, none)?;
    let quit = MenuItem::with_id(app, "quit", "Beenden", true, Some("Cmd+Q"))?;
    let menu = Menu::with_items(app, &[&hold, &toggle, &PredefinedMenuItem::separator(app)?, &quit])?;

    TrayIconBuilder::new()
        .icon_templated(Image::from_bytes(include_bytes!("../icons/tray.png"))?)
        .menu(&menu)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "quit" => app.exit(0),
            "set:hold" => begin_capture(app, Role::Hold),
            "set:toggle" => begin_capture(app, Role::Toggle),
            "access" => {
                paste::accessibility_granted(true);
                let _ = std::process::Command::new("open")
                    .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
                    .spawn();
            }
            _ => {}
        })
        .build(app)?;
    Ok(MenuItems { menu, hold, toggle, access, access_shown: false })
}

/// Setzt das Overlay mittig direkt unter die Notch bzw. Menüleiste.
fn place_overlay(app: &AppHandle) {
    let Some(win) = app.get_webview_window("overlay") else { return };
    let _ = win.set_ignore_cursor_events(true);
    if let Ok(Some(mon)) = win.primary_monitor() {
        let scale = mon.scale_factor();
        let width = mon.size().width as f64 / scale;
        let left = mon.position().x as f64 / scale;
        // Höhe der Menüleiste; auf Notch-Displays mindestens die Notch-Höhe.
        let top = (mon.work_area().position.y - mon.position().y) as f64 / scale;
        let win_w = win.outer_size().map(|s| s.width as f64 / scale).unwrap_or(160.0);
        let top = top.max(38.0);
        let _ = win.set_position(LogicalPosition::new(left + (width - win_w) / 2.0, top));
        // Für Hover/Klick-Erkennung: Mitte und Oberkante der Pille (6 pt Abstand im Fenster).
        keys::PILL_CX.store((left + width / 2.0).round() as i64, Ordering::SeqCst);
        keys::PILL_TOP.store((top + 6.0).round() as i64, Ordering::SeqCst);
    }
}

fn main() {
    tauri::Builder::default()
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, shortcut, event| {
                    on_global_shortcut(app, shortcut, event.state == ShortcutState::Pressed)
                })
                .build(),
        )
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            let handle = app.handle().clone();

            let shortcuts = load_config(&handle);
            let (hold, toggle) = (shortcuts.hold.clone(), shortcuts.toggle.clone());
            let items = build_tray(&handle)?;
            app.manage(State {
                phase: Mutex::new(Phase::Idle),
                key_down: AtomicBool::new(false),
                latched: AtomicBool::new(false),
                shortcuts: Mutex::new(shortcuts),
                audio: audio::spawn(handle.clone()),
                jobs: spawn_transcriber(handle.clone(), model_dir(&handle)),
                menu_items: Mutex::new(Some(items)),
            });
            keys::spawn(
                handle.clone(),
                keys::Callbacks {
                    hover: on_hover,
                    click: on_click,
                    hold: on_hold,
                    toggle: on_toggle,
                    captured: end_capture,
                },
            );
            set_shortcuts(&handle, &hold, &toggle);

            // Nur für Tests: startet nach 3 s den Aufnahme-Modus (Wert "toggle" oder "hold").
            #[cfg(debug_assertions)]
            if let Ok(role) = std::env::var("FLUESTER_CAPTURE") {
                let h = handle.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(3));
                    let h2 = h.clone();
                    let role = if role == "toggle" { Role::Toggle } else { Role::Hold };
                    let _ = h.run_on_main_thread(move || begin_capture(&h2, role));
                });
            }

            place_overlay(&handle);
            // Fragt einmalig nach der Bedienungshilfen-Freigabe (für Tasten und ⌘V).
            let trusted = paste::accessibility_granted(true);
            logf!("Start v{}: Bedienungshilfen {trusted}", env!("CARGO_PKG_VERSION"));
            watch_permissions(handle.clone());
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("Flüster konnte nicht gestartet werden");
}
