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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Mutex;
use std::time::Duration;

use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, LogicalPosition, Manager};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Shortcut, ShortcutState};
use transcribe_rs::onnx::parakeet::{ParakeetModel, ParakeetParams};
use transcribe_rs::onnx::Quantization;

/// false = Toggle (drücken startet, erneut drücken stoppt), true = Push-to-talk (halten).
static PUSH_TO_TALK: AtomicBool = AtomicBool::new(false);
const MIN_SAMPLES: usize = audio::TARGET_RATE as usize * 3 / 10;
const DEFAULT_SHORTCUT: &str = "Control+Alt+Space";
const SHORTCUTS: &[(&str, &str)] = &[
    ("Alt+Space", "⌥ Leertaste"),
    ("Control+Alt+Space", "⌃⌥ Leertaste"),
    ("Command+Shift+D", "⌘⇧ D"),
    ("F5", "F5"),
    ("RightCommand", "Rechte ⌘-Taste"),
];

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Idle,
    Recording,
    Transcribing,
}

struct State {
    phase: Mutex<Phase>,
    key_down: AtomicBool,
    shortcut: Mutex<String>,
    audio: Sender<audio::Cmd>,
    jobs: Sender<Vec<f32>>,
    shortcut_items: Mutex<Vec<(String, CheckMenuItem<tauri::Wry>)>>,
    custom_item: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
    mode_items: Mutex<Vec<(bool, CheckMenuItem<tauri::Wry>)>>,
    access_item: Mutex<Option<MenuItem<tauri::Wry>>>,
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
}

fn start_recording(app: &AppHandle) {
    let _ = app.state::<State>().audio.send(audio::Cmd::Start);
    let _ = app.global_shortcut().register("Escape");
    logf!("Aufnahme gestartet");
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

fn on_shortcut(app: &AppHandle, shortcut: &Shortcut, pressed: bool) {
    if shortcut.key == Code::Escape && shortcut.mods.is_empty() {
        if pressed {
            cancel_recording(app);
        }
        return;
    }
    trigger(app, pressed);
}

fn cancel_recording(app: &AppHandle) {
    let state = app.state::<State>();
    let phase = *state.phase.lock().unwrap();
    if phase == Phase::Recording {
        state.key_down.store(false, Ordering::SeqCst);
        stop_recording(app, false);
    }
}

/// Auslöser gedrückt/losgelassen – egal ob Tastenkombination oder Einzeltaste.
fn trigger(app: &AppHandle, pressed: bool) {
    let state = app.state::<State>();
    let phase = *state.phase.lock().unwrap();

    if pressed {
        // Tastenwiederholung beim Halten ignorieren.
        if state.key_down.swap(true, Ordering::SeqCst) {
            return;
        }
        match phase {
            Phase::Idle => start_recording(app),
            Phase::Recording => stop_recording(app, true),
            Phase::Transcribing => {}
        }
    } else {
        state.key_down.store(false, Ordering::SeqCst);
        if phase == Phase::Recording && PUSH_TO_TALK.load(Ordering::SeqCst) {
            stop_recording(app, true);
        }
    }
}

/// Lädt das Modell einmalig und arbeitet danach Aufnahmen der Reihe nach ab.
fn spawn_transcriber(app: AppHandle, model_dir: PathBuf) -> Sender<Vec<f32>> {
    let (tx, rx) = channel::<Vec<f32>>();
    std::thread::spawn(move || {
        let mut model = match ParakeetModel::load(&model_dir, &Quantization::Int8) {
            Ok(m) => Some(m),
            Err(e) => {
                crate::logf!("Modell konnte nicht geladen werden ({}): {e}", model_dir.display());
                None
            }
        };
        for samples in rx {
            let result = match model.as_mut() {
                Some(m) => m
                    .transcribe_with(&samples, &ParakeetParams::default())
                    .map(|r| r.text.trim().to_string())
                    .map_err(|e| e.to_string()),
                None => Err("Modell nicht geladen".into()),
            };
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
                    crate::logf!("Transkription: {e}");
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
                    if let Some(item) = h.state::<State>().access_item.lock().unwrap().as_ref() {
                        let text = match now {
                            (true, true) => "✓ Berechtigungen erteilt",
                            (true, false) => "Tastatur-Lauscher startet …",
                            (false, _) => "⚠ Bedienungshilfen freigeben (nötig fürs Einfügen) – klicken",
                        };
                        let _ = item.set_text(text);
                        let _ = item.set_enabled(now != (true, true));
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

fn config_file(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_config_dir().ok().map(|d| d.join("config.json"))
}

fn load_config(app: &AppHandle) -> String {
    let cfg = config_file(app)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .unwrap_or_default();
    PUSH_TO_TALK.store(cfg["mode"] == "push-to-talk", Ordering::SeqCst);
    cfg["shortcut"]
        .as_str()
        .filter(|s| shortcut_valid(s))
        .unwrap_or(DEFAULT_SHORTCUT)
        .to_string()
}

fn save_config(app: &AppHandle, shortcut: &str) {
    let Some(path) = config_file(app) else { return };
    let mode = if PUSH_TO_TALK.load(Ordering::SeqCst) { "push-to-talk" } else { "toggle" };
    let _ = std::fs::create_dir_all(path.parent().unwrap());
    let _ = std::fs::write(path, serde_json::json!({ "shortcut": shortcut, "mode": mode }).to_string());
}

fn set_mode(app: &AppHandle, push_to_talk: bool) {
    cancel_recording(app);
    PUSH_TO_TALK.store(push_to_talk, Ordering::SeqCst);
    let state = app.state::<State>();
    for (ptt, item) in state.mode_items.lock().unwrap().iter() {
        let _ = item.set_checked(*ptt == push_to_talk);
    }
    save_config(app, &state.shortcut.lock().unwrap());
}

fn shortcut_valid(s: &str) -> bool {
    keys::modifier_keycode(s).is_some() || Shortcut::from_str(s).is_ok()
}

fn activate(app: &AppHandle, shortcut: &str) -> bool {
    if let Some(code) = keys::modifier_keycode(shortcut) {
        keys::MODIFIER_TRIGGER.store(code, Ordering::SeqCst);
        // Einzeltasten brauchen den Tastatur-Lauscher und damit die Freigabe.
        if !keys::TAP_ACTIVE.load(Ordering::SeqCst) {
            paste::accessibility_granted(true);
        }
        return true;
    }
    match app.global_shortcut().register(shortcut) {
        Ok(()) => true,
        Err(e) => {
            crate::logf!("Kurzbefehl {shortcut}: {e}");
            false
        }
    }
}

fn deactivate(app: &AppHandle, shortcut: &str) {
    if keys::modifier_keycode(shortcut).is_some() {
        keys::MODIFIER_TRIGGER.store(-1, Ordering::SeqCst);
    } else {
        let _ = app.global_shortcut().unregister(shortcut);
    }
}

/// Muss auf dem Main-Thread laufen (Menü + Kurzbefehl-Registrierung).
fn change_shortcut(app: &AppHandle, new: &str) {
    let state = app.state::<State>();
    let mut current = state.shortcut.lock().unwrap();
    deactivate(app, &current);
    if shortcut_valid(new) && activate(app, new) {
        *current = new.to_string();
        save_config(app, new);
    } else {
        activate(app, &current);
    }
    refresh_menu(&state, &current);
}

fn refresh_menu(state: &State, current: &str) {
    let mut preset = false;
    for (id, item) in state.shortcut_items.lock().unwrap().iter() {
        preset |= id == current;
        let _ = item.set_checked(id == current);
    }
    if let Some(item) = state.custom_item.lock().unwrap().as_ref() {
        let text = if preset { "Eigene: –".to_string() } else { format!("Eigene: {}", keys::label(current)) };
        let _ = item.set_text(text);
        let _ = item.set_checked(!preset);
        let _ = item.set_enabled(!preset);
    }
}

/// Aufnahme-Modus: die nächste Tastenkombination wird der neue Kurzbefehl.
fn begin_capture(app: &AppHandle) {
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
    let state = app.state::<State>();
    deactivate(app, &state.shortcut.lock().unwrap());
    keys::CAPTURING.store(true, Ordering::SeqCst);
    let _ = app.emit("state", "capture");
}

fn end_capture(app: &AppHandle, captured: Option<String>) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let current = handle.state::<State>().shortcut.lock().unwrap().clone();
        change_shortcut(&handle, captured.as_deref().unwrap_or(&current));
        let _ = handle.emit("state", "idle");
    });
}

type Check = CheckMenuItem<tauri::Wry>;
type TrayItems = (Vec<(String, Check)>, Check, Vec<(bool, Check)>, MenuItem<tauri::Wry>);

fn build_tray(app: &AppHandle) -> tauri::Result<TrayItems> {
    let mut items = Vec::new();
    let submenu = Submenu::new(app, "Kurzbefehl", true)?;
    for (id, label) in SHORTCUTS {
        let item = CheckMenuItem::with_id(app, format!("sc:{id}"), label, true, false, None::<&str>)?;
        submenu.append(&item)?;
        items.push((id.to_string(), item));
    }
    let custom = CheckMenuItem::with_id(app, "custom", "Eigene: –", false, false, None::<&str>)?;
    let capture = MenuItem::with_id(app, "capture", "Tastenkombi aufnehmen …", true, None::<&str>)?;
    submenu.append_items(&[&PredefinedMenuItem::separator(app)?, &custom, &capture])?;
    let ptt = PUSH_TO_TALK.load(Ordering::SeqCst);
    let toggle_item = CheckMenuItem::with_id(app, "mode:toggle", "Toggle – drücken startet, erneut drücken stoppt", true, !ptt, None::<&str>)?;
    let ptt_item = CheckMenuItem::with_id(app, "mode:ptt", "Push-to-talk – gedrückt halten", true, ptt, None::<&str>)?;
    let hint = MenuItem::new(app, "Esc bricht die Aufnahme ab", false, None::<&str>)?;
    let access = MenuItem::with_id(app, "access", "Bedienungshilfen: wird geprüft …", false, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Flüster beenden", true, Some("Cmd+Q"))?;
    let menu = Menu::with_items(
        app,
        &[
            &toggle_item,
            &ptt_item,
            &PredefinedMenuItem::separator(app)?,
            &submenu,
            &hint,
            &PredefinedMenuItem::separator(app)?,
            &access,
            &PredefinedMenuItem::separator(app)?,
            &quit,
        ],
    )?;

    TrayIconBuilder::new()
        .icon_templated(Image::from_bytes(include_bytes!("../icons/tray.png"))?)
        .menu(&menu)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "quit" => app.exit(0),
            "capture" => begin_capture(app),
            "access" => {
                paste::accessibility_granted(true);
                let _ = std::process::Command::new("open")
                    .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
                    .spawn();
            }
            "mode:toggle" => set_mode(app, false),
            "mode:ptt" => set_mode(app, true),
            // Klick auf den eigenen Kurzbefehl soll ihn nicht abwählen.
            "custom" => refresh_menu(&app.state::<State>(), &app.state::<State>().shortcut.lock().unwrap()),
            id => {
                if let Some(sc) = id.strip_prefix("sc:") {
                    change_shortcut(app, sc);
                }
            }
        })
        .build(app)?;
    Ok((items, custom, vec![(false, toggle_item), (true, ptt_item)], access))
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
        let _ = win.set_position(LogicalPosition::new(left + (width - win_w) / 2.0, top.max(38.0)));
    }
}

fn main() {
    tauri::Builder::default()
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, shortcut, event| {
                    on_shortcut(app, shortcut, event.state == ShortcutState::Pressed)
                })
                .build(),
        )
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            let handle = app.handle().clone();

            let shortcut = load_config(&handle);
            let (items, custom, modes, access) = build_tray(&handle)?;
            app.manage(State {
                phase: Mutex::new(Phase::Idle),
                key_down: AtomicBool::new(false),
                shortcut: Mutex::new(shortcut.clone()),
                audio: audio::spawn(handle.clone()),
                jobs: spawn_transcriber(handle.clone(), model_dir(&handle)),
                shortcut_items: Mutex::new(items),
                custom_item: Mutex::new(Some(custom)),
                mode_items: Mutex::new(modes),
                access_item: Mutex::new(Some(access)),
            });
            keys::spawn(
                handle.clone(),
                keys::Callbacks { trigger, interrupted: cancel_recording, captured: end_capture },
            );
            activate(&handle, &shortcut);
            refresh_menu(&app.state::<State>(), &shortcut);

            // Nur für Tests: startet nach 3 s den Aufnahme-Modus für einen neuen Kurzbefehl.
            #[cfg(debug_assertions)]
            if std::env::var_os("FLUESTER_CAPTURE").is_some() {
                let h = handle.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(3));
                    let h2 = h.clone();
                    let _ = h.run_on_main_thread(move || begin_capture(&h2));
                });
            }

            place_overlay(&handle);
            // Fragt einmalig nach der Bedienungshilfen-Freigabe (für ⌘V und Einzeltasten).
            let trusted = paste::accessibility_granted(true);
            logf!(
                "Start v{}: Kurzbefehl {shortcut}, Push-to-talk {}, Bedienungshilfen {trusted}",
                env!("CARGO_PKG_VERSION"),
                PUSH_TO_TALK.load(Ordering::SeqCst)
            );
            watch_permissions(handle.clone());
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("Flüster konnte nicht gestartet werden");
}
