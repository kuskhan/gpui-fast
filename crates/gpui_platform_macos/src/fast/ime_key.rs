//! Which printable keys go to the IME before keybinding matching.
//!
//! With a CJK input source active, upstream hands plain printable keys to the
//! IME first so multi-stroke bindings like `jj` do not steal composition.
//! gpui-fast also keeps Option (alt) keys out of that path, so Option and
//! Shift+Option keybindings resolve before AppKit text input (gpui-fast #276).

use gpui::Keystroke;

/// Whether `keystroke` may go to the IME before key dispatch, on top of
/// upstream's printable-key check.
pub(crate) fn ime_sees_key_first(keystroke: &Keystroke) -> bool {
    !keystroke.modifiers.alt
}

/// Whether `keystroke` is a printable Option chord that an exact binding may
/// take while a composition is active (Lotion patch 0108).
pub(crate) fn printable_option_shortcut(keystroke: &Keystroke) -> bool {
    let modifiers = keystroke.modifiers;
    modifiers.alt && !modifiers.control && !modifiers.function && !modifiers.platform
        && keystroke.key_char.as_ref().is_some_and(|text| !text.is_empty() && text.chars().all(|c| !c.is_control()))
}

#[cfg(test)]
mod tests {
    use super::{ime_sees_key_first, printable_option_shortcut};
    use gpui::{Keystroke, Modifiers};

    fn key(modifiers: Modifiers, key: &str, key_char: &str) -> Keystroke {
        Keystroke {
            modifiers,
            key: key.into(),
            key_char: Some(key_char.into()),
        }
    }

    #[test]
    fn option_shortcuts_skip_the_ime() {
        assert!(ime_sees_key_first(&key(Modifiers::none(), "a", "a")));
        assert!(ime_sees_key_first(&key(Modifiers::shift(), "a", "A")));
        assert!(!ime_sees_key_first(&key(Modifiers::alt(), "g", "\u{a9}")));
        let shift_option = Modifiers {
            shift: true,
            alt: true,
            ..Modifiers::none()
        };
        assert!(!ime_sees_key_first(&key(shift_option, "o", "\u{d8}")));
    }

    #[test]
    fn printable_option_chords_are_composing_shortcuts() {
        assert!(!printable_option_shortcut(&key(Modifiers::none(), "a", "a")));
        let mut option = key(Modifiers::alt(), "2", "\u{2122}");
        assert!(printable_option_shortcut(&option));
        option.modifiers.control = true;
        assert!(!printable_option_shortcut(&option));
        let arrow = Keystroke { modifiers: Modifiers::alt(), key: "left".into(), key_char: None };
        assert!(!printable_option_shortcut(&arrow));
    }
}
