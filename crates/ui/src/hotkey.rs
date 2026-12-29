//! Global shortcut, S2.
//!
//! On Linux the shortcut belongs to the desktop: a GNOME custom keybinding runs
//! `eco toggle-dictado` and Eco never sees the key. Windows has no such place,
//! so Eco registers the combination itself with `RegisterHotKey` — see
//! [`windows`] — and «Ajustes» offers the same combinations as presets.
//!
//! Everything here is pure and compiled on every platform, so the Linux CI
//! tests it: parsing, the canonical value stored in `settings.json`, the Spanish
//! label and the fallback to the default when the stored value is unreadable.

#[cfg(windows)]
pub mod windows;

/// The combination Eco registers when the user never chose another one (S2).
///
/// The value comes from [`eco_core::DEFAULT_HOTKEY`] so the `settings.json`
/// default and the registered combination can never drift apart.
pub const DEFAULT_SHORTCUT: &str = eco_core::DEFAULT_HOTKEY;

/// One of the combinations «Ajustes» offers (S2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preset {
    /// Canonical value, the one `settings.json` stores.
    pub value: &'static str,
    /// Spanish name shown in «Ajustes», e.g. «Ctrl+Alt+Espacio».
    pub label: &'static str,
}

/// The combinations «Ajustes» offers, the default first.
///
/// Presets and not key capture: the row reuses the segmented control the other
/// settings already use, so nothing has to swallow keys from the window.
pub const PRESETS: [Preset; 4] = [
    Preset {
        value: "ctrl+alt+space",
        label: "Ctrl+Alt+Espacio",
    },
    Preset {
        value: "ctrl+shift+space",
        label: "Ctrl+Shift+Espacio",
    },
    Preset {
        value: "ctrl+alt+d",
        label: "Ctrl+Alt+D",
    },
    Preset {
        value: "super+alt+space",
        label: "Win+Alt+Espacio",
    },
];

/// Modifier keys of a shortcut.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers(u8);

impl Modifiers {
    pub const CONTROL: Self = Self(1 << 0);
    pub const ALT: Self = Self(1 << 1);
    pub const SHIFT: Self = Self(1 << 2);
    /// The Windows key (`super`/`meta` in the stored value).
    pub const WIN: Self = Self(1 << 3);

    const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// The non-modifier key of a shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Space,
    Tab,
    Enter,
    Escape,
    /// Lowercase `a`–`z`.
    Letter(char),
    Digit(u8),
    /// F1–F12.
    Function(u8),
}

/// A global shortcut: modifiers plus one key (S2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shortcut {
    modifiers: Modifiers,
    key: Key,
}

impl Shortcut {
    /// Reads a stored value such as `"ctrl+alt+space"` or `"Win+Alt+Space"`.
    ///
    /// Modifiers may come in any order, but only before the key, which is what
    /// `global-hotkey` accepts too. `None` means the value cannot be registered,
    /// so the caller must use [`default_shortcut`] instead of failing.
    pub fn parse(text: &str) -> Option<Self> {
        let mut modifiers = Modifiers::default();
        let mut key = None;
        for token in text.split('+') {
            let token = token.trim().to_lowercase();
            if token.is_empty() {
                return None;
            }
            if key.is_some() {
                // A modifier after the key: `global-hotkey` refuses it.
                return None;
            }
            if let Some(modifier) = modifier_of(&token) {
                modifiers.insert(modifier);
                continue;
            }
            key = Some(key_of(&token)?);
        }
        let key = key?;
        // A bare key would be a global shortcut for normal typing.
        if modifiers.is_empty() {
            return None;
        }
        Some(Self { modifiers, key })
    }

    /// Canonical form, the one `settings.json` stores and `global-hotkey` reads.
    pub fn value(&self) -> String {
        self.assemble(
            [
                (Modifiers::CONTROL, "ctrl"),
                (Modifiers::WIN, "super"),
                (Modifiers::ALT, "alt"),
                (Modifiers::SHIFT, "shift"),
            ],
            self.key_value(),
        )
    }

    /// Spanish form shown in the window, e.g. «Ctrl+Alt+Espacio».
    pub fn label(&self) -> String {
        self.assemble(
            [
                (Modifiers::CONTROL, "Ctrl"),
                (Modifiers::WIN, "Win"),
                (Modifiers::ALT, "Alt"),
                (Modifiers::SHIFT, "Shift"),
            ],
            self.key_label(),
        )
    }

    fn assemble(&self, modifiers: [(Modifiers, &'static str); 4], key: String) -> String {
        let mut parts: Vec<String> = modifiers
            .into_iter()
            .filter(|(modifier, _)| self.modifiers.contains(*modifier))
            .map(|(_, name)| name.to_string())
            .collect();
        parts.push(key);
        parts.join("+")
    }

    fn key_value(&self) -> String {
        match self.key {
            Key::Space => "space".into(),
            Key::Tab => "tab".into(),
            Key::Enter => "enter".into(),
            Key::Escape => "escape".into(),
            Key::Letter(letter) => letter.to_ascii_lowercase().to_string(),
            Key::Digit(digit) => digit.to_string(),
            Key::Function(number) => format!("f{number}"),
        }
    }

    fn key_label(&self) -> String {
        match self.key {
            Key::Space => "Espacio".into(),
            Key::Tab => "Tab".into(),
            Key::Enter => "Enter".into(),
            Key::Escape => "Esc".into(),
            Key::Letter(letter) => letter.to_ascii_uppercase().to_string(),
            Key::Digit(digit) => digit.to_string(),
            Key::Function(number) => format!("F{number}"),
        }
    }
}

/// The default combination (S2), built without parsing so it cannot fail.
const DEFAULT: Shortcut = Shortcut {
    modifiers: Modifiers::CONTROL.union(Modifiers::ALT),
    key: Key::Space,
};

/// «Ctrl+Alt+Espacio», the combination Eco uses until the user chooses another.
pub fn default_shortcut() -> Shortcut {
    DEFAULT
}

/// A stored value resolved to something registerable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub shortcut: Shortcut,
    /// Spanish notice to show when the stored value was unreadable, `None`
    /// otherwise.
    pub notice: Option<String>,
}

/// Resolves the value read from the settings, falling back to the default when
/// it cannot be registered instead of leaving Eco without a shortcut (S2).
pub fn resolve(stored: &str) -> Resolved {
    match Shortcut::parse(stored) {
        Some(shortcut) => Resolved {
            shortcut,
            notice: None,
        },
        None => Resolved {
            shortcut: DEFAULT,
            notice: Some(invalid_notice(stored)),
        },
    }
}

impl Resolved {
    /// The outcome when this combination ends up registered.
    pub fn working(self) -> Outcome {
        Outcome {
            notice: self.notice,
            restore: None,
        }
    }
}

/// What the window must do after the settings changed (S2).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// Spanish line «Ajustes» shows; `None` when everything worked.
    pub notice: Option<String>,
    /// Combination to write back so `settings.json` keeps matching the shortcut
    /// that really works; `None` when the stored value is already the right one.
    pub restore: Option<String>,
}

impl Outcome {
    /// The stored combination is registered.
    pub fn working() -> Self {
        Self::default()
    }
}

/// S2: the line «Ajustes» shows about the global shortcut.
///
/// A combination another program owns cannot stay selected, so the window writes
/// the working one back to the settings. That write-back arrives as one more
/// settings event, which must not erase the notice the user still has to read.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Feedback {
    text: Option<String>,
    restore: Option<String>,
}

impl Feedback {
    /// Applies one settings event, whose combination is `stored`.
    pub fn after_sync(&mut self, stored: &str, outcome: Outcome) {
        if self.restore.as_deref() == Some(stored) {
            // The write-back landed: keep the notice that explains it.
            self.restore = None;
            return;
        }
        self.restore = outcome.restore;
        self.text = outcome.notice;
    }

    /// The line «Ajustes» shows, if any.
    pub fn text(&self) -> Option<&str> {
        self.text.as_deref()
    }
}

/// Spanish notice for a stored value Eco cannot register.
pub fn invalid_notice(stored: &str) -> String {
    format!(
        "El atajo «{}» de los ajustes no es válido; se usa «{}».",
        stored.trim(),
        DEFAULT.label()
    )
}

/// Spanish notice for a combination another program already owns (S2).
///
/// `kept` is the combination still registered, `None` when Windows refused the
/// very first one and Eco has no shortcut at all.
pub fn taken_notice(wanted: &Shortcut, kept: Option<&Shortcut>) -> String {
    match kept {
        Some(kept) => format!(
            "No se pudo registrar «{}»: otro programa ya usa esa combinación. Se mantiene «{}».",
            wanted.label(),
            kept.label()
        ),
        None => format!(
            "No se pudo registrar «{}»: otro programa ya usa esa combinación, así que Eco se queda sin atajo global. Elegí otra combinación en Ajustes.",
            wanted.label()
        ),
    }
}

fn modifier_of(token: &str) -> Option<Modifiers> {
    match token {
        "ctrl" | "control" => Some(Modifiers::CONTROL),
        "alt" => Some(Modifiers::ALT),
        "shift" => Some(Modifiers::SHIFT),
        "win" | "super" | "meta" => Some(Modifiers::WIN),
        _ => None,
    }
}

fn key_of(token: &str) -> Option<Key> {
    match token {
        "space" => return Some(Key::Space),
        "tab" => return Some(Key::Tab),
        "enter" | "return" => return Some(Key::Enter),
        "escape" | "esc" => return Some(Key::Escape),
        _ => {}
    }
    let mut chars = token.chars();
    match (chars.next(), chars.next()) {
        (Some(letter), None) if letter.is_ascii_alphabetic() => Some(Key::Letter(letter)),
        (Some(digit), None) if digit.is_ascii_digit() => {
            let digit = u8::try_from(digit.to_digit(10)?).ok()?;
            Some(Key::Digit(digit))
        }
        _ => {
            let number = token.strip_prefix('f')?.parse::<u8>().ok()?;
            (1..=12).contains(&number).then_some(Key::Function(number))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> Shortcut {
        Shortcut::parse(text).expect("atajo válido")
    }

    #[test]
    fn the_default_is_ctrl_alt_space() {
        assert_eq!(DEFAULT_SHORTCUT, "ctrl+alt+space");
        assert_eq!(default_shortcut().value(), DEFAULT_SHORTCUT);
        assert_eq!(default_shortcut().label(), "Ctrl+Alt+Espacio");
    }

    #[test]
    fn presets_are_canonical_and_name_themselves() {
        assert_eq!(PRESETS[0].value, DEFAULT_SHORTCUT);
        for preset in PRESETS {
            let shortcut = parsed(preset.value);
            assert_eq!(shortcut.value(), preset.value);
            assert_eq!(shortcut.label(), preset.label);
        }
        let labels: Vec<&str> = PRESETS.iter().map(|preset| preset.label).collect();
        assert_eq!(
            labels,
            vec![
                "Ctrl+Alt+Espacio",
                "Ctrl+Shift+Espacio",
                "Ctrl+Alt+D",
                "Win+Alt+Espacio",
            ]
        );
    }

    #[test]
    fn modifier_aliases_and_case_fold_to_the_canonical_form() {
        for text in [
            "ctrl+alt+space",
            "Ctrl+Alt+Space",
            " control + alt + space ",
        ] {
            assert_eq!(parsed(text).value(), "ctrl+alt+space", "{text}");
        }
        for text in ["win+alt+space", "super+alt+space", "meta+alt+space"] {
            assert_eq!(parsed(text).value(), "super+alt+space", "{text}");
        }
        assert_eq!(
            parsed("shift+ctrl+alt+space").value(),
            "ctrl+alt+shift+space"
        );
    }

    #[test]
    fn keys_get_their_spanish_labels() {
        for (text, label) in [
            ("ctrl+space", "Ctrl+Espacio"),
            ("alt+tab", "Alt+Tab"),
            ("ctrl+enter", "Ctrl+Enter"),
            ("ctrl+return", "Ctrl+Enter"),
            ("shift+escape", "Shift+Esc"),
            ("ctrl+esc", "Ctrl+Esc"),
            ("ctrl+a", "Ctrl+A"),
            ("ctrl+z", "Ctrl+Z"),
            ("alt+0", "Alt+0"),
            ("ctrl+f12", "Ctrl+F12"),
            ("super+d", "Win+D"),
        ] {
            assert_eq!(parsed(text).label(), label, "{text}");
        }
    }

    #[test]
    fn unregistrable_values_are_rejected() {
        for text in [
            "",
            " ",
            "space",
            "ctrl",
            "ctrl+alt",
            "ctrl+alt+space+shift",
            "ctrl+alt+nope",
            "f13",
            "ctrl+f0",
            "ctrl+alt+",
        ] {
            assert_eq!(Shortcut::parse(text), None, "{text:?} debería rechazarse");
        }
    }

    #[test]
    fn an_unreadable_stored_value_falls_back_to_the_default_with_a_notice() {
        let resolved = resolve("ctrl+alt+ñ");
        assert_eq!(resolved.shortcut, default_shortcut());
        let notice = resolved.notice.expect("aviso del atajo inválido");
        assert!(notice.contains("«ctrl+alt+ñ»"), "{notice}");
        assert!(notice.contains("«Ctrl+Alt+Espacio»"), "{notice}");
        assert!(notice.contains("no es válido"), "{notice}");
    }

    #[test]
    fn a_readable_stored_value_needs_no_notice() {
        let resolved = resolve("super+alt+space");
        assert_eq!(resolved.shortcut.value(), "super+alt+space");
        assert_eq!(resolved.notice, None);
    }

    #[test]
    fn a_refused_combination_names_both_and_offers_a_fix() {
        let wanted = parsed("ctrl+shift+space");
        let kept = default_shortcut();

        let notice = taken_notice(&wanted, Some(&kept));
        assert!(notice.contains("«Ctrl+Shift+Espacio»"), "{notice}");
        assert!(notice.contains("«Ctrl+Alt+Espacio»"), "{notice}");
        assert!(notice.contains("otro programa"), "{notice}");

        let alone = taken_notice(&wanted, None);
        assert!(alone.contains("«Ctrl+Shift+Espacio»"), "{alone}");
        assert!(alone.contains("Elegí otra"), "{alone}");
    }

    #[test]
    fn feedback_explains_a_refused_combination_until_another_one_works() {
        let mut feedback = Feedback::default();
        assert_eq!(feedback.text(), None);

        let refused = taken_notice(&parsed("ctrl+shift+space"), Some(&default_shortcut()));
        // The user picks a combination another program owns: the previous one is
        // written back so `settings.json` keeps matching the working shortcut.
        feedback.after_sync(
            "ctrl+shift+space",
            Outcome {
                notice: Some(refused.clone()),
                restore: Some(DEFAULT_SHORTCUT.into()),
            },
        );
        assert_eq!(feedback.text(), Some(refused.as_str()));

        // The write-back arrives as one more settings event: the notice stays so
        // the user can still read why the choice went back.
        feedback.after_sync(DEFAULT_SHORTCUT, Outcome::working());
        assert_eq!(feedback.text(), Some(refused.as_str()));

        // Another combination works: the notice goes away.
        feedback.after_sync("ctrl+alt+d", Outcome::working());
        assert_eq!(feedback.text(), None);
    }

    #[test]
    fn feedback_keeps_the_notice_when_no_combination_could_be_restored() {
        let mut feedback = Feedback::default();
        feedback.after_sync(
            "ctrl+alt+space",
            Outcome {
                notice: Some("aviso".into()),
                restore: None,
            },
        );
        assert_eq!(feedback.text(), Some("aviso"));
        feedback.after_sync("ctrl+alt+d", Outcome::working());
        assert_eq!(feedback.text(), None);
    }

    #[test]
    fn feedback_reports_an_unreadable_stored_value_without_rewriting_it() {
        let mut feedback = Feedback::default();
        let resolved = resolve("ctrl+alt+ñ");
        let notice = resolved.notice.clone().expect("aviso del atajo inválido");
        feedback.after_sync("ctrl+alt+ñ", resolved.working());
        assert_eq!(feedback.text(), Some(notice.as_str()));
        // Still reported while the file keeps the unreadable value.
        feedback.after_sync("ctrl+alt+ñ", resolve("ctrl+alt+ñ").working());
        assert_eq!(feedback.text(), Some(notice.as_str()));
    }
}
