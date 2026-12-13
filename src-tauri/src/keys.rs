//! Tastatur-Lauscher (CGEventTap). Wird für alles gebraucht, was normale
//! globale Kurzbefehle nicht können:
//!  - einzelne Modifier-Tasten als Auslöser, links/rechts unterschieden
//!  - „Taste während gehaltener Modifier-Taste“ (z. B. rechte ⌘ + Leertaste)
//!  - Aufnahme-Modus: die nächste gedrückte Kombination wird Kurzbefehl
//! Benötigt die Bedienungshilfen-Freigabe.

use core_foundation::base::TCFType;
use core_foundation::runloop::{kCFRunLoopCommonModes, CFRunLoop};
use core_graphics::event::{
    CGEventFlags, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventType, EventField,
};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::time::Duration;
use tauri::AppHandle;

/// Einzeltasten, die als Auslöser taugen: (Name, Keycode, Anzeige).
pub const MODIFIER_KEYS: &[(&str, i64, &str)] = &[
    ("RightCommand", 54, "Rechte ⌘-Taste"),
    ("RightOption", 61, "Rechte ⌥-Taste"),
    ("RightControl", 62, "Rechte ⌃-Taste"),
    ("RightShift", 60, "Rechte ⇧-Taste"),
    ("LeftCommand", 55, "Linke ⌘-Taste"),
    ("LeftOption", 58, "Linke ⌥-Taste"),
    ("LeftControl", 59, "Linke ⌃-Taste"),
    ("LeftShift", 56, "Linke ⇧-Taste"),
    ("Fn", 63, "fn-Taste"),
];

/// Halten-Taste (Keycode einer Einzeltaste) oder -1.
pub static HOLD_MOD: AtomicI64 = AtomicI64::new(-1);
/// Freihändig-Kürzel im Lauscher: Modifier-Taste (oder -1) …
pub static TOGGLE_MOD: AtomicI64 = AtomicI64::new(-1);
/// … plus Taste, die bei gehaltener Modifier-Taste gedrückt wird (-1 = Modifier allein).
pub static TOGGLE_KEY: AtomicI64 = AtomicI64::new(-1);
/// Aufnahme-Modus für einen neuen Kurzbefehl.
pub static CAPTURING: AtomicBool = AtomicBool::new(false);
pub static TAP_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Die Pille ist sichtbar und bedienbar (Aufnahme läuft).
pub static PILL_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Bildschirmposition der Pille in Punkten: Mitte (x) und Oberkante (y).
pub static PILL_CX: AtomicI64 = AtomicI64::new(0);
pub static PILL_TOP: AtomicI64 = AtomicI64::new(0);
/// Maus ist über der Pille.
pub static HOVER: AtomicBool = AtomicBool::new(false);
static SWALLOW_MOUSE_UP: AtomicBool = AtomicBool::new(false);

// Maße der Pille – müssen zu ui/index.html passen.
const PILL_HEIGHT: f64 = 28.0;
const PILL_HALF: f64 = 42.0; // normale Breite 84
const PILL_HALF_HOVER: f64 = 66.0; // aufgeklappt 132
const BUTTON_INNER: f64 = 38.0; // Knöpfe liegen zwischen 38 und 66 Punkten neben der Mitte

/// Bitmaske der gerade gedrückten Modifier-Tasten (Bit = Keycode).
static DOWN: AtomicU64 = AtomicU64::new(0);
static TAP_PORT: AtomicUsize = AtomicUsize::new(0);

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventTapEnable(tap: *mut c_void, enable: bool);
}

pub fn modifier_keycode(name: &str) -> Option<i64> {
    MODIFIER_KEYS.iter().find(|k| k.0 == name).map(|k| k.1)
}

fn modifier_name(keycode: i64) -> Option<&'static str> {
    MODIFIER_KEYS.iter().find(|k| k.1 == keycode).map(|k| k.0)
}

/// Zerlegt z. B. "RightCommand+Space" in (Keycode der Modifier-Taste, Keycode der Taste).
pub fn sided_combo(s: &str) -> Option<(i64, i64)> {
    let (m, k) = s.split_once('+')?;
    Some((modifier_keycode(m)?, (0..128).find(|c| key_name(*c) == Some(k))?))
}

fn key_label(key: &str) -> String {
    match key {
        "Space" => "Leertaste".into(),
        k => k.trim_start_matches("Key").trim_start_matches("Digit").to_string(),
    }
}

/// Lesbare Darstellung, z. B. "Control+Alt+Space" → "⌃⌥ Leertaste".
pub fn label(shortcut: &str) -> String {
    if let Some(k) = MODIFIER_KEYS.iter().find(|k| k.0 == shortcut) {
        return k.2.to_string();
    }
    if let Some((m, k)) = shortcut.split_once('+') {
        if let Some(mk) = MODIFIER_KEYS.iter().find(|x| x.0 == m) {
            return format!("{} + {}", mk.2, key_label(k));
        }
    }
    let mut mods = String::new();
    let mut key = String::new();
    for part in shortcut.split('+') {
        match part {
            "Control" => mods.push('⌃'),
            "Alt" => mods.push('⌥'),
            "Shift" => mods.push('⇧'),
            "Command" => mods.push('⌘'),
            p => key = key_label(p),
        }
    }
    if mods.is_empty() { key } else { format!("{mods} {key}") }
}

fn flag_for(keycode: i64) -> Option<CGEventFlags> {
    Some(match keycode {
        54 | 55 => CGEventFlags::CGEventFlagCommand,
        58 | 61 => CGEventFlags::CGEventFlagAlternate,
        59 | 62 => CGEventFlags::CGEventFlagControl,
        56 | 60 => CGEventFlags::CGEventFlagShift,
        63 => CGEventFlags::CGEventFlagSecondaryFn,
        _ => return None,
    })
}

/// Aktualisiert DOWN anhand eines FlagsChanged-Events und sagt, ob die Taste
/// jetzt unten ist. Die allgemeinen Flags unterscheiden links/rechts nicht
/// (rechte ⌘ loslassen, während linke ⌘ gehalten wird, ändert sie nicht),
/// deshalb wird pro Taste mitgezählt.
fn track(keycode: i64, flags: CGEventFlags) -> bool {
    let Some(flag) = flag_for(keycode) else { return false };
    let bit = 1u64 << keycode;
    let mut mask = DOWN.load(Ordering::SeqCst);
    let down = flags.contains(flag) && mask & bit == 0;
    if down {
        mask |= bit;
    } else {
        mask &= !bit;
    }
    // Flag ganz weg → keine der beiden Seiten ist mehr gedrückt.
    if !flags.contains(flag) {
        for k in 54..=63 {
            if flag_for(k) == Some(flag) {
                mask &= !(1u64 << k);
            }
        }
    }
    DOWN.store(mask, Ordering::SeqCst);
    down
}

fn key_name(keycode: i64) -> Option<&'static str> {
    Some(match keycode {
        0 => "KeyA", 1 => "KeyS", 2 => "KeyD", 3 => "KeyF", 4 => "KeyH", 5 => "KeyG",
        6 => "KeyZ", 7 => "KeyX", 8 => "KeyC", 9 => "KeyV", 11 => "KeyB", 12 => "KeyQ",
        13 => "KeyW", 14 => "KeyE", 15 => "KeyR", 16 => "KeyY", 17 => "KeyT",
        18 => "Digit1", 19 => "Digit2", 20 => "Digit3", 21 => "Digit4", 22 => "Digit6",
        23 => "Digit5", 24 => "Equal", 25 => "Digit9", 26 => "Digit7", 27 => "Minus",
        28 => "Digit8", 29 => "Digit0", 30 => "BracketRight", 31 => "KeyO", 32 => "KeyU",
        33 => "BracketLeft", 34 => "KeyI", 35 => "KeyP", 36 => "Enter", 37 => "KeyL",
        38 => "KeyJ", 39 => "Quote", 40 => "KeyK", 41 => "Semicolon", 42 => "Backslash",
        43 => "Comma", 44 => "Slash", 45 => "KeyN", 46 => "KeyM", 47 => "Period",
        48 => "Tab", 49 => "Space", 50 => "Backquote",
        122 => "F1", 120 => "F2", 99 => "F3", 118 => "F4", 96 => "F5", 97 => "F6",
        98 => "F7", 100 => "F8", 101 => "F9", 109 => "F10", 103 => "F11", 111 => "F12",
        123 => "ArrowLeft", 124 => "ArrowRight", 125 => "ArrowDown", 126 => "ArrowUp",
        _ => return None,
    })
}

/// Normaler globaler Kurzbefehl aus einem Tastendruck; braucht einen Modifier.
fn plain_combo(flags: CGEventFlags, keycode: i64) -> Option<String> {
    let key = key_name(keycode)?;
    let mut parts = Vec::new();
    for (flag, name) in [
        (CGEventFlags::CGEventFlagControl, "Control"),
        (CGEventFlags::CGEventFlagAlternate, "Alt"),
        (CGEventFlags::CGEventFlagShift, "Shift"),
        (CGEventFlags::CGEventFlagCommand, "Command"),
    ] {
        if flags.contains(flag) {
            parts.push(name);
        }
    }
    // Nur Shift + Buchstabe wäre beim Tippen ständig im Weg.
    let only_shift = parts == ["Shift"];
    if (parts.is_empty() || only_shift) && !key.starts_with('F') {
        return None;
    }
    parts.push(key);
    Some(parts.join("+"))
}

/// Ergebnis des Aufnahme-Modus.
pub enum Captured {
    /// Einzelne Modifier-Taste, z. B. "RightCommand".
    Solo(String),
    /// Taste mit Modifiern: als normaler Kurzbefehl ("Command+Space") und –
    /// wenn genau eine Modifier-Taste gehalten war – seitengenau ("RightCommand+Space").
    Combo { plain: Option<String>, sided: Option<String> },
}

#[derive(Clone, Copy)]
pub enum Click {
    Cancel,
    Pin,
}

/// Position relativ zur Pille: (Abstand zur Mitte, liegt in der Höhe der Pille).
fn pill_offset(event: &core_graphics::event::CGEvent) -> (f64, bool) {
    let p = event.location();
    let top = PILL_TOP.load(Ordering::Relaxed) as f64;
    (
        p.x - PILL_CX.load(Ordering::Relaxed) as f64,
        p.y >= top - 3.0 && p.y <= top + PILL_HEIGHT + 3.0,
    )
}

pub struct Callbacks {
    /// Maus über der Pille (true) oder wieder weg (false).
    pub hover: fn(&AppHandle, bool),
    /// Klick auf einen Knopf der Pille.
    pub click: fn(&AppHandle, Click),
    /// Halten-Taste gedrückt (true) / losgelassen (false).
    pub hold: fn(&AppHandle, bool),
    /// Freihändig-Kürzel gedrückt.
    pub toggle: fn(&AppHandle),
    /// Aufnahme-Modus beendet; None bei Esc.
    pub captured: fn(&AppHandle, Option<Captured>),
}

enum Ev {
    Hover(bool),
    Click(Click),
    Modifier { keycode: i64, down: bool, mask: u64 },
    Key { keycode: i64, flags: CGEventFlags, mask: u64, toggle_hit: bool },
}

/// Läuft in einem eigenen Thread, damit der Event-Tap selbst nie blockiert.
fn handle(app: &AppHandle, cb: &Callbacks, armed: &mut bool, candidate: &mut i64, ev: Ev) {
    let ev = match ev {
        Ev::Hover(on) => return (cb.hover)(app, on),
        Ev::Click(c) => return (cb.click)(app, c),
        ev => ev,
    };
    if CAPTURING.load(Ordering::SeqCst) {
        let done = match ev {
            Ev::Key { keycode: 53, .. } => Some(None),
            Ev::Key { keycode, flags, mask, .. } => {
                *candidate = -1;
                let plain = plain_combo(flags, keycode);
                let sided = (mask.count_ones() == 1)
                    .then(|| modifier_name(mask.trailing_zeros() as i64))
                    .flatten()
                    .zip(key_name(keycode))
                    .map(|(m, k)| format!("{m}+{k}"));
                (plain.is_some() || sided.is_some()).then_some(Some(Captured::Combo { plain, sided }))
            }
            Ev::Modifier { keycode, down: true, mask } => {
                *candidate = if mask.count_ones() == 1 { keycode } else { -1 };
                None
            }
            Ev::Modifier { keycode, down: false, .. } => {
                let hit = std::mem::replace(candidate, -1) == keycode;
                modifier_name(keycode).filter(|_| hit).map(|n| Some(Captured::Solo(n.to_string())))
            }
            Ev::Hover(_) | Ev::Click(_) => None,
        };
        if let Some(result) = done {
            CAPTURING.store(false, Ordering::SeqCst);
            (cb.captured)(app, result);
        }
        return;
    }

    match ev {
        Ev::Key { toggle_hit: true, .. } => (cb.toggle)(app),
        Ev::Key { .. } | Ev::Hover(_) | Ev::Click(_) => {}
        Ev::Modifier { keycode, down, mask } => {
            if keycode == HOLD_MOD.load(Ordering::SeqCst) {
                // Nur auslösen, wenn die Taste allein gedrückt wird.
                if down && mask.count_ones() == 1 {
                    *armed = true;
                    (cb.hold)(app, true);
                } else if !down && std::mem::take(armed) {
                    (cb.hold)(app, false);
                }
            }
            let solo_toggle = TOGGLE_KEY.load(Ordering::SeqCst) < 0;
            if down && solo_toggle && keycode == TOGGLE_MOD.load(Ordering::SeqCst) && mask.count_ones() == 1 {
                (cb.toggle)(app);
            }
        }
    }
}

pub fn spawn(app: AppHandle, cb: Callbacks) {
    let (tx, rx) = channel::<Ev>();
    std::thread::spawn(move || {
        let (mut armed, mut candidate) = (false, -1i64);
        for ev in rx {
            handle(&app, &cb, &mut armed, &mut candidate, ev);
        }
    });

    std::thread::spawn(move || loop {
        // Ein Tap, der vor der Freigabe angelegt wird, bekommt nie Tastendrücke –
        // auch nicht nach späterer Freigabe. Deshalb erst warten.
        if !crate::paste::accessibility_granted(false) {
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        let tx = tx.clone();
        let tap = CGEventTap::new(
            CGEventTapLocation::Session,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::Default,
            vec![
                CGEventType::FlagsChanged,
                CGEventType::KeyDown,
                CGEventType::MouseMoved,
                CGEventType::LeftMouseDragged,
                CGEventType::LeftMouseDown,
                CGEventType::LeftMouseUp,
            ],
            move |_proxy, etype, event| {
                match etype {
                    CGEventType::FlagsChanged => {
                        let keycode = event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE);
                        let down = track(keycode, event.get_flags());
                        let _ = tx.send(Ev::Modifier { keycode, down, mask: DOWN.load(Ordering::SeqCst) });
                    }
                    CGEventType::KeyDown => {
                        let keycode = event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE);
                        let repeat = event.get_integer_value_field(EventField::KEYBOARD_EVENT_AUTOREPEAT) != 0;
                        let mask = DOWN.load(Ordering::SeqCst);
                        let capturing = CAPTURING.load(Ordering::SeqCst);
                        let toggle_mod = TOGGLE_MOD.load(Ordering::SeqCst);
                        let toggle_hit = !capturing
                            && toggle_mod >= 0
                            && mask & (1u64 << toggle_mod) != 0
                            && keycode == TOGGLE_KEY.load(Ordering::SeqCst);
                        if !repeat {
                            let _ = tx.send(Ev::Key { keycode, flags: event.get_flags(), mask, toggle_hit });
                        }
                        // Der Tastendruck gehört uns → nicht ans System weiterreichen
                        // (sonst öffnet z. B. ⌘ + Leertaste Spotlight).
                        if toggle_hit || capturing {
                            event.set_type(CGEventType::Null);
                        }
                    }
                    // Die Pille ist ein klick-durchlässiges Fenster (damit sie nie den
                    // Fokus stiehlt); Hover und Klicks werden deshalb hier erkannt.
                    CGEventType::MouseMoved | CGEventType::LeftMouseDragged => {
                        if PILL_ACTIVE.load(Ordering::Relaxed) {
                            let was = HOVER.load(Ordering::Relaxed);
                            let (dx, in_row) = pill_offset(event);
                            // Aufgeklappt ist die Pille breiter – so flackert der Rand nicht.
                            let half = if was { PILL_HALF_HOVER + 4.0 } else { PILL_HALF };
                            let now = in_row && dx.abs() <= half;
                            if now != was {
                                HOVER.store(now, Ordering::Relaxed);
                                let _ = tx.send(Ev::Hover(now));
                            }
                        }
                    }
                    CGEventType::LeftMouseDown => {
                        if PILL_ACTIVE.load(Ordering::Relaxed) && HOVER.load(Ordering::Relaxed) {
                            let (dx, in_row) = pill_offset(event);
                            if in_row && dx.abs() <= PILL_HALF_HOVER {
                                if dx.abs() >= BUTTON_INNER {
                                    let _ = tx.send(Ev::Click(if dx < 0.0 { Click::Cancel } else { Click::Pin }));
                                }
                                SWALLOW_MOUSE_UP.store(true, Ordering::Relaxed);
                                event.set_type(CGEventType::Null);
                            }
                        }
                    }
                    CGEventType::LeftMouseUp => {
                        if SWALLOW_MOUSE_UP.swap(false, Ordering::Relaxed) {
                            event.set_type(CGEventType::Null);
                        }
                    }
                    // macOS hat den Tap pausiert → wieder einschalten.
                    _ => unsafe {
                        let port = TAP_PORT.load(Ordering::SeqCst);
                        if port != 0 {
                            CGEventTapEnable(port as *mut c_void, true);
                        }
                    },
                }
                None
            },
        );

        match tap {
            Ok(tap) => unsafe {
                if let Ok(source) = tap.mach_port.create_runloop_source(0) {
                    TAP_PORT.store(tap.mach_port.as_concrete_TypeRef() as usize, Ordering::SeqCst);
                    CFRunLoop::get_current().add_source(&source, kCFRunLoopCommonModes);
                    tap.enable();
                    TAP_ACTIVE.store(true, Ordering::SeqCst);
                    crate::logf!("Tastatur-Lauscher aktiv");
                    CFRunLoop::run_current();
                    TAP_ACTIVE.store(false, Ordering::SeqCst);
                    TAP_PORT.store(0, Ordering::SeqCst);
                }
            },
            Err(()) => {
                crate::logf!("Tastatur-Lauscher konnte nicht angelegt werden");
                std::thread::sleep(Duration::from_secs(2));
            }
        }
    });
}
