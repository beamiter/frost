//! Physical key reporting shared by Frost's terminal and Vim9 workbench.
use crate::terminal::TerminalState;
use iced::keyboard::{
    self,
    key::{Code, Named, NativeCode, Physical},
    Key,
};
use iced_winit::futures::event::KeyboardMetadata;
use jterm_engine::input::{
    encode_kitty_text_press, kitty_extended_function_report, kitty_keypad_report,
    kitty_modifier_report, kitty_named_report_with_locks, kitty_system_report,
    kitty_text_release_report, kitty_text_report_with_locks, KeyboardLocks, KittyEventType,
    KittyKeyReport, KittyModifierKey, KittySystemKey, KittyTextKey, Modifiers, KITTY_DISAMBIGUATE,
    KITTY_REPORT_ALL_KEYS, KITTY_REPORT_ALTERNATE_KEYS, KITTY_REPORT_ASSOCIATED_TEXT,
    KITTY_REPORT_EVENT_TYPES,
};
use smallvec::SmallVec;

#[derive(Clone, Default)]
pub(crate) struct Reports {
    generation: Option<u64>,
    held: SmallVec<[(Physical, KittyKeyReport); 8]>,
}

pub(crate) struct Press<'a> {
    pub key: &'a Key,
    pub modified_key: &'a Key,
    pub physical: Physical,
    pub location: keyboard::Location,
    pub modifiers: keyboard::Modifiers,
    pub text: Option<&'a str>,
    pub repeat: bool,
}

pub(crate) struct Prepared {
    pub bytes: Vec<u8>,
    hold: Option<(Physical, KittyKeyReport)>,
}

impl Reports {
    pub fn clear(&mut self) {
        self.generation = None;
        self.held.clear();
    }

    fn sync(&mut self, generation: u64) {
        if self.generation != Some(generation) {
            self.held.clear();
            self.generation = Some(generation);
        }
    }

    pub fn discard(&mut self, physical: Physical) {
        self.take(physical);
    }

    pub(super) fn take(&mut self, physical: Physical) -> Option<KittyKeyReport> {
        let index = self.held.iter().position(|(key, _)| *key == physical)?;
        Some(self.held.swap_remove(index).1)
    }

    /// Keep only presses already sent before a failed paste. Never resurrect
    /// an event discarded by a host shortcut or a protocol generation change.
    pub(super) fn rollback_paste(&mut self, before: &Self, generation: u64) -> bool {
        if before.generation != Some(generation) || self.generation != before.generation {
            self.clear();
            return false;
        }
        self.held.retain(|entry| before.held.contains(entry));
        true
    }

    pub fn prepare(
        &mut self,
        terminal: &TerminalState,
        press: Press<'_>,
        metadata: Option<KeyboardMetadata>,
    ) -> Option<Prepared> {
        // A dead key can still have a printable unmodified key. Do not let
        // the legacy fallback insert it ahead of the eventual compose text.
        if press.text.is_none() && metadata.is_some_and(|m| m.composed) {
            return None;
        }
        if let Some(report) = metadata.and_then(|metadata| self.press(terminal, &press, metadata)) {
            return Some(report);
        }
        let bytes = super::encode_key_input(
            press.key,
            press.modifiers,
            press.text,
            terminal.is_application_cursor_keys(),
            super::KeyboardEnhancements::from_terminal(terminal),
            super::keypad_position(
                press.key,
                press.location,
                Some(press.physical),
                metadata.and_then(KeyboardMetadata::keypad_num_lock),
            ),
        )?;
        Some(Prepared { bytes, hold: None })
    }

    fn press(
        &mut self,
        terminal: &TerminalState,
        press: &Press<'_>,
        metadata: KeyboardMetadata,
    ) -> Option<Prepared> {
        let (flags, generation) = terminal.keyboard_report_state();
        if flags
            & (u16::from(KITTY_DISAMBIGUATE)
                | KITTY_REPORT_ALL_KEYS
                | KITTY_REPORT_EVENT_TYPES
                | KITTY_REPORT_ALTERNATE_KEYS)
            == 0
        {
            self.clear();
            return None;
        }
        self.sync(generation);
        let modifiers = wire_modifiers(metadata.modifiers);
        let locks = wire_locks(metadata);
        // A raw native scancode also pairs nonstandard keyboard transitions.
        // Never put events with no physical identity in a shared held slot.
        let track = flags & KITTY_REPORT_EVENT_TYPES != 0
            && press.physical != Physical::Unidentified(NativeCode::Unidentified);
        let plain = !modifiers.ctrl && !modifiers.alt && !modifiers.super_key;
        let text = if plain
            && flags & KITTY_REPORT_ALL_KEYS != 0
            && (flags & KITTY_REPORT_ASSOCIATED_TEXT != 0 || matches!(press.key, Key::Unidentified))
        {
            press.text.and_then(super::kitty_committed_text)
        } else {
            None
        };
        let mut direct_text = None;
        let report = match select_report(press, modifiers, locks, flags) {
            Some(report) => report,
            None if matches!(press.key, Key::Unidentified) => {
                let bytes =
                    encode_kitty_text_press(None, modifiers, locks, flags, text.as_deref())?;
                return Some(Prepared { bytes, hold: None });
            }
            None if track && plain && !metadata.composed && flags & KITTY_REPORT_ALL_KEYS == 0 => {
                // Plain printable presses and repeats stay text. Retain the
                // identity for release only for a matching direct commit.
                // A dead key can change both modified_key and text.
                let ch = printable(press.modified_key)?;
                let key = text_key(press, modifiers)?;
                if !modifiers.shift && !locks.caps_lock && key.base != ch {
                    return None;
                }
                let committed = press
                    .text
                    .filter(|s| s.len() == ch.len_utf8() && s.starts_with(ch))?;
                direct_text = Some(committed);
                kitty_text_release_report(key, flags)?
            }
            None => return None,
        };

        let (report, phase) = if track && press.repeat {
            let Some((_, initial)) = self.held.iter().find(|(key, _)| *key == press.physical)
            else {
                // A host shortcut or a previous owner took the original press.
                return Some(Prepared {
                    bytes: Vec::new(),
                    hold: None,
                });
            };
            (
                initial.with_repeat_alternate(report),
                KittyEventType::Repeat,
            )
        } else {
            (report, KittyEventType::Press)
        };
        let bytes = match direct_text {
            Some(committed) => committed.as_bytes().to_vec(),
            None => report.encode(phase, modifiers, locks, flags, text.as_deref())?,
        };
        Some(Prepared {
            bytes,
            hold: (track && phase == KittyEventType::Press).then_some((press.physical, report)),
        })
    }

    pub fn admit(&mut self, prepared: Prepared, accepted: bool) {
        if let Some((physical, report)) = prepared.hold {
            self.discard(physical);
            if accepted {
                self.held.push((physical, report));
            }
        }
    }

    pub fn release(
        &mut self,
        terminal: &TerminalState,
        physical: Physical,
        metadata: KeyboardMetadata,
    ) -> Option<Vec<u8>> {
        if self.held.is_empty() {
            return None;
        }
        let (flags, generation) = terminal.keyboard_report_state();
        self.sync(generation);
        let report = self.take(physical)?;
        report.encode(
            KittyEventType::Release,
            wire_modifiers(metadata.modifiers),
            wire_locks(metadata),
            flags,
            None,
        )
    }
}

fn wire_modifiers(modifiers: keyboard::Modifiers) -> Modifiers {
    Modifiers {
        shift: modifiers.shift(),
        alt: modifiers.alt(),
        ctrl: modifiers.control(),
        super_key: modifiers.logo(),
    }
}

fn wire_locks(metadata: KeyboardMetadata) -> KeyboardLocks {
    KeyboardLocks {
        caps_lock: metadata.caps_lock.unwrap_or(false),
        num_lock: metadata.num_lock.unwrap_or(false),
    }
}

fn select_report(
    press: &Press<'_>,
    modifiers: Modifiers,
    locks: KeyboardLocks,
    flags: u16,
) -> Option<KittyKeyReport> {
    if let Some((position, _)) = super::keypad_position(
        press.modified_key,
        press.location,
        Some(press.physical),
        Some(locks.num_lock),
    ) {
        let logical = super::keypad_logical_key(press.modified_key);
        return kitty_keypad_report(position, logical, modifiers, flags)
            .or_else(|| kitty_named_report_with_locks(logical, modifiers, locks, flags));
    }

    if let Key::Named(named) = press.key {
        if let Some(modifier) = modifier_key(*named, press.physical) {
            return kitty_modifier_report(modifier, flags);
        }
        if *named != Named::Space {
            return named_report(*named, modifiers, locks, flags);
        }
    }
    kitty_text_report_with_locks(text_key(press, modifiers)?, modifiers, locks, flags)
}

fn text_key(press: &Press<'_>, modifiers: Modifiers) -> Option<KittyTextKey> {
    Some(KittyTextKey {
        base: printable(press.key)?,
        shifted: modifiers
            .shift
            .then(|| printable(press.modified_key))
            .flatten(),
        base_layout: pc101_key(press.physical),
    })
}

/// Shared by the native event path and the press-only fallback.
pub(super) fn named_report(
    named: Named,
    modifiers: Modifiers,
    locks: KeyboardLocks,
    flags: u16,
) -> Option<KittyKeyReport> {
    let number = match named {
        Named::PrintScreen => return kitty_system_report(KittySystemKey::PrintScreen, flags),
        Named::Pause => return kitty_system_report(KittySystemKey::Pause, flags),
        Named::ContextMenu => return kitty_system_report(KittySystemKey::Menu, flags),
        Named::F13 => 13,
        Named::F14 => 14,
        Named::F15 => 15,
        Named::F16 => 16,
        Named::F17 => 17,
        Named::F18 => 18,
        Named::F19 => 19,
        Named::F20 => 20,
        Named::F21 => 21,
        Named::F22 => 22,
        Named::F23 => 23,
        Named::F24 => 24,
        Named::F25 => 25,
        Named::F26 => 26,
        Named::F27 => 27,
        Named::F28 => 28,
        Named::F29 => 29,
        Named::F30 => 30,
        Named::F31 => 31,
        Named::F32 => 32,
        Named::F33 => 33,
        Named::F34 => 34,
        Named::F35 => 35,
        _ => {
            return kitty_named_report_with_locks(
                super::terminal_named_key(&named),
                modifiers,
                locks,
                flags,
            )
        }
    };
    kitty_extended_function_report(number, flags)
}

fn printable(key: &Key) -> Option<char> {
    match key {
        Key::Character(value) => {
            let mut chars = value.chars();
            let first = chars.next()?;
            (chars.next().is_none() && !first.is_control()).then_some(first)
        }
        Key::Named(Named::Space) => Some(' '),
        _ => None,
    }
}

fn modifier_key(named: Named, physical: Physical) -> Option<KittyModifierKey> {
    use KittyModifierKey as Modifier;
    Some(match (named, physical) {
        (Named::Shift, Physical::Code(Code::ShiftRight)) => Modifier::ShiftRight,
        (Named::Shift, _) => Modifier::ShiftLeft,
        (Named::Control, Physical::Code(Code::ControlRight)) => Modifier::ControlRight,
        (Named::Control, _) => Modifier::ControlLeft,
        (Named::Alt | Named::AltGraph, Physical::Code(Code::AltRight)) => Modifier::AltRight,
        (Named::Alt | Named::AltGraph, _) => Modifier::AltLeft,
        (Named::Super | Named::Meta, Physical::Code(Code::SuperRight)) => Modifier::SuperRight,
        (Named::Super | Named::Meta, _) => Modifier::SuperLeft,
        (Named::CapsLock, _) => Modifier::CapsLock,
        (Named::NumLock, _) => Modifier::NumLock,
        (Named::ScrollLock, _) => Modifier::ScrollLock,
        _ => return None,
    })
}

fn pc101_key(physical: Physical) -> Option<char> {
    let Physical::Code(code) = physical else {
        return None;
    };
    Some(match code {
        Code::KeyA => 'a',
        Code::KeyB => 'b',
        Code::KeyC => 'c',
        Code::KeyD => 'd',
        Code::KeyE => 'e',
        Code::KeyF => 'f',
        Code::KeyG => 'g',
        Code::KeyH => 'h',
        Code::KeyI => 'i',
        Code::KeyJ => 'j',
        Code::KeyK => 'k',
        Code::KeyL => 'l',
        Code::KeyM => 'm',
        Code::KeyN => 'n',
        Code::KeyO => 'o',
        Code::KeyP => 'p',
        Code::KeyQ => 'q',
        Code::KeyR => 'r',
        Code::KeyS => 's',
        Code::KeyT => 't',
        Code::KeyU => 'u',
        Code::KeyV => 'v',
        Code::KeyW => 'w',
        Code::KeyX => 'x',
        Code::KeyY => 'y',
        Code::KeyZ => 'z',
        Code::Digit0 => '0',
        Code::Digit1 => '1',
        Code::Digit2 => '2',
        Code::Digit3 => '3',
        Code::Digit4 => '4',
        Code::Digit5 => '5',
        Code::Digit6 => '6',
        Code::Digit7 => '7',
        Code::Digit8 => '8',
        Code::Digit9 => '9',
        Code::Space => ' ',
        Code::Minus => '-',
        Code::Equal => '=',
        Code::BracketLeft => '[',
        Code::BracketRight => ']',
        Code::Backslash => '\\',
        Code::Semicolon => ';',
        Code::Quote => '\'',
        Code::Backquote => '`',
        Code::Comma => ',',
        Code::Period => '.',
        Code::Slash => '/',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata(modifiers: keyboard::Modifiers) -> KeyboardMetadata {
        KeyboardMetadata {
            modifiers,
            caps_lock: None,
            num_lock: None,
            composed: false,
            keypad_press: false,
        }
    }

    fn press(key: &Key, physical: Physical, modifiers: keyboard::Modifiers) -> Press<'_> {
        Press {
            key,
            modified_key: key,
            physical,
            location: keyboard::Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        }
    }

    #[test]
    fn kitty_native_extended_and_system_keys_pair_events_with_current_modifiers() {
        let mut terminal = TerminalState::new(80, 24);
        terminal.process_input(b"\x1b[=3u");
        let mut reports = Reports::default();
        let functions = [
            Named::F13,
            Named::F14,
            Named::F15,
            Named::F16,
            Named::F17,
            Named::F18,
            Named::F19,
            Named::F20,
            Named::F21,
            Named::F22,
            Named::F23,
            Named::F24,
            Named::F25,
            Named::F26,
            Named::F27,
            Named::F28,
            Named::F29,
            Named::F30,
            Named::F31,
            Named::F32,
            Named::F33,
            Named::F34,
            Named::F35,
        ];
        let systems = [
            (Named::PrintScreen, 57361),
            (Named::Pause, 57362),
            (Named::ContextMenu, 57363),
        ];
        let plain = metadata(keyboard::Modifiers::NONE);
        let ctrl = metadata(keyboard::Modifiers::CTRL);
        for (named, code) in functions.into_iter().zip(57376..=57398).chain(systems) {
            let key = Key::Named(named);
            let physical = Physical::Unidentified(NativeCode::Xkb(199));
            let down = reports
                .prepare(
                    &terminal,
                    press(&key, physical, plain.modifiers),
                    Some(plain),
                )
                .unwrap();
            assert_eq!(down.bytes, format!("\x1b[{code}u").as_bytes(), "{named:?}");
            reports.admit(down, true);
            let repeat = Press {
                repeat: true,
                ..press(&key, physical, ctrl.modifiers)
            };
            let repeated = reports
                .prepare(
                    &terminal,
                    repeat,
                    Some(KeyboardMetadata {
                        num_lock: Some(true),
                        ..ctrl
                    }),
                )
                .unwrap();
            assert_eq!(repeated.bytes, format!("\x1b[{code};133:2u").as_bytes());
            assert!(reports
                .release(
                    &terminal,
                    Physical::Unidentified(NativeCode::Xkb(200)),
                    plain
                )
                .is_none());
            let released = reports
                .release(
                    &terminal,
                    physical,
                    KeyboardMetadata {
                        caps_lock: Some(true),
                        ..ctrl
                    },
                )
                .unwrap();
            assert_eq!(released, format!("\x1b[{code};69:3u").as_bytes());
        }
    }

    #[test]
    fn kitty_alternate_only_and_press_only_paths_still_require_negotiation() {
        let mut terminal = TerminalState::new(80, 24);
        let mut reports = Reports::default();
        let ctrl = metadata(keyboard::Modifiers::CTRL);
        for (named, code, expected) in [
            (
                Named::ContextMenu,
                Code::ContextMenu,
                b"\x1b[29;5~".as_slice(),
            ),
            (Named::PrintScreen, Code::PrintScreen, b"\x1b[57361;5u"),
            (Named::Pause, Code::Pause, b"\x1b[57362;5u"),
            (Named::F13, Code::F13, b"\x1b[57376;5u"),
            (Named::F35, Code::F35, b"\x1b[57398;5u"),
        ] {
            let key = Key::Named(named);
            let physical = Physical::Code(code);
            for native in [Some(ctrl), None] {
                for flags in [0, 16, 4] {
                    terminal.process_input(format!("\x1b[={flags}u").as_bytes());
                    let result =
                        reports.prepare(&terminal, press(&key, physical, ctrl.modifiers), native);
                    assert_eq!(
                        result.map(|r| r.bytes),
                        (flags == 4).then(|| expected.to_vec()),
                        "{named:?}"
                    );
                }
            }
        }
        let locked = KeyboardMetadata {
            caps_lock: Some(true),
            ..ctrl
        };
        for (key, code, expected) in [
            (Key::Named(Named::F3), Code::F3, b"\x1b[13;69~".as_slice()),
            (Key::Character("a".into()), Code::KeyA, b"\x1b[97;69u"),
        ] {
            let down = reports
                .prepare(
                    &terminal,
                    press(&key, Physical::Code(code), ctrl.modifiers),
                    Some(locked),
                )
                .unwrap();
            assert_eq!(down.bytes, expected);
        }
    }

    #[test]
    fn composing_apostrophe_does_not_send_the_unmodified_key() {
        let mut terminal = TerminalState::new(80, 24);
        let mut reports = Reports::default();
        let plain = metadata(keyboard::Modifiers::NONE);
        let composing = KeyboardMetadata {
            composed: true,
            ..plain
        };
        let key = Key::Character("'".into());
        let physical = Physical::Code(Code::Quote);
        for flags in [0, 3, 31] {
            terminal.process_input(format!("\x1b[={flags}u").as_bytes());
            let dead = Press {
                modified_key: &Key::Unidentified,
                ..press(&key, physical, plain.modifiers)
            };
            assert!(reports.prepare(&terminal, dead, Some(composing)).is_none());
            assert!(reports.release(&terminal, physical, plain).is_none());
        }
        terminal.process_input(b"\x1b[=0u");
        let direct = press(&key, physical, plain.modifiers);
        assert_eq!(
            reports
                .prepare(&terminal, direct, Some(plain))
                .unwrap()
                .bytes,
            b"'"
        );
    }

    #[test]
    fn kitty_direct_text_stays_text_and_only_its_admitted_key_releases() {
        let mut terminal = TerminalState::new(80, 24);
        terminal.process_input(b"\x1b[=6u");
        let mut reports = Reports::default();
        let shift = metadata(keyboard::Modifiers::SHIFT);
        let key = Key::Character("a".into());
        let upper = Key::Character("A".into());
        let physical = Physical::Code(Code::KeyA);
        let direct = |text, repeat| Press {
            modified_key: &upper,
            text: Some(text),
            repeat,
            ..press(&key, physical, shift.modifiers)
        };
        for (text, accepted) in [("A", false), ("A\u{301}", true), ("Á", true)] {
            let down = reports
                .prepare(&terminal, direct(text, false), Some(shift))
                .unwrap();
            assert_eq!(down.bytes, text.as_bytes());
            reports.admit(down, accepted);
            assert!(reports.release(&terminal, physical, shift).is_none());
        }
        let plain = metadata(keyboard::Modifiers::NONE);
        let composed = Key::Character("á".into());
        let event = Press {
            modified_key: &composed,
            text: Some("á"),
            ..press(&key, physical, plain.modifiers)
        };
        let down = reports.prepare(&terminal, event, Some(plain)).unwrap();
        assert_eq!(down.bytes, "á".as_bytes());
        reports.admit(down, true);
        assert!(reports.release(&terminal, physical, plain).is_none());
        // XKB can deliver the same composed scalar as modified_key and text.
        let accented = Key::Character("Á".into());
        for state in [
            shift,
            KeyboardMetadata {
                caps_lock: Some(true),
                ..plain
            },
        ] {
            let event = Press {
                modified_key: &accented,
                text: Some("Á"),
                ..press(&key, physical, state.modifiers)
            };
            let composed = KeyboardMetadata {
                composed: true,
                ..state
            };
            let down = reports.prepare(&terminal, event, Some(composed)).unwrap();
            assert_eq!(down.bytes, "Á".as_bytes());
            reports.admit(down, true);
            assert!(reports.release(&terminal, physical, state).is_none());
        }
        for repeat in [false, true] {
            let down = reports
                .prepare(&terminal, direct("A", repeat), Some(shift))
                .unwrap();
            assert_eq!(down.bytes, b"A");
            reports.admit(down, true);
        }
        assert_eq!(
            reports.release(&terminal, physical, shift).unwrap(),
            b"\x1b[97:65;2:3u"
        );
        assert!(reports.release(&terminal, physical, shift).is_none());
    }

    #[test]
    fn kitty_release_and_repeat_require_an_admitted_press_in_the_current_generation() {
        let mut terminal = TerminalState::new(80, 24);
        terminal.process_input(b"\x1b[=26u");
        let key = Key::Character("a".into());
        let physical = Physical::Code(Code::KeyA);
        let modifiers = keyboard::Modifiers::empty();
        let metadata = KeyboardMetadata {
            modifiers,
            caps_lock: Some(false),
            num_lock: Some(false),
            composed: false,
            keypad_press: false,
        };
        let press = |repeat| Press {
            key: &key,
            modified_key: &key,
            physical,
            location: keyboard::Location::Standard,
            modifiers,
            text: Some("a"),
            repeat,
        };
        let mut reports = Reports::default();
        assert!(reports.release(&terminal, physical, metadata).is_none());
        let rejected = reports
            .prepare(&terminal, press(false), Some(metadata))
            .unwrap();
        assert_eq!(rejected.bytes, b"\x1b[97;;97u");
        reports.admit(rejected, false);
        assert!(reports
            .prepare(&terminal, press(true), Some(metadata))
            .unwrap()
            .bytes
            .is_empty());

        let admitted = reports
            .prepare(&terminal, press(false), Some(metadata))
            .unwrap();
        reports.admit(admitted, true);
        assert_eq!(
            reports
                .prepare(&terminal, press(true), Some(metadata))
                .unwrap()
                .bytes,
            b"\x1b[97;1:2;97u",
        );
        assert_eq!(
            reports.release(&terminal, physical, metadata).unwrap(),
            b"\x1b[97;1:3u",
        );
        assert!(reports.release(&terminal, physical, metadata).is_none());

        let admitted = reports
            .prepare(&terminal, press(false), Some(metadata))
            .unwrap();
        reports.admit(admitted, true);
        terminal.process_input(b"\x1b[=0u\x1b[=26u");
        assert!(reports.release(&terminal, physical, metadata).is_none());
    }

    #[test]
    fn kitty_clean_associated_text_reuses_its_utf8_buffer() {
        use std::borrow::Cow;
        let text = "éф你";
        assert!(
            matches!(super::super::kitty_committed_text(text), Some(Cow::Borrowed(value))
            if std::ptr::eq(value.as_ptr(), text.as_ptr()))
        );
        assert_eq!(
            super::super::kitty_committed_text("é\n\u{202e}你").as_deref(),
            Some("é你"),
        );
    }
}
