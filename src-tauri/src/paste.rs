//! Text an der Cursorposition einfügen: Zwischenablage setzen, ⌘V senden,
//! vorherige Zwischenablage wiederherstellen.

use core_foundation::base::TCFType;
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::string::{CFString, CFStringRef};
use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use std::time::Duration;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
}

/// Prüft die Bedienungshilfen-Freigabe; mit `prompt` zeigt macOS den Dialog.
pub fn accessibility_granted(prompt: bool) -> bool {
    unsafe {
        let key = CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt);
        let value = if prompt { CFBoolean::true_value() } else { CFBoolean::false_value() };
        let opts = CFDictionary::from_CFType_pairs(&[(key.as_CFType(), value.as_CFType())]);
        AXIsProcessTrustedWithOptions(opts.as_concrete_TypeRef())
    }
}

fn press_cmd_v() -> Result<(), ()> {
    const KEY_V: u16 = 9;
    for down in [true, false] {
        let src = CGEventSource::new(CGEventSourceStateID::CombinedSessionState)?;
        let ev = CGEvent::new_keyboard_event(src, KEY_V, down)?;
        ev.set_flags(CGEventFlags::CGEventFlagCommand);
        ev.post(CGEventTapLocation::HID);
        std::thread::sleep(Duration::from_millis(12));
    }
    Ok(())
}

/// Gibt `true` zurück, wenn eingefügt wurde. Ohne Bedienungshilfen-Freigabe
/// bleibt der Text in der Zwischenablage (manuell mit ⌘V einfügbar).
pub fn insert(text: &str) -> Result<bool, String> {
    let mut clip = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    let previous = clip.get_text().ok();
    clip.set_text(text).map_err(|e| e.to_string())?;

    if !accessibility_granted(false) {
        return Ok(false);
    }
    std::thread::sleep(Duration::from_millis(40));
    press_cmd_v().map_err(|_| "Tastendruck konnte nicht gesendet werden".to_string())?;

    if let Some(prev) = previous {
        std::thread::sleep(Duration::from_millis(350));
        let _ = clip.set_text(prev);
    }
    Ok(true)
}
