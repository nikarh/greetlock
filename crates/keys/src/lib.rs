//! What the keys of a keyboard mean while a password is typed. The same in front of a compositor and in front of the
//! kernel, so that a password that works at the boot splash works at the lock screen.

#![forbid(unsafe_code)]

use std::ops::Deref;

use xkbcommon::xkb;
use xkbcommon::xkb::keysyms;
use zeroize::Zeroize;

/// What a key means here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Character(char),
    Enter,
    Escape,
    Delete,
    Clear,
    Tab,
    Up,
    Down,
    Left,
    Right,
}

impl Key {
    /// Whether holding it down does it again.
    #[must_use]
    pub fn repeats(self) -> bool {
        !matches!(self, Self::Enter | Self::Escape | Self::Clear | Self::Tab)
    }
}

/// The keys that a press stands for. A finished compose sequence may be several characters.
///
/// Not in a `Vec`: the heap would keep what was typed.
#[derive(Debug, Clone)]
pub struct Pressed {
    keys: [Key; Self::MOST],
    count: usize,
}

impl Pressed {
    /// The library has no longer sequences, in bytes.
    const MOST: usize = 256;

    fn new(keys: impl IntoIterator<Item = Key>) -> Self {
        let mut pressed = Self {
            keys: [Key::Tab; Self::MOST],
            count: 0,
        };
        for (to, key) in pressed.keys.iter_mut().zip(keys) {
            *to = key;
            pressed.count += 1;
        }
        pressed
    }
}

impl Deref for Pressed {
    type Target = [Key];

    fn deref(&self) -> &[Key] {
        self.keys.get(..self.count).unwrap_or_default()
    }
}

pub struct Keys {
    context: xkb::Context,
    state: Option<xkb::State>,
    compose: Option<xkb::compose::State>,
}

/// The kernel's codes start 8 later in X, and so in xkb.
fn code(code: u32) -> xkb::Keycode {
    (code + 8).into()
}

impl Keys {
    /// With the compose sequences of the locale.
    #[must_use]
    pub fn new() -> Self {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .iter()
            .find_map(|name| std::env::var_os(name).filter(|v| !v.is_empty()))
            .unwrap_or_else(|| "C.UTF-8".into());
        let table =
            xkb::compose::Table::new_from_locale(&context, &locale, xkb::compose::COMPILE_NO_FLAGS);
        Self::with_table(context, table.ok())
    }

    /// With the compose sequences of a file, or none.
    #[must_use]
    pub fn with_compose(sequences: Option<&[u8]>) -> Self {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let table = sequences.and_then(|sequences| {
            xkb::compose::Table::new_from_buffer(
                &context,
                sequences,
                "C.UTF-8",
                xkb::compose::FORMAT_TEXT_V1,
                xkb::compose::COMPILE_NO_FLAGS,
            )
            .ok()
        });
        Self::with_table(context, table)
    }

    fn with_table(context: xkb::Context, table: Option<xkb::compose::Table>) -> Self {
        Self {
            context,
            state: None,
            compose: table
                .map(|table| xkb::compose::State::new(&table, xkb::compose::STATE_NO_FLAGS)),
        }
    }

    /// False, and nothing changes, if it can't be used.
    #[must_use]
    pub fn set_keymap(&mut self, text: String) -> bool {
        let keymap = xkb::Keymap::new_from_string(
            &self.context,
            text,
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        );
        let Some(keymap) = keymap else { return false };
        self.state = Some(xkb::State::new(&keymap));
        true
    }

    /// The modifiers and the layout, where somebody else keeps track of the keys.
    pub fn set_modifiers(&mut self, depressed: u32, latched: u32, locked: u32, layout: u32) {
        if let Some(state) = &mut self.state {
            state.update_mask(depressed, latched, locked, 0, 0, layout);
        }
    }

    /// A key that went down or up, where nobody else keeps track. After `press`: a key that locks or latches only counts
    /// for the next one.
    pub fn moved(&mut self, key: u32, down: bool) {
        if let Some(state) = &mut self.state {
            let direction = if down {
                xkb::KeyDirection::Down
            } else {
                xkb::KeyDirection::Up
            };
            state.update_key(code(key), direction);
        }
    }

    /// Turns a lock on, by the name of the modifier, for a keyboard that has its light on already.
    pub fn lock(&mut self, modifiers: &[&str]) {
        let Some(state) = &mut self.state else { return };
        let keymap = state.get_keymap();
        let mask = modifiers
            .iter()
            .map(|name| keymap.mod_get_index(*name))
            .filter(|index| *index != xkb::MOD_INVALID)
            .fold(0, |mask, index| {
                mask | 1_u32.checked_shl(index).unwrap_or(0)
            });
        state.update_mask(0, 0, mask, 0, 0, 0);
    }

    #[must_use]
    pub fn light(&self, name: &str) -> bool {
        self.state
            .as_ref()
            .is_some_and(|state| state.led_name_is_active(name))
    }

    #[must_use]
    pub fn is_active(&self, modifier: &str) -> bool {
        self.state
            .as_ref()
            .is_some_and(|s| s.mod_name_is_active(modifier, xkb::STATE_MODS_EFFECTIVE))
    }

    #[must_use]
    pub fn caps_lock(&self) -> bool {
        self.is_active(xkb::MOD_NAME_CAPS)
    }

    /// The position of the layout, and its name.
    #[must_use]
    pub fn layout(&self) -> Option<(u32, String)> {
        let state = self.state.as_ref()?;
        let index = state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE);
        Some((index, state.get_keymap().layout_get_name(index).to_owned()))
    }

    pub fn press(&mut self, key: u32) -> Pressed {
        let Some(state) = &self.state else {
            return Pressed::new(None);
        };
        let symbol = state.key_get_one_sym(code(key));
        let control = self.is_active(xkb::MOD_NAME_CTRL);
        let key = match symbol.raw() {
            keysyms::KEY_Return | keysyms::KEY_KP_Enter | keysyms::KEY_ISO_Enter => Key::Enter,
            keysyms::KEY_Escape => Key::Escape,
            keysyms::KEY_Tab => Key::Tab,
            keysyms::KEY_BackSpace | keysyms::KEY_Delete | keysyms::KEY_u | keysyms::KEY_a
                if control =>
            {
                Key::Clear
            }
            keysyms::KEY_BackSpace | keysyms::KEY_Delete => Key::Delete,
            keysyms::KEY_j | keysyms::KEY_m if control => Key::Enter,
            keysyms::KEY_h if control => Key::Delete,
            keysyms::KEY_Up | keysyms::KEY_KP_Up => Key::Up,
            keysyms::KEY_Down | keysyms::KEY_KP_Down => Key::Down,
            keysyms::KEY_Left | keysyms::KEY_KP_Left => Key::Left,
            keysyms::KEY_Right | keysyms::KEY_KP_Right => Key::Right,
            // Shortcuts are not text
            _ if control
                || self.is_active(xkb::MOD_NAME_ALT)
                || self.is_active(xkb::MOD_NAME_LOGO) =>
            {
                return Pressed::new(None);
            }
            _ => return self.compose(symbol),
        };
        if let Some(compose) = &mut self.compose {
            compose.reset();
        }
        Pressed::new([key])
    }

    fn compose(&mut self, symbol: xkb::Keysym) -> Pressed {
        if let Some(compose) = &mut self.compose
            && compose.feed(symbol) == xkb::compose::FeedResult::Accepted
        {
            match compose.status() {
                xkb::compose::Status::Composing | xkb::compose::Status::Cancelled => {
                    return Pressed::new(None);
                }
                xkb::compose::Status::Composed => {
                    let mut text = compose.utf8().unwrap_or_default();
                    let keys = text.chars().filter(|c| !c.is_control()).map(Key::Character);
                    let keys = Pressed::new(keys);
                    text.zeroize();
                    return keys;
                }
                xkb::compose::Status::Nothing => {}
            }
        }
        let character = char::from_u32(xkb::keysym_to_utf32(symbol));
        let character = character.filter(|c| !c.is_control());
        Pressed::new(character.map(Key::Character))
    }
}

impl Default for Keys {
    fn default() -> Self {
        Self::new()
    }
}

/// The names of a keyboard layout, as in X.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Layout {
    pub model: String,
    pub layout: String,
    pub variant: String,
    pub options: String,
}

/// The whole keymap as a text, for where the files that it is made of aren't.
#[must_use]
pub fn compile(names: &Layout) -> Option<String> {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let options = Some(names.options.clone()).filter(|options| !options.is_empty());
    let keymap = xkb::Keymap::new_from_names(
        &context,
        "",
        names.model.as_str(),
        names.layout.as_str(),
        names.variant.as_str(),
        options,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )?;
    Some(keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(layout: &str, variant: &str) -> Keys {
        let names = Layout {
            layout: layout.into(),
            variant: variant.into(),
            ..Layout::default()
        };
        let mut keys = Keys::with_compose(Some(b"<dead_acute> <e> : \"\xc3\xa9\"\n"));
        assert!(keys.set_keymap(compile(&names).unwrap()));
        keys
    }

    fn tap(keys: &mut Keys, key: u32) -> Vec<Key> {
        let pressed = keys.press(key).to_vec();
        keys.moved(key, true);
        keys.moved(key, false);
        pressed
    }

    const A: u32 = 30;
    const Q: u32 = 16;
    const E: u32 = 18;
    const LEFT_SHIFT: u32 = 42;
    const LEFT_CONTROL: u32 = 29;
    const CAPS_LOCK: u32 = 58;
    const KEYPAD_1: u32 = 79;

    #[test]
    fn layouts_and_modifiers() {
        assert_eq!(tap(&mut keys("fr", ""), Q), [Key::Character('a')]);
        let mut us = keys("us", "");
        assert_eq!(tap(&mut us, A), [Key::Character('a')]);
        us.moved(LEFT_SHIFT, true);
        assert_eq!(tap(&mut us, A), [Key::Character('A')]);
        us.moved(LEFT_SHIFT, false);
        us.moved(LEFT_CONTROL, true);
        assert_eq!(tap(&mut us, A), [Key::Clear]);
        assert_eq!(tap(&mut us, E), []);
    }

    #[test]
    fn locks_that_were_on_before() {
        let mut us = keys("us", "");
        us.lock(&[xkb::MOD_NAME_CAPS, xkb::MOD_NAME_NUM]);
        assert!(us.caps_lock() && us.light("Caps Lock") && us.light("Num Lock"));
        assert_eq!(tap(&mut us, A), [Key::Character('A')]);
        assert_eq!(tap(&mut us, KEYPAD_1), [Key::Character('1')]);
        tap(&mut us, CAPS_LOCK);
        assert!(!us.caps_lock());
        assert_eq!(tap(&mut us, A), [Key::Character('a')]);
    }

    #[test]
    fn composes_without_a_locale() {
        let mut intl = keys("us", "intl");
        // The apostrophe is a dead key there
        assert_eq!(tap(&mut intl, 40), []);
        assert_eq!(tap(&mut intl, E), [Key::Character('é')]);
    }

    #[test]
    fn a_sequence_can_be_several_characters() {
        let long = "ab".repeat(100);
        let sequence = format!("<e> : \"{long}\"\n<a> : \"x\"\n");
        let mut keys = Keys::with_compose(Some(sequence.as_bytes()));
        assert!(keys.set_keymap(compile(&Layout::default()).unwrap()));
        let characters: Vec<_> = long.chars().map(Key::Character).collect();
        assert_eq!(tap(&mut keys, E), characters);
        assert_eq!(tap(&mut keys, A), [Key::Character('x')]);
    }

    #[test]
    fn unknown_layouts_are_errors() {
        let names = Layout {
            layout: "nonsense".into(),
            ..Layout::default()
        };
        assert_eq!(compile(&names), None);
    }
}
