use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use input_query::{InputHandler, Snapshot};

use crate::keys::{FirstPersonKeys, Key, Keys};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HeldKey {
    Forward,
    Back,
    Left,
    Right,
    Up,
    Down,
    LookUp,
    LookDown,
    LookLeft,
    LookRight,
    Slower,
    Faster,
    Precise,
}

pub struct HeldKeys {
    pressed_at: HashMap<Key, Instant>,
    keys: FirstPersonKeys,
    raw_keys: FirstPersonKeys,
    reports_releases: bool,
    // How long a press counts as held without release events
    fallback_hold: Duration,
    // Read directly when the terminal doesn't report releases
    keyboard: Option<InputHandler>,
    keyboard_keys: Option<Snapshot>,
}

impl HeldKeys {
    pub fn new(
        keys: &Keys,
        fallback_hold: Duration,
        reports_releases: bool,
        mut keyboard: Option<InputHandler>,
    ) -> Self {
        // It sees keys whichever window has focus
        if let Some(keyboard) = &mut keyboard {
            keyboard.set_focused(false);
        }
        Self {
            pressed_at: HashMap::new(),
            keys: keys.first_person.clone(),
            raw_keys: keys.raw_keyboard.clone(),
            reports_releases,
            fallback_hold,
            keyboard,
            keyboard_keys: None,
        }
    }

    pub fn set_focused(&mut self, focused: bool) {
        if let Some(keyboard) = &mut self.keyboard {
            keyboard.set_focused(focused);
        }
    }

    // Call once a frame
    pub fn update(&mut self) {
        self.keyboard_keys = self.keyboard.as_ref().map(InputHandler::snapshot);
    }

    pub fn press(&mut self, key: Key, now: Instant) {
        self.pressed_at.insert(key, now);
    }

    pub fn release(&mut self, key: Key) {
        self.pressed_at.remove(&key);
    }

    pub fn is_held(&self, action: HeldKey, now: Instant) -> bool {
        if let Some(pressed) = &self.keyboard_keys {
            return self
                .raw_keys
                .keys(action)
                .iter()
                .filter_map(|key| key.device_keys())
                .flatten()
                .any(|&code| pressed.is_pressed(code));
        }
        self.keys.keys(action).iter().any(|key| {
            self.pressed_at.get(key).is_some_and(|&pressed_at| {
                self.reports_releases || now.duration_since(pressed_at) < self.fallback_hold
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyCode;

    const HOLD: Duration = Duration::from_millis(600);

    fn w() -> Key {
        Key::from_code(KeyCode::Char('w'))
    }

    fn held_keys(reports_releases: bool, keyboard: Option<InputHandler>) -> HeldKeys {
        HeldKeys::new(&Keys::default(), HOLD, reports_releases, keyboard)
    }

    #[test]
    fn held_until_released() {
        let start = Instant::now();
        let mut keys = held_keys(true, None);
        keys.press(w(), start);
        assert!(keys.is_held(HeldKey::Forward, start + Duration::from_secs(10)));
        keys.release(w());
        assert!(!keys.is_held(HeldKey::Forward, start));
    }

    #[test]
    fn fallback_presses_expire() {
        let start = Instant::now();
        let mut keys = held_keys(false, None);
        keys.press(w(), start);
        assert!(keys.is_held(HeldKey::Forward, start + HOLD / 2));
        assert!(!keys.is_held(HeldKey::Forward, start + HOLD));

        keys.press(w(), start + HOLD / 2);
        assert!(keys.is_held(HeldKey::Forward, start + HOLD));
    }

    #[test]
    fn any_key_for_an_action_holds_it() {
        let now = Instant::now();
        let mut keys = held_keys(true, None);
        let up = Key::from_code(KeyCode::Up);
        keys.keys.forward.0.push(up);
        keys.press(w(), now);
        keys.press(up, now);
        keys.release(w());
        assert!(keys.is_held(HeldKey::Forward, now));
        keys.release(up);
        assert!(!keys.is_held(HeldKey::Forward, now));
    }

    #[test]
    fn keyboard_keys_replace_terminal_presses() {
        // Needs a readable keyboard, which CI runners don't have
        let Ok(keyboard) = InputHandler::new() else {
            return;
        };
        let now = Instant::now();
        let mut keys = held_keys(false, Some(keyboard));
        assert!(!keys.keyboard.as_ref().unwrap().is_focused());
        keys.press(w(), now);
        keys.update();
        assert!(!keys.is_held(HeldKey::Forward, now));

        keys.set_focused(true);
        assert!(keys.keyboard.as_ref().unwrap().is_focused());
    }
}
