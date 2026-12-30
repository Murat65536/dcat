use std::fmt;

use crossterm::event::{KeyCode, ModifierKeyCode};
use input_query::KeyCode as DeviceKey;
use serde::{
    Deserialize, Deserializer,
    de::{self, SeqAccess, Visitor},
};

use crate::input::HeldKey;

const NAMED_KEYS: [(&str, KeyCode, &[DeviceKey]); 30] = [
    ("space", KeyCode::Char(' '), &[DeviceKey::KeySpace]),
    (
        "shift",
        KeyCode::Modifier(ModifierKeyCode::LeftShift),
        &[DeviceKey::KeyLeftShift, DeviceKey::KeyRightShift],
    ),
    (
        "ctrl",
        KeyCode::Modifier(ModifierKeyCode::LeftControl),
        &[DeviceKey::KeyLeftCtrl, DeviceKey::KeyRightCtrl],
    ),
    (
        "alt",
        KeyCode::Modifier(ModifierKeyCode::LeftAlt),
        &[DeviceKey::KeyLeftAlt, DeviceKey::KeyRightAlt],
    ),
    ("enter", KeyCode::Enter, &[DeviceKey::KeyEnter]),
    ("tab", KeyCode::Tab, &[DeviceKey::KeyTab]),
    ("backspace", KeyCode::Backspace, &[DeviceKey::KeyBackspace]),
    ("esc", KeyCode::Esc, &[DeviceKey::KeyEsc]),
    ("up", KeyCode::Up, &[DeviceKey::KeyUp]),
    ("down", KeyCode::Down, &[DeviceKey::KeyDown]),
    ("left", KeyCode::Left, &[DeviceKey::KeyLeft]),
    ("right", KeyCode::Right, &[DeviceKey::KeyRight]),
    ("home", KeyCode::Home, &[DeviceKey::KeyHome]),
    ("end", KeyCode::End, &[DeviceKey::KeyEnd]),
    ("pageup", KeyCode::PageUp, &[DeviceKey::KeyPageUp]),
    ("pagedown", KeyCode::PageDown, &[DeviceKey::KeyPageDown]),
    ("insert", KeyCode::Insert, &[DeviceKey::KeyInsert]),
    ("delete", KeyCode::Delete, &[DeviceKey::KeyDelete]),
    ("f1", KeyCode::F(1), &[DeviceKey::KeyF1]),
    ("f2", KeyCode::F(2), &[DeviceKey::KeyF2]),
    ("f3", KeyCode::F(3), &[DeviceKey::KeyF3]),
    ("f4", KeyCode::F(4), &[DeviceKey::KeyF4]),
    ("f5", KeyCode::F(5), &[DeviceKey::KeyF5]),
    ("f6", KeyCode::F(6), &[DeviceKey::KeyF6]),
    ("f7", KeyCode::F(7), &[DeviceKey::KeyF7]),
    ("f8", KeyCode::F(8), &[DeviceKey::KeyF8]),
    ("f9", KeyCode::F(9), &[DeviceKey::KeyF9]),
    ("f10", KeyCode::F(10), &[DeviceKey::KeyF10]),
    ("f11", KeyCode::F(11), &[DeviceKey::KeyF11]),
    ("f12", KeyCode::F(12), &[DeviceKey::KeyF12]),
];

// By what they type in the US layout
const CHARACTER_KEYS: [(char, &[DeviceKey]); 47] = [
    ('a', &[DeviceKey::KeyA]),
    ('b', &[DeviceKey::KeyB]),
    ('c', &[DeviceKey::KeyC]),
    ('d', &[DeviceKey::KeyD]),
    ('e', &[DeviceKey::KeyE]),
    ('f', &[DeviceKey::KeyF]),
    ('g', &[DeviceKey::KeyG]),
    ('h', &[DeviceKey::KeyH]),
    ('i', &[DeviceKey::KeyI]),
    ('j', &[DeviceKey::KeyJ]),
    ('k', &[DeviceKey::KeyK]),
    ('l', &[DeviceKey::KeyL]),
    ('m', &[DeviceKey::KeyM]),
    ('n', &[DeviceKey::KeyN]),
    ('o', &[DeviceKey::KeyO]),
    ('p', &[DeviceKey::KeyP]),
    ('q', &[DeviceKey::KeyQ]),
    ('r', &[DeviceKey::KeyR]),
    ('s', &[DeviceKey::KeyS]),
    ('t', &[DeviceKey::KeyT]),
    ('u', &[DeviceKey::KeyU]),
    ('v', &[DeviceKey::KeyV]),
    ('w', &[DeviceKey::KeyW]),
    ('x', &[DeviceKey::KeyX]),
    ('y', &[DeviceKey::KeyY]),
    ('z', &[DeviceKey::KeyZ]),
    ('0', &[DeviceKey::Key0]),
    ('1', &[DeviceKey::Key1]),
    ('2', &[DeviceKey::Key2]),
    ('3', &[DeviceKey::Key3]),
    ('4', &[DeviceKey::Key4]),
    ('5', &[DeviceKey::Key5]),
    ('6', &[DeviceKey::Key6]),
    ('7', &[DeviceKey::Key7]),
    ('8', &[DeviceKey::Key8]),
    ('9', &[DeviceKey::Key9]),
    ('-', &[DeviceKey::KeyMinus]),
    ('=', &[DeviceKey::KeyEqual]),
    ('[', &[DeviceKey::KeyLeftBrace]),
    (']', &[DeviceKey::KeyRightBrace]),
    (';', &[DeviceKey::KeySemicolon]),
    ('\'', &[DeviceKey::KeyApostrophe]),
    ('`', &[DeviceKey::KeyGrave]),
    ('\\', &[DeviceKey::KeyBackslash]),
    (',', &[DeviceKey::KeyComma]),
    ('.', &[DeviceKey::KeyDot]),
    ('/', &[DeviceKey::KeySlash]),
];

// The same with or without shift, and on either side of the keyboard
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key(KeyCode);

impl Key {
    pub fn from_code(code: KeyCode) -> Self {
        use ModifierKeyCode::{
            LeftAlt, LeftControl, LeftShift, RightAlt, RightControl, RightShift,
        };
        Self(match code {
            KeyCode::Char(c) => KeyCode::Char(lowercase(c)),
            KeyCode::BackTab => KeyCode::Tab,
            KeyCode::Modifier(RightShift) => KeyCode::Modifier(LeftShift),
            KeyCode::Modifier(RightControl) => KeyCode::Modifier(LeftControl),
            KeyCode::Modifier(RightAlt) => KeyCode::Modifier(LeftAlt),
            code => code,
        })
    }

    fn parse(name: &str) -> Result<Self, String> {
        let mut characters = name.chars();
        if let (Some(c), None) = (characters.next(), characters.next()) {
            return Ok(Self::from_code(KeyCode::Char(c)));
        }
        NAMED_KEYS
            .iter()
            .find(|(known, ..)| known.eq_ignore_ascii_case(name))
            .map(|&(_, code, _)| Self(code))
            .ok_or_else(|| {
                let known: Vec<_> = NAMED_KEYS.iter().map(|(name, ..)| *name).collect();
                format!(
                    "unknown key \"{name}\", expected a single character or one of {}",
                    known.join(", ")
                )
            })
    }

    // By place on a US keyboard
    pub fn device_keys(self) -> Option<&'static [DeviceKey]> {
        let named = NAMED_KEYS.iter().find(|&&(_, code, _)| code == self.0);
        if let Some((_, _, keys)) = named {
            return Some(keys);
        }
        CHARACTER_KEYS
            .iter()
            .find(|&&(c, _)| self.0 == KeyCode::Char(c))
            .map(|(_, keys)| *keys)
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match NAMED_KEYS.iter().find(|(_, code, _)| *code == self.0) {
            Some((name, ..)) => f.write_str(name),
            None => self.0.fmt(f),
        }
    }
}

// Some characters lowercase to several
fn lowercase(c: char) -> char {
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(lower), None) => lower,
        _ => c,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeyList(pub Vec<Key>);

impl KeyList {
    fn from_names(names: &[&str]) -> Self {
        let parse = |name: &&str| Key::parse(name).expect("default keys are valid");
        Self(names.iter().map(parse).collect())
    }
}

impl fmt::Display for KeyList {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let names: Vec<_> = self.0.iter().map(Key::to_string).collect();
        f.write_str(&names.join(", "))
    }
}

impl<'de> Deserialize<'de> for KeyList {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyListVisitor;

        impl<'de> Visitor<'de> for KeyListVisitor {
            type Value = KeyList;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a key like \"w\" or a list of keys like [\"w\", \"up\"]")
            }

            fn visit_str<E: de::Error>(self, name: &str) -> Result<KeyList, E> {
                Ok(KeyList(vec![Key::parse(name).map_err(E::custom)?]))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut names: A) -> Result<KeyList, A::Error> {
                let mut keys = Vec::new();
                while let Some(name) = names.next_element::<String>()? {
                    keys.push(Key::parse(&name).map_err(de::Error::custom)?);
                }
                Ok(KeyList(keys))
            }
        }

        deserializer.deserialize_any(KeyListVisitor)
    }
}

pub struct Binding<'a, A> {
    pub name: &'static str,
    pub description: &'static str,
    pub action: A,
    pub keys: &'a KeyList,
}

// Defines a config table of keys for actions
macro_rules! key_table {
    ($table:ident for $action:ident {
        $($name:ident: $variant:ident = [$($key:literal),+], $description:literal;)+
    }) => {
        #[derive(Clone, Debug, PartialEq, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        pub struct $table {
            $(pub $name: KeyList,)+
        }

        impl Default for $table {
            fn default() -> Self {
                Self {
                    $($name: KeyList::from_names(&[$($key),+]),)+
                }
            }
        }

        impl $table {
            pub fn bindings(&self) -> impl Iterator<Item = Binding<'_, $action>> {
                [$(Binding {
                    name: stringify!($name),
                    description: $description,
                    action: $action::$variant,
                    keys: &self.$name,
                },)+]
                .into_iter()
            }

            pub fn keys(&self, action: $action) -> &[Key] {
                match action {
                    $($action::$variant => &self.$name.0,)+
                }
            }

            pub fn action(&self, key: Key) -> Option<$action> {
                self.bindings()
                    .find(|binding| binding.keys.0.contains(&key))
                    .map(|binding| binding.action)
            }
        }
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeneralAction {
    Quit,
    ToggleWireframe,
    ToggleAnimation,
    PreviousAnimation,
    NextAnimation,
}

key_table!(GeneralKeys for GeneralAction {
    quit: Quit = ["q"], "Quit";
    toggle_wireframe: ToggleWireframe = ["m"], "Toggle wireframe";
    toggle_animation: ToggleAnimation = ["p"], "Play/pause animation";
    previous_animation: PreviousAnimation = ["1"], "Previous animation";
    next_animation: NextAnimation = ["2"], "Next animation";
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrbitAction {
    Up,
    Down,
    Left,
    Right,
    ZoomIn,
    ZoomOut,
}

key_table!(OrbitKeys for OrbitAction {
    up: Up = ["w"], "Rotate up";
    down: Down = ["s"], "Rotate down";
    left: Left = ["a"], "Rotate left";
    right: Right = ["d"], "Rotate right";
    zoom_in: ZoomIn = ["e"], "Zoom in";
    zoom_out: ZoomOut = ["r"], "Zoom out";
});

key_table!(FirstPersonKeys for HeldKey {
    forward: Forward = ["w"], "Move forward";
    back: Back = ["s"], "Move back";
    left: Left = ["a"], "Move left";
    right: Right = ["d"], "Move right";
    up: Up = ["space"], "Move up";
    down: Down = ["shift"], "Move down";
    look_up: LookUp = ["i"], "Look up";
    look_down: LookDown = ["k"], "Look down";
    look_left: LookLeft = ["j"], "Look left";
    look_right: LookRight = ["l"], "Look right";
    slower: Slower = ["v"], "Slow down";
    faster: Faster = ["b"], "Speed up";
    precise: Precise = ["ctrl"], "Move precisely while held";
});

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Keys {
    pub general: GeneralKeys,
    pub orbit: OrbitKeys,
    pub first_person: FirstPersonKeys,
    // By place on a US keyboard, as raw keys don't say what they type
    pub raw_keyboard: FirstPersonKeys,
}

impl Keys {
    pub fn check(&self) -> Result<(), String> {
        let general = || listed("general", self.general.bindings());
        check_unique(general().chain(listed("orbit", self.orbit.bindings())))?;
        check_unique(general().chain(listed("first_person", self.first_person.bindings())))?;
        check_unique(listed("raw_keyboard", self.raw_keyboard.bindings()))?;
        match listed("raw_keyboard", self.raw_keyboard.bindings())
            .find(|(_, key)| key.device_keys().is_none())
        {
            Some((name, key)) => Err(format!(
                "{name} is \"{key}\", which isn't a key on a US keyboard. \
                 Keys there are named by their place on one, whatever they type."
            )),
            None => Ok(()),
        }
    }

    pub fn describe(&self, raw_keyboard: bool) -> String {
        let mut text = String::from("Controls:\n");
        describe(&mut text, self.general.bindings());
        text += "Ctrl+C - Quit\n\nOrbit controls:\n";
        describe(&mut text, self.orbit.bindings());
        text += "\nFirst-person controls (--keyboard-controls):\n";
        describe(&mut text, self.first_person.bindings());
        if raw_keyboard {
            text += "\nWith --raw-keyboard, by place on a US keyboard:\n";
            describe(&mut text, self.raw_keyboard.bindings());
        }
        text += "\nMouse controls (--mouse-orbit):\n\
                 left drag - Rotate around the model\n\
                 right or middle drag - Pan\n\
                 scroll - Zoom\n";
        text
    }
}

fn describe<'a, A: 'a>(text: &mut String, bindings: impl Iterator<Item = Binding<'a, A>>) {
    for binding in bindings.filter(|binding| !binding.keys.0.is_empty()) {
        *text += &format!("{} - {}\n", binding.keys, binding.description);
    }
}

fn listed<'a, A: 'a>(
    table: &'static str,
    bindings: impl Iterator<Item = Binding<'a, A>>,
) -> impl Iterator<Item = (String, Key)> {
    bindings.flat_map(move |binding| {
        let name = format!("keys.{table}.{}", binding.name);
        binding.keys.0.iter().map(move |&key| (name.clone(), key))
    })
}

fn check_unique(keys: impl Iterator<Item = (String, Key)>) -> Result<(), String> {
    let mut seen: Vec<(String, Key)> = Vec::new();
    for (name, key) in keys {
        if let Some((other, _)) = seen.iter().find(|(_, other)| *other == key) {
            return Err(format!("{other} and {name} are both \"{key}\""));
        }
        seen.push((name, key));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> Key {
        Key::parse(name).unwrap()
    }

    #[test]
    fn keys_match_what_the_terminal_reports() {
        for (name, code) in [
            ("w", KeyCode::Char('w')),
            ("w", KeyCode::Char('W')),
            ("W", KeyCode::Char('w')),
            ("ц", KeyCode::Char('Ц')),
            ("é", KeyCode::Char('é')),
            ("space", KeyCode::Char(' ')),
            (" ", KeyCode::Char(' ')),
            ("Esc", KeyCode::Esc),
            ("tab", KeyCode::BackTab),
            ("shift", KeyCode::Modifier(ModifierKeyCode::RightShift)),
            ("ctrl", KeyCode::Modifier(ModifierKeyCode::LeftControl)),
            ("f12", KeyCode::F(12)),
        ] {
            assert_eq!(key(name), Key::from_code(code), "{name}");
        }
        assert_ne!(key("w"), Key::from_code(KeyCode::Char('s')));
        for name in ["", "ctrl+w", "f13", "spacebar"] {
            assert!(Key::parse(name).is_err(), "{name}");
        }
    }

    #[test]
    fn key_names_read_back() {
        for (name, ..) in NAMED_KEYS {
            assert_eq!(key(name).to_string(), name);
        }
        for (c, _) in CHARACTER_KEYS {
            assert_eq!(key(&c.to_string()).to_string(), c.to_string());
        }
    }

    #[test]
    fn keys_have_places_on_the_keyboard() {
        assert_eq!(key("w").device_keys(), Some(&[DeviceKey::KeyW][..]));
        assert_eq!(
            key("shift").device_keys(),
            Some(&[DeviceKey::KeyLeftShift, DeviceKey::KeyRightShift][..])
        );
        assert_eq!(key("é").device_keys(), None);
    }

    #[test]
    fn default_keys_work() {
        let keys = Keys::default();
        keys.check().unwrap();
        assert_eq!(keys.general.action(key("q")), Some(GeneralAction::Quit));
        assert_eq!(keys.orbit.action(key("a")), Some(OrbitAction::Left));
        assert_eq!(keys.first_person.action(key("a")), Some(HeldKey::Left));
        assert_eq!(keys.orbit.action(key("x")), None);
    }

    #[test]
    fn a_key_cant_do_two_things() {
        let mut keys = Keys::default();
        keys.orbit.left = KeyList::from_names(&["q"]);
        assert_eq!(
            keys.check(),
            Err("keys.general.quit and keys.orbit.left are both \"q\"".into())
        );
        keys.general.quit = KeyList::from_names(&["esc"]);
        assert_eq!(keys.check(), Ok(()));
        // The modes are never active together
        keys.first_person.up = KeyList::from_names(&["q"]);
        assert_eq!(keys.check(), Ok(()));
    }

    #[test]
    fn raw_keys_need_a_place_on_the_keyboard() {
        let mut keys = Keys::default();
        keys.raw_keyboard.forward = KeyList::from_names(&["é"]);
        assert!(
            keys.check()
                .unwrap_err()
                .starts_with("keys.raw_keyboard.forward is \"é\"")
        );
    }

    #[test]
    fn descriptions_follow_the_keys() {
        let mut keys = Keys::default();
        keys.general.quit = KeyList::from_names(&["esc", "x"]);
        keys.orbit.zoom_in = KeyList(Vec::new());
        let text = keys.describe(false);
        assert!(text.contains("esc, x - Quit\n"));
        assert!(!text.contains("Zoom in"));
        assert!(text.contains("space - Move up\n"));
        assert!(!text.contains("US keyboard"));
        assert!(keys.describe(true).contains("US keyboard"));
    }
}
