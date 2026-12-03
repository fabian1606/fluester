//! Tastatur-Lauscher (CGEventTap, reicht alle Events unverändert durch). Wird für zwei Dinge gebraucht,
//! die normale globale Kurzbefehle nicht können:
//!  - einzelne Modifier-Tasten als Auslöser (z. B. rechte ⌘-Taste)
//!  - Aufnahme-Modus: die nächste gedrückte Tastenkombination wird Kurzbefehl
//! Benötigt die Bedienungshilfen-Freigabe; bis dahin wird regelmäßig neu versucht.

use core_foundation::runloop::{kCFRunLoopCommonModes, CFRunLoop};
use core_graphics::event::{
    CGEventFlags, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventType, EventField,
};
use core_foundation::base::TCFType;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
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

/// Keycode der aktiven Einzeltaste oder -1, wenn ein normaler Kurzbefehl aktiv ist.
pub static MODIFIER_TRIGGER: AtomicI64 = AtomicI64::new(-1);
/// Aufnahme-Modus für einen neuen Kurzbefehl.
pub static CAPTURING: AtomicBool = AtomicBool::new(false);
pub static TAP_ACTIVE: AtomicBool = AtomicBool::new(false);

static TAP_PORT: AtomicUsize = AtomicUsize::new(0);

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventTapEnable(tap: *mut c_void, enable: bool);
}

pub fn modifier_keycode(name: &str) -> Option<i64> {
    MODIFIER_KEYS.iter().find(|k| k.0 == name).map(|k| k.1)
}

/// Lesbare Darstellung, z. B. "Control+Alt+Space" → "⌃⌥ Leertaste".
pub fn label(shortcut: &str) -> String {
    if let Some(k) = MODIFIER_KEYS.iter().find(|k| k.0 == shortcut) {
        return k.2.to_string();
    }
    let mut mods = String::new();
    let mut key = String::new();
    for part in shortcut.split('+') {
        match part {
            "Control" => mods.push('⌃'),
            "Alt" => mods.push('⌥'),
            "Shift" => mods.push('⇧'),
            "Command" => mods.push('⌘'),
            "Space" => key = "Leertaste".into(),
            p => key = p.trim_start_matches("Key").trim_start_matches("Digit").to_string(),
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

fn modifier_count(flags: CGEventFlags) -> usize {
    [
        CGEventFlags::CGEventFlagCommand,
        CGEventFlags::CGEventFlagAlternate,
        CGEventFlags::CGEventFlagControl,
        CGEventFlags::CGEventFlagShift,
    ]
    .iter()
    .filter(|f| flags.contains(**f))
    .count()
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

/// Baut aus einem Tastendruck einen Kurzbefehl; normale Tasten brauchen einen Modifier.
fn combo(flags: CGEventFlags, keycode: i64) -> Option<String> {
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

pub struct Callbacks {
    /// Einzeltaste gedrückt (true) / losgelassen (false).
    pub trigger: fn(&AppHandle, bool),
    /// Während die Einzeltaste gehalten wird, kam eine andere Taste (z. B. ⌘C).
    pub interrupted: fn(&AppHandle),
    /// Aufnahme-Modus beendet: neuer Kurzbefehl oder None bei Esc.
    pub captured: fn(&AppHandle, Option<String>),
}

/// Verarbeitet einen Tastatur-Event. Läuft in einem eigenen Thread, damit der
/// Event-Tap selbst nie blockiert (sonst würde macOS ihn abschalten).
fn handle(app: &AppHandle, cb: &Callbacks, armed: &mut bool, candidate: &mut i64, ev: (bool, i64, CGEventFlags)) {
    let (is_key_down, keycode, flags) = ev;
    let is_down = flag_for(keycode).is_some_and(|f| flags.contains(f));

    if CAPTURING.load(Ordering::SeqCst) {
        if is_key_down {
            *candidate = -1;
            if keycode == 53 {
                CAPTURING.store(false, Ordering::SeqCst);
                (cb.captured)(app, None);
            } else if let Some(c) = combo(flags, keycode) {
                CAPTURING.store(false, Ordering::SeqCst);
                (cb.captured)(app, Some(c));
            }
        } else {
            let known = MODIFIER_KEYS.iter().find(|k| k.1 == keycode);
            if is_down {
                let alone = modifier_count(flags) <= 1;
                *candidate = if known.is_some() && alone { keycode } else { -1 };
            } else if let (Some(k), true) = (known, *candidate == keycode) {
                *candidate = -1;
                CAPTURING.store(false, Ordering::SeqCst);
                (cb.captured)(app, Some(k.0.to_string()));
            }
        }
        return;
    }

    let trigger = MODIFIER_TRIGGER.load(Ordering::SeqCst);
    if trigger < 0 {
        return;
    }
    if is_key_down {
        if std::mem::take(armed) {
            (cb.interrupted)(app);
        }
    } else if keycode == trigger {
        if is_down && modifier_count(flags) <= 1 {
            *armed = true;
            (cb.trigger)(app, true);
        } else if !is_down && std::mem::take(armed) {
            (cb.trigger)(app, false);
        }
    }
}

pub fn spawn(app: AppHandle, cb: Callbacks) {
    let (tx, rx) = channel::<(bool, i64, CGEventFlags)>();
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
            vec![CGEventType::FlagsChanged, CGEventType::KeyDown],
            move |_proxy, etype, event| {
                match etype {
                    CGEventType::KeyDown | CGEventType::FlagsChanged => {
                        let keycode = event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE);
                        let _ = tx.send((matches!(etype, CGEventType::KeyDown), keycode, event.get_flags()));
                    }
                    // macOS hat den Tap pausiert → wieder einschalten.
                    _ => unsafe {
                        let port = TAP_PORT.load(Ordering::SeqCst);
                        if port != 0 {
                            CGEventTapEnable(port as *mut c_void, true);
                        }
                    },
                }
                None // Events unverändert durchreichen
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
