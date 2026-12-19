use alacritty_terminal::term::TermMode;
use iced::keyboard::{key::Named, Key, Location, Modifiers};

pub fn is_paste(key: &Key, mods: Modifiers) -> bool {
    match key.as_ref() {
        Key::Named(Named::Insert) => mods == Modifiers::SHIFT,
        Key::Character(c) => {
            c.eq_ignore_ascii_case("v")
                && mods.command()
                && !mods.alt()
                && (cfg!(target_os = "macos") || mods.shift())
        }
        _ => false,
    }
}

pub fn encode(
    key: &Key,
    location: Location,
    mods: Modifiers,
    text: Option<&str>,
    mode: TermMode,
) -> Option<String> {
    let control = mods.control();
    let alt = mods.alt();
    let shift = mods.shift();
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(control);
    let enhanced = mode.contains(TermMode::DISAMBIGUATE_ESC_CODES);
    let cursor = |c: char, app: bool| {
        if modifier > 1 {
            format!("\x1b[1;{modifier}{c}")
        } else if app && !enhanced {
            format!("\x1bO{c}")
        } else {
            format!("\x1b[{c}")
        }
    };
    let tilde = |n: u8| {
        if modifier > 1 {
            format!("\x1b[{n};{modifier}~")
        } else {
            format!("\x1b[{n}~")
        }
    };
    let prefix = if alt { "\x1b" } else { "" };
    if mods.logo() {
        return None;
    }
    if enhanced {
        use Named::*;
        let code = match key.as_ref() {
            Key::Named(Escape) => Some(27),
            Key::Named(Enter) if location == Location::Numpad => Some(57414),
            Key::Named(Enter) if modifier > 1 => Some(13),
            Key::Named(Tab) if modifier > 1 => Some(9),
            Key::Named(Backspace) if modifier > 1 => Some(127),
            Key::Named(Space) if control || alt => Some(32),
            Key::Named(F3) => return Some(tilde(13)),
            Key::Named(n) if location == Location::Numpad => match n {
                ArrowLeft => Some(57417),
                ArrowRight => Some(57418),
                ArrowUp => Some(57419),
                ArrowDown => Some(57420),
                PageUp => Some(57421),
                PageDown => Some(57422),
                Home => Some(57423),
                End => Some(57424),
                Insert => Some(57425),
                Delete => Some(57426),
                _ => None,
            },
            Key::Character(s) if control || alt => {
                // Keep text produced by AltGr and macOS Option layouts intact.
                if let Some(raw) = text.filter(|t| {
                    !t.is_empty()
                        && *t != s
                        && (control && alt || cfg!(target_os = "macos") && alt)
                        && !t.chars().any(char::is_control)
                }) {
                    return Some(raw.into());
                }
                s.chars()
                    .next()
                    .filter(|_| s.chars().count() == 1)
                    .map(|c| u32::from(c.to_ascii_lowercase()))
            }
            _ => None,
        };
        if let Some(code) = code {
            return Some(if modifier == 1 {
                format!("\x1b[{code}u")
            } else {
                format!("\x1b[{code};{modifier}u")
            });
        }
    }
    let result = match key.as_ref() {
        Key::Named(n) => {
            use Named::*;
            let app = mode.contains(TermMode::APP_CURSOR);
            match n {
                Enter => format!("{prefix}{}", if shift { '\n' } else { '\r' }),
                Backspace => format!("{prefix}{}", if control { '\x08' } else { '\x7f' }),
                Escape => "\x1b".into(),
                Tab => if shift { "\x1b[Z" } else { "\t" }.into(),
                Space => format!("{prefix}{}", if control { '\0' } else { ' ' }),
                ArrowUp => cursor('A', app),
                ArrowDown => cursor('B', app),
                ArrowLeft => cursor('D', app),
                ArrowRight => cursor('C', app),
                Home => cursor('H', app),
                End => cursor('F', app),
                Insert => tilde(2),
                Delete => tilde(3),
                PageUp => tilde(5),
                PageDown => tilde(6),
                F1 => cursor('P', true),
                F2 => cursor('Q', true),
                F3 => cursor('R', true),
                F4 => cursor('S', true),
                F5 => tilde(15),
                F6 => tilde(17),
                F7 => tilde(18),
                F8 => tilde(19),
                F9 => tilde(20),
                F10 => tilde(21),
                F11 => tilde(23),
                F12 => tilde(24),
                _ => return None,
            }
        }
        Key::Character(s) if control && !alt && s.len() == 1 => {
            let b = s.as_bytes()[0].to_ascii_uppercase();
            let code = match b {
                b'@'..=b'_' => b & 31,
                b'2' => 0,
                b'3'..=b'7' => b - 24,
                b'8' => 127,
                b'/' => 31,
                _ => return None,
            };
            char::from(code).to_string()
        }
        Key::Character(s) => {
            let raw = text.filter(|v| !v.is_empty()).unwrap_or(s);
            if alt && !control && !(cfg!(target_os = "macos") && raw != s) {
                format!("\x1b{raw}")
            } else {
                raw.to_owned()
            }
        }
        _ => text?.to_owned(),
    };
    Some(result)
}
#[test]
fn key_modes() {
    let key = Key::Named(Named::ArrowUp);
    assert_eq!(
        encode(
            &key,
            Location::Standard,
            Modifiers::NONE,
            None,
            TermMode::APP_CURSOR
        )
        .unwrap(),
        "\x1bOA"
    );
    assert_eq!(
        encode(
            &key,
            Location::Standard,
            Modifiers::CTRL,
            None,
            TermMode::NONE
        )
        .unwrap(),
        "\x1b[1;5A"
    );
    assert_eq!(
        encode(
            &Key::Character("c".into()),
            Location::Standard,
            Modifiers::CTRL,
            None,
            TermMode::NONE
        )
        .unwrap(),
        "\x03"
    );
}

#[test]
fn paste_shortcuts_preserve_shell_control_keys_and_altgr() {
    let v = Key::Character("v".into());
    assert!(is_paste(&Key::Named(Named::Insert), Modifiers::SHIFT));
    assert!(is_paste(&v, Modifiers::COMMAND | Modifiers::SHIFT));
    assert_eq!(is_paste(&v, Modifiers::COMMAND), cfg!(target_os = "macos"));
    assert!(!is_paste(&v, Modifiers::CTRL));
    assert!(!is_paste(
        &v,
        Modifiers::COMMAND | Modifiers::SHIFT | Modifiers::ALT
    ));
}

#[test]
fn negotiated_shortcuts_and_legacy_shell_bytes() {
    use Named::*;
    let enhanced = TermMode::DISAMBIGUATE_ESC_CODES;
    let ctrl = Modifiers::CTRL;
    let shift = Modifiers::SHIFT;
    let plain = Modifiers::NONE;
    for (key, mods, old, new) in [
        (Key::Named(Enter), plain, "\r", "\r"),
        (Key::Named(Enter), shift, "\n", "\x1b[13;2u"),
        (Key::Named(Enter), ctrl, "\r", "\x1b[13;5u"),
        (Key::Named(Tab), plain, "\t", "\t"),
        (Key::Named(Tab), shift, "\x1b[Z", "\x1b[9;2u"),
        (Key::Named(Backspace), plain, "\x7f", "\x7f"),
        (Key::Named(Backspace), ctrl, "\x08", "\x1b[127;5u"),
        (Key::Named(Escape), plain, "\x1b", "\x1b[27u"),
        (Key::Named(F3), plain, "\x1bOR", "\x1b[13~"),
        (Key::Character("i".into()), ctrl, "\t", "\x1b[105;5u"),
        (Key::Character("m".into()), ctrl, "\r", "\x1b[109;5u"),
        (Key::Character("c".into()), ctrl, "\x03", "\x1b[99;5u"),
        (
            Key::Character("r".into()),
            ctrl | shift,
            "\x12",
            "\x1b[114;6u",
        ),
        (
            Key::Character("x".into()),
            Modifiers::ALT,
            "\x1bx",
            "\x1b[120;3u",
        ),
    ] {
        for (mode, expected) in [(TermMode::NONE, old), (enhanced, new)] {
            assert_eq!(
                encode(&key, Location::Standard, mods, None, mode).as_deref(),
                Some(expected),
                "{key:?} {mods:?} {mode:?}"
            );
        }
    }
    assert_eq!(
        encode(&Key::Named(Enter), Location::Numpad, plain, None, enhanced).as_deref(),
        Some("\x1b[57414u")
    );
    for (s, mods, text) in [
        ("q", ctrl | Modifiers::ALT, "@"),
        ("a", shift, "A"),
        ("中", plain, "中"),
    ] {
        assert_eq!(
            encode(
                &Key::Character(s.into()),
                Location::Standard,
                mods,
                Some(text),
                enhanced
            )
            .as_deref(),
            Some(text)
        );
    }
}
