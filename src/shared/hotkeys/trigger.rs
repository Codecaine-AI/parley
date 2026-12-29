//! Dictate's trigger: a list of keys, each of which starts and stops a dictation, tapped or
//! held (`dictateKeys`, `dictateMode`). A key is a lone right-hand modifier (Right ⌥, Right ⌃),
//! the fn (globe) key, or a function key from F13 to F20 (often sent by a remap or a pedal).
//!
//! `Listener` turns the key tap's events into each key's presses (`Edge`), as a pure function
//! of the events, so tests drive it with made-up events:
//!
//! - Right ⌥ and Right ⌃: their flags-changed events, as `modifier::Machine` tells them.
//! - fn: its flags-changed event (key code 63, the secondary-fn flag). Only that event is the
//!   key: arrows, Home and the F-keys carry the fn flag on their key presses without fn being
//!   down. Any key press, click, system key (media, brightness) or other modifier during the
//!   press makes it a chord (fn + ↑, fn + F1, fn + E), which never toggles. A key press with
//!   fn's own key code (some keyboards send one) is ignored, so one press fires once.
//! - F13 to F20: their key-down and key-up events, swallowed so the front app never sees them.
//!   A repeat while held is swallowed and does nothing. With ⌘, ⌃, ⌥ or ⇧ held the key is not
//!   Dictate's and goes on to the app.
//!
//! A key that is not in the list is never touched.

use super::modifier::{Edge, Machine, PressMode, SideModifier};

/// One key that can be in Dictate's list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TriggerKey {
    RightOption,
    RightControl,
    Fn,
    F13,
    F14,
    F15,
    F16,
    F17,
    F18,
    F19,
    F20,
}

/// `kVK_Function`: fn's key code on its flags-changed events.
pub const FN_KEY_CODE: u16 = 63;
/// The Globe key's code on some newer keyboards.
const GLOBE_KEY_CODE: u16 = 179;

const FLAG_SHIFT: u64 = 1 << 17;
const FLAG_CONTROL: u64 = 1 << 18;
const FLAG_ALTERNATE: u64 = 1 << 19;
const FLAG_COMMAND: u64 = 1 << 20;
/// `kCGEventFlagMaskSecondaryFn`.
const FLAG_FN: u64 = 1 << 23;
const STRONG: u64 = FLAG_SHIFT | FLAG_CONTROL | FLAG_ALTERNATE | FLAG_COMMAND;

impl TriggerKey {
    pub const ALL: [Self; 11] = [
        Self::RightOption,
        Self::RightControl,
        Self::Fn,
        Self::F13,
        Self::F14,
        Self::F15,
        Self::F16,
        Self::F17,
        Self::F18,
        Self::F19,
        Self::F20,
    ];

    /// The virtual key code (`kVK_*`) its events carry.
    pub const fn key_code(self) -> u16 {
        match self {
            Self::RightOption => 61,
            Self::RightControl => 62,
            Self::Fn => FN_KEY_CODE,
            Self::F13 => 105,
            Self::F14 => 107,
            Self::F15 => 113,
            Self::F16 => 106,
            Self::F17 => 64,
            Self::F18 => 79,
            Self::F19 => 80,
            Self::F20 => 90,
        }
    }

    /// As the config stores it (`dictateKeys`): `rightOption`, `fn`, `f18`.
    pub fn id(self) -> &'static str {
        match self {
            Self::RightOption => "rightOption",
            Self::RightControl => "rightControl",
            Self::Fn => "fn",
            Self::F13 => "f13",
            Self::F14 => "f14",
            Self::F15 => "f15",
            Self::F16 => "f16",
            Self::F17 => "f17",
            Self::F18 => "f18",
            Self::F19 => "f19",
            Self::F20 => "f20",
        }
    }

    /// As the bar and Settings name it: `Right ⌥`, `fn`, `F18`.
    pub fn label(self) -> &'static str {
        match self {
            Self::RightOption => "Right ⌥",
            Self::RightControl => "Right ⌃",
            Self::Fn => "fn",
            Self::F13 => "F13",
            Self::F14 => "F14",
            Self::F15 => "F15",
            Self::F16 => "F16",
            Self::F17 => "F17",
            Self::F18 => "F18",
            Self::F19 => "F19",
            Self::F20 => "F20",
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        let id = id.trim();
        Self::ALL.into_iter().find(|key| key.id() == id)
    }

    /// The key whose press Settings saw, by its key code.
    pub fn from_key_code(code: u16) -> Option<Self> {
        Self::ALL.into_iter().find(|key| key.key_code() == code)
    }

    /// The right-hand modifier it is, if it is one.
    pub fn side(self) -> Option<SideModifier> {
        match self {
            Self::RightOption => Some(SideModifier::RightOption),
            Self::RightControl => Some(SideModifier::RightControl),
            _ => None,
        }
    }

    /// A function key, pressed and released like any key (F13 to F20).
    pub fn is_function_key(self) -> bool {
        !matches!(self, Self::RightOption | Self::RightControl | Self::Fn)
    }
}

impl From<SideModifier> for TriggerKey {
    fn from(key: SideModifier) -> Self {
        match key {
            SideModifier::RightOption => Self::RightOption,
            SideModifier::RightControl => Self::RightControl,
        }
    }
}

/// Dictate's keys, in the order Settings shows them, and how a press of each works.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeyTrigger {
    keys: Vec<TriggerKey>,
    pub press: PressMode,
}

impl KeyTrigger {
    /// `keys` without repeats, in order. `None` for no key: the list is never empty.
    pub fn new(keys: impl IntoIterator<Item = TriggerKey>, press: PressMode) -> Option<Self> {
        let mut list = Vec::new();
        for key in keys {
            if !list.contains(&key) {
                list.push(key);
            }
        }
        (!list.is_empty()).then_some(Self { keys: list, press })
    }

    /// One key.
    pub fn one(key: TriggerKey, press: PressMode) -> Self {
        Self {
            keys: vec![key],
            press,
        }
    }

    pub fn keys(&self) -> &[TriggerKey] {
        &self.keys
    }

    /// `fn F20 F18`, as the menu bar and the tour name them.
    pub fn label(&self) -> String {
        self.keys
            .iter()
            .map(|key| key.label())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// What the key tap does with a key press or release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyVerdict {
    /// A key of the list: the front app never sees it.
    Swallow,
    /// fn's own key code: it goes on, and it is no other key (no chord).
    Ignore,
    /// Any other key: it goes on, and a held key of the list becomes a chord.
    Other,
}

/// One press under way of a key that is not a side modifier.
#[derive(Debug, Default)]
struct Press {
    down: bool,
    chorded: bool,
}

impl Press {
    fn down(&mut self, chorded: bool) -> Option<Edge> {
        if self.down {
            return None;
        }
        self.down = true;
        self.chorded = chorded;
        (!chorded).then_some(Edge::Down)
    }

    fn chord(&mut self) -> Option<Edge> {
        if !self.down || self.chorded {
            return None;
        }
        self.chorded = true;
        Some(Edge::Chord)
    }

    fn up(&mut self) -> Option<Edge> {
        if !self.down {
            return None;
        }
        let clean = !self.chorded;
        *self = Self::default();
        Some(Edge::Up { clean })
    }
}

#[derive(Debug)]
enum State {
    Side(SideModifier, Machine),
    Fn(Press),
    Function(u16, Press),
}

impl State {
    fn is_down(&self) -> bool {
        match self {
            Self::Side(_, machine) => machine.is_down(),
            Self::Fn(press) | Self::Function(_, press) => press.down,
        }
    }
}

/// One logical hold, folded in the same order as Esc and the bar's actions. The tap can
/// already be several events ahead when the UI handles Esc, so the controller owns this.
#[derive(Debug, Default)]
pub struct Hold {
    keys: Vec<TriggerKey>,
    /// Keys down before a pause, cancellation or finish can have missed their release.
    suspect: Vec<TriggerKey>,
    unclean: bool,
}

impl Hold {
    /// A pending or uncertain release cannot promise insertion in the bar.
    pub fn uncertain(&self) -> bool {
        self.unclean || !self.suspect.is_empty()
    }

    pub fn mark_suspect(&mut self) {
        self.suspect.append(&mut self.keys);
    }

    /// Fold the individual presses into one Down per press and one final Up. A real Up
    /// resolves an old press. If only uncertain presses remain, pause and forget them.
    /// A silent loss within one uninterrupted hold has no distinguishing event: F18 Down,
    /// F20 Down, F20 Up is also a legitimate nested hold.
    pub fn step(&mut self, edge: Edge) -> Option<Edge> {
        match edge {
            Edge::HoldDown { key, clean } => {
                self.unclean |= self.suspect.contains(&key);
                self.suspect.retain(|&old| old != key);
                if self.keys.contains(&key) {
                    self.unclean = true;
                    return None;
                }
                self.keys.push(key);
                self.unclean |= !clean;
                clean.then_some(Edge::Down)
            }
            Edge::HoldUp { key, clean, flags } => {
                self.keys.retain(|&held| held != key);
                self.suspect.retain(|&held| held != key);
                self.unclean |= !clean;
                // A right-side device bit identifies that modifier. Function keys have
                // no such bit. Their secondary-fn bit alone cannot confirm the globe key.
                if !self.keys.is_empty()
                    || self.suspect.iter().any(|held| {
                        held.side().is_some_and(|side| side.is_down(flags))
                            || (*held == TriggerKey::Fn
                                && !key.is_function_key()
                                && flags & FLAG_FN != 0)
                    })
                {
                    return None;
                }
                let clean = !self.unclean && self.suspect.is_empty();
                *self = Self::default();
                Some(Edge::Up { clean })
            }
            Edge::Chord if !self.suspect.is_empty() => {
                // An old modifier can chord with the new key. That must never discard
                // this dictation, even when the function key itself carries the fn bit.
                self.unclean = true;
                None
            }
            Edge::Up { .. } => {
                // A gap or a change of trigger ends every key at once.
                *self = Self::default();
                Some(edge)
            }
            _ => Some(edge),
        }
    }
}

/// Read the configured keys and pending release together for the recording bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortcutHint {
    pub trigger: KeyTrigger,
    pub release_uncertain: bool,
}

/// Each tap stands alone. In hold mode keep each key's identity for `Hold`.
#[derive(Debug)]
pub struct Listener {
    trigger: KeyTrigger,
    states: Vec<State>,
    /// After a gap even the next hold is uncertain.
    unclean: bool,
    /// The UI lost part of this press. Keep tracking its keys, emitting nothing until all are up.
    discarded: bool,
}

impl Listener {
    pub fn new(trigger: KeyTrigger) -> Self {
        let states: Vec<State> = trigger
            .keys()
            .iter()
            .map(|&key| match key.side() {
                Some(side) => State::Side(side, Machine::default()),
                None if key == TriggerKey::Fn => State::Fn(Press::default()),
                None => State::Function(key.key_code(), Press::default()),
            })
            .collect();
        Self {
            trigger,
            states,
            unclean: false,
            discarded: false,
        }
    }

    pub fn trigger(&self) -> &KeyTrigger {
        &self.trigger
    }

    pub fn shortcut_hint(&self) -> ShortcutHint {
        ShortcutHint {
            trigger: self.trigger.clone(),
            // A missed release can invalidate the next hold even after the
            // controller consumed the gap and the user clicked Resume.
            release_uncertain: self.unclean || self.discarded,
        }
    }

    /// After UI overflow an outstanding Up cannot toggle, and a second key cannot
    /// insert while the first is still held. A real gap or replacement also ends the press.
    pub(super) fn discard_current_press(&mut self) {
        self.discarded = self.states.iter().any(State::is_down);
    }

    /// The tap went away. There may never be another event to end the hold.
    pub fn note_gap(&mut self) -> Vec<Edge> {
        if self.trigger.press == PressMode::Hold || self.discarded {
            self.let_go()
        } else {
            Vec::new()
        }
    }

    /// Forgets every press, as when the registry stops answering. A hold under way ends here,
    /// unclean. A key of it can still be down, so the next hold is unclean too.
    pub fn let_go(&mut self) -> Vec<Edge> {
        let held = self.trigger.press == PressMode::Hold && self.states.iter().any(State::is_down);
        // Overflow already supplied its release.
        let release = held && !self.discarded;
        let unclean = self.unclean || held;
        *self = Self::new(self.trigger.clone());
        self.unclean = unclean;
        release.then_some(Edge::Up { clean: false })
            .into_iter()
            .collect()
    }

    /// The listener for `trigger` in place of this one, and what ends the hold under way.
    pub fn replace(&mut self, trigger: KeyTrigger) -> Vec<Edge> {
        let edges = self.let_go();
        let unclean = self.unclean;
        *self = Self::new(trigger);
        self.unclean = unclean;
        edges
    }

    fn report(&mut self, edges: Vec<(TriggerKey, Edge)>, flags: u64) -> Vec<Edge> {
        if self.discarded {
            self.discard_current_press();
            return Vec::new();
        }
        let mut out = Vec::with_capacity(edges.len());
        for (key, edge) in edges {
            out.push(match (self.trigger.press, edge) {
                (PressMode::Hold, Edge::Down) => Edge::HoldDown { key, clean: true },
                (PressMode::Hold, Edge::Up { clean }) => Edge::HoldUp {
                    key,
                    clean: !std::mem::take(&mut self.unclean) && clean,
                    flags,
                },
                _ => edge,
            });
        }
        out
    }

    /// A flags-changed event: `code` is the modifier that changed, `flags` the flags now.
    pub fn flags_changed(&mut self, code: u16, flags: u64) -> Vec<Edge> {
        let mut edges = Vec::new();
        for (&trigger, state) in self.trigger.keys().iter().zip(&mut self.states) {
            let was_down = state.is_down();
            let edge = match state {
                State::Side(key, machine) => machine.flags_changed(*key, code, flags),
                State::Fn(press) => {
                    let fn_down = flags & FLAG_FN != 0;
                    if (code == FN_KEY_CODE || code == GLOBE_KEY_CODE) && fn_down {
                        press.down(flags & STRONG != 0)
                    } else if press.down && !fn_down {
                        // fn's release, or a release that was never seen: unclean then.
                        if code != FN_KEY_CODE && code != GLOBE_KEY_CODE {
                            press.chorded = true;
                        }
                        press.up()
                    } else if flags & STRONG != 0 {
                        press.chord()
                    } else {
                        None
                    }
                }
                // A modifier going down while F18 is held changes nothing: F18 is no modifier.
                State::Function(..) => None,
            };
            if let Some(edge) = edge {
                edges.push((trigger, edge));
            } else if self.trigger.press == PressMode::Hold && !was_down && state.is_down() {
                edges.push((
                    trigger,
                    Edge::HoldDown {
                        key: trigger,
                        clean: false,
                    },
                ));
            }
        }
        if self.trigger.press == PressMode::Hold {
            // A single event may also reveal a missing release. Join the new press
            // before reporting the loss, regardless of the order in Settings.
            edges.sort_by_key(|(_, edge)| matches!(edge, Edge::Up { .. }));
        }
        self.report(edges, flags)
    }

    /// A key press (`down`) or release. `repeat`: the key is held and repeating. `cancel`: it
    /// is the cancel key (Esc), which pauses a dictation and is no chord.
    pub fn key(
        &mut self,
        code: u16,
        flags: u64,
        down: bool,
        repeat: bool,
        cancel: bool,
    ) -> (KeyVerdict, Vec<Edge>) {
        if code == FN_KEY_CODE || code == GLOBE_KEY_CODE {
            return (KeyVerdict::Ignore, Vec::new());
        }
        let mut edges = Vec::new();
        let mut verdict = KeyVerdict::Other;
        for (&key, state) in self.trigger.keys().iter().zip(&mut self.states) {
            match state {
                State::Function(own, press) if *own == code => {
                    if down {
                        // Held: the repeats are the same press. With ⌘⌃⌥⇧ it is the app's key.
                        if press.down && (repeat || self.trigger.press == PressMode::Tap) {
                            verdict = KeyVerdict::Swallow;
                        } else if !repeat && flags & STRONG == 0 {
                            // A fresh Down after a missed Up must reach the controller.
                            verdict = KeyVerdict::Swallow;
                            press.down = true;
                            edges.push((key, Edge::Down));
                        } else if press.down {
                            // The prior Up was lost. The modified key belongs to the app.
                            press.down = false;
                            edges.push((key, Edge::Up { clean: false }));
                        }
                    } else if press.down {
                        verdict = KeyVerdict::Swallow;
                        edges.extend(press.up().map(|e| (key, e)));
                    }
                }
                _ => {}
            }
        }
        if self.trigger.press == PressMode::Hold && verdict == KeyVerdict::Swallow {
            // Reconcile overlapping triggers only. An unrelated letter or Esc still
            // follows its own chord or cancel rule. Report a missing modifier after
            // this Down but before a stale modifier can chord with the new press.
            for (&key, state) in self.trigger.keys().iter().zip(&mut self.states) {
                match state {
                    State::Side(side, machine) if machine.is_down() && !side.is_down(flags) => {
                        *machine = Machine::default();
                    }
                    State::Fn(press) if press.down && flags & FLAG_FN == 0 => {
                        *press = Press::default();
                    }
                    _ => continue,
                }
                edges.push((key, Edge::Up { clean: false }));
            }
        }
        let mut edges = self.report(edges, flags);
        // Any key but the cancel key that goes down while fn or Right ⌥ is held (F18 included,
        // but not its repeats) makes that press a chord.
        if down && !cancel && (verdict == KeyVerdict::Other || !repeat) {
            edges.extend(self.chord_presses());
        }
        (verdict, edges)
    }

    /// A click, a system key (media, brightness) or a key press the key tap hands on: a held
    /// modifier key of the list was a chord. Function keys are never chords.
    pub fn other_input(&mut self) -> Vec<Edge> {
        self.chord_presses()
    }

    fn chord_presses(&mut self) -> Vec<Edge> {
        if self.discarded {
            return Vec::new();
        }
        let mut edges = Vec::new();
        for state in &mut self.states {
            let edge = match state {
                State::Side(_, machine) => machine.other_input(),
                State::Fn(press) => press.chord(),
                State::Function(..) => None,
            };
            edges.extend(edge);
        }
        edges
    }

    /// The right-hand modifier of the list that is down now, if any (the cancel key's rule).
    pub fn held_side(&self) -> Option<SideModifier> {
        self.states.iter().find_map(|state| match state {
            State::Side(key, machine) if machine.is_down() => Some(*key),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UP: Edge = Edge::Up { clean: true };
    const CHORDED: Edge = Edge::Up { clean: false };
    const F18: u16 = 79;
    const F20: u16 = 90;
    const UP_ARROW: u16 = 126;
    const RIGHT_OPTION: u64 = FLAG_ALTERNATE | 0x40;

    /// Ford's list from Transcriber: fn, F20 and F18.
    fn ford() -> Listener {
        let keys = [TriggerKey::Fn, TriggerKey::F20, TriggerKey::F18];
        Listener::new(KeyTrigger::new(keys, PressMode::Tap).unwrap())
    }

    /// One whole press of a function key, with the repeats a held key sends.
    fn press_function_key(
        l: &mut Listener,
        code: u16,
        repeats: usize,
    ) -> Vec<(KeyVerdict, Vec<Edge>)> {
        let mut out = vec![l.key(code, 0, true, false, false)];
        for _ in 0..repeats {
            out.push(l.key(code, 0, true, true, false));
        }
        out.push(l.key(code, 0, false, false, false));
        out
    }

    #[test]
    fn each_function_key_of_the_list_is_one_swallowed_press_however_long_it_repeats() {
        let mut l = ford();
        for code in [F20, F18] {
            let events = press_function_key(&mut l, code, 3);
            assert!(
                events
                    .iter()
                    .all(|(verdict, _)| *verdict == KeyVerdict::Swallow)
            );
            let edges: Vec<Edge> = events.into_iter().flat_map(|(_, e)| e).collect();
            assert_eq!(edges, [Edge::Down, UP]);
        }
    }

    #[test]
    fn a_tap_of_fn_alone_is_one_press_even_with_a_key_event_of_its_own() {
        let mut l = ford();
        assert_eq!(l.flags_changed(63, FLAG_FN), [Edge::Down]);
        // Some keyboards also send fn's key code as a key press: no second press, no chord.
        assert_eq!(
            l.key(63, FLAG_FN, true, false, false),
            (KeyVerdict::Ignore, vec![])
        );
        assert_eq!(
            l.key(63, FLAG_FN, false, false, false),
            (KeyVerdict::Ignore, vec![])
        );
        assert_eq!(l.flags_changed(63, 0), [UP]);
        assert_eq!(l.flags_changed(63, 0), []);
    }

    #[test]
    fn fn_held_with_another_key_or_a_media_key_is_a_chord_and_never_a_tap() {
        let mut l = ford();
        // fn + ↑ (Page Up): the arrow goes on to the app.
        assert_eq!(l.flags_changed(63, FLAG_FN), [Edge::Down]);
        assert_eq!(
            l.key(UP_ARROW, FLAG_FN, true, false, false),
            (KeyVerdict::Other, vec![Edge::Chord])
        );
        assert_eq!(
            l.key(UP_ARROW, FLAG_FN, false, false, false),
            (KeyVerdict::Other, vec![])
        );
        assert_eq!(l.flags_changed(63, 0), [CHORDED]);
        // fn + brightness: a system-defined event, no key press.
        assert_eq!(l.flags_changed(63, FLAG_FN), [Edge::Down]);
        assert_eq!(l.other_input(), [Edge::Chord]);
        assert_eq!(l.flags_changed(63, 0), [CHORDED]);
        // ⌃ joins fn.
        assert_eq!(l.flags_changed(63, FLAG_FN), [Edge::Down]);
        assert_eq!(l.flags_changed(59, FLAG_FN | FLAG_CONTROL), [Edge::Chord]);
        assert_eq!(l.flags_changed(63, FLAG_CONTROL), [CHORDED]);
    }

    #[test]
    fn an_arrow_s_fn_flag_is_not_a_press_of_fn() {
        let mut l = ford();
        assert_eq!(
            l.key(UP_ARROW, FLAG_FN, true, false, false),
            (KeyVerdict::Other, vec![])
        );
        assert_eq!(
            l.key(UP_ARROW, FLAG_FN, false, false, false),
            (KeyVerdict::Other, vec![])
        );
        // ⇧ goes down and up with no fn: nothing.
        assert_eq!(l.flags_changed(56, FLAG_SHIFT), []);
        assert_eq!(l.flags_changed(56, 0), []);
    }

    #[test]
    fn a_function_key_with_a_modifier_held_is_the_app_s_key() {
        let mut l = ford();
        assert_eq!(
            l.key(F18, FLAG_COMMAND, true, false, false),
            (KeyVerdict::Other, vec![])
        );
        assert_eq!(
            l.key(F18, FLAG_COMMAND, false, false, false),
            (KeyVerdict::Other, vec![])
        );
    }

    #[test]
    fn a_key_not_in_the_list_does_nothing_and_reaches_the_app() {
        let keys = [TriggerKey::F20];
        let mut l = Listener::new(KeyTrigger::new(keys, PressMode::Tap).unwrap());
        assert_eq!(
            l.key(F18, 0, true, false, false),
            (KeyVerdict::Other, vec![])
        );
        assert_eq!(
            l.key(F18, 0, false, false, false),
            (KeyVerdict::Other, vec![])
        );
        assert_eq!(l.flags_changed(63, FLAG_FN), []);
        assert_eq!(l.flags_changed(61, RIGHT_OPTION), []);
        assert_eq!(l.held_side(), None);
    }

    #[test]
    fn right_option_in_a_list_keeps_its_chord_and_cancel_rules() {
        let keys = [TriggerKey::RightOption, TriggerKey::F18];
        let mut l = Listener::new(KeyTrigger::new(keys, PressMode::Hold).unwrap());
        assert_eq!(
            l.flags_changed(61, RIGHT_OPTION),
            [Edge::HoldDown { key: TriggerKey::RightOption, clean: true }]
        );
        assert_eq!(l.held_side(), Some(SideModifier::RightOption));
        // Esc, the cancel key, is no chord: it pauses the dictation instead.
        assert_eq!(l.key(53, RIGHT_OPTION, true, false, true), (KeyVerdict::Other, vec![]));
        // Right ⌥ + E is an é: a chord.
        assert_eq!(
            l.key(14, RIGHT_OPTION, true, false, false),
            (KeyVerdict::Other, vec![Edge::Chord])
        );
        assert_eq!(
            l.flags_changed(61, 0),
            [Edge::HoldUp { key: TriggerKey::RightOption, clean: false, flags: 0 }]
        );
    }

    #[test]
    fn a_modifier_release_waits_for_both_other_keys_in_the_hold() {
        let keys = [TriggerKey::F18, TriggerKey::F20, TriggerKey::RightOption, TriggerKey::F13];
        let mut l = Listener::new(KeyTrigger::new(keys, PressMode::Hold).unwrap());
        let mut hold = Hold::default();
        let mut step = |events: Vec<Edge>| {
            events.into_iter().filter_map(|edge| hold.step(edge)).collect::<Vec<_>>()
        };
        assert_eq!(step(l.key(F18, 0, true, false, false).1), [Edge::Down]);
        assert_eq!(step(l.key(F20, 0, true, false, false).1), [Edge::Down]);
        assert_eq!(step(l.flags_changed(61, RIGHT_OPTION)), [Edge::Down]);
        assert_eq!(step(l.flags_changed(61, 0)), []);
        assert_eq!(step(l.key(F18, 0, false, false, false).1), []);
        assert_eq!(step(l.key(F20, 0, false, false, false).1), [UP]);
    }

    #[test]
    fn another_modifier_down_reveals_a_lost_release_in_either_list_order() {
        let option = TriggerKey::RightOption;
        let control = TriggerKey::RightControl;
        for keys in [[option, control], [control, option]] {
            let mut l = Listener::new(KeyTrigger::new(keys, PressMode::Hold).unwrap());
            let mut hold = Hold::default();
            let start = l.flags_changed(61, RIGHT_OPTION);
            assert_eq!(start.len(), 1);
            assert_eq!(hold.step(start[0]), Some(Edge::Down));
            hold.mark_suspect();
            let mut events = l.flags_changed(62, FLAG_CONTROL | 0x2000);
            events.extend(l.flags_changed(62, 0));
            let edges: Vec<_> = events.into_iter().filter_map(|edge| hold.step(edge)).collect();
            assert_eq!(edges, [Edge::Down, CHORDED]);
        }
    }

    #[test]
    fn a_function_key_release_checks_the_right_modifier_bit_on_that_event() {
        for (flags, expected) in
            [(RIGHT_OPTION, UP), (RIGHT_OPTION | FLAG_SHIFT, CHORDED), (0, CHORDED)]
        {
            let keys = [TriggerKey::F18, TriggerKey::RightOption];
            let mut l = Listener::new(KeyTrigger::new(keys, PressMode::Hold).unwrap());
            let mut hold = Hold::default();
            let mut step = |events: Vec<Edge>| {
                events.into_iter().filter_map(|edge| hold.step(edge)).collect::<Vec<_>>()
            };
            assert_eq!(step(l.key(F18, 0, true, false, false).1), [Edge::Down]);
            let modifier = l.flags_changed(61, RIGHT_OPTION | (flags & FLAG_SHIFT));
            let joined = step(modifier);
            if flags & FLAG_SHIFT != 0 {
                assert!(joined.is_empty(), "the chord starts nothing");
            } else {
                assert_eq!(joined, [Edge::Down]);
            }
            let release = step(l.key(F18, flags, false, false, false).1);
            if flags == 0 {
                // No right-side bit: the release was lost. No further input is needed.
                assert_eq!(release, [CHORDED]);
                assert_eq!(l.held_side(), None);
            } else {
                assert!(release.is_empty());
                assert_eq!(step(l.flags_changed(61, 0)), [expected]);
            }
        }
    }

    #[test]
    fn a_modified_press_after_a_lost_release_still_belongs_to_the_app() {
        let mut l = Listener::new(KeyTrigger::one(TriggerKey::F18, PressMode::Hold));
        let mut hold = Hold::default();
        let down = l.key(F18, 0, true, false, false).1;
        assert_eq!(hold.step(down[0]), Some(Edge::Down));
        hold.mark_suspect();
        let (verdict, edges) = l.key(F18, FLAG_CONTROL, true, false, false);
        assert_eq!(verdict, KeyVerdict::Other);
        assert_eq!(edges.len(), 1);
        assert_eq!(hold.step(edges[0]), Some(CHORDED));
        assert_eq!(l.key(F18, 0, false, false, false), (KeyVerdict::Other, vec![]));
    }

    #[test]
    fn a_list_drops_repeats_and_is_never_empty() {
        let keys = [TriggerKey::F18, TriggerKey::Fn, TriggerKey::F18];
        let trigger = KeyTrigger::new(keys, PressMode::Tap).unwrap();
        assert_eq!(trigger.keys(), [TriggerKey::F18, TriggerKey::Fn]);
        assert_eq!(trigger.label(), "F18 fn");
        assert_eq!(KeyTrigger::new([], PressMode::Tap), None);
    }
}
