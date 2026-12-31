//! What a press of the Dictate key, the cancel key or a button on the bar does to the dictation.
//! The pause and cancel rule is the one bar's (`crate::pause::Session`): the first Esc pauses,
//! the next one cancels at any delay, and the mode's key resumes. This only adds the key's own
//! rule:
//!
//! - Tap (the default): a clean tap starts a dictation, the next inserts it, and a tap while
//!   paused resumes. A tap is the key alone, down and up: Right Option + E stays an é.
//! - Hold (`"dictateMode": "hold"`): down starts (or resumes), up inserts. A key or a click
//!   while held makes it a chord: the dictation that press started is dropped. More keys of the
//!   list held at once are one hold, up when the last one is (`shared::hotkeys::trigger`).
//!   After the release nothing listens: a hold that a chord or Esc was part of pauses.
//!
//! A dictation can also start with no press (`begin`: Capture's new thread). Then the next tap
//! inserts it in tap mode; in hold mode the next press and release of the key inserts it.
//!
//! The cancel key is no chord, in either mode, even with the Dictate key held (Right ⌃ + Esc).
//! Esc pressed during a press of the key spends that press: Esc pauses, and letting go of the
//! key then neither inserts (hold) nor resumes (tap), and a key or a click before the release
//! drops and resumes nothing. The next press of the key resumes, and a second Esc cancels.
//! Another key of the list resumes too, with the first still held: then the hold goes on, and
//! its last release inserts if the first release was seen. If only a key from before Esc,
//! Finish or Cancel remains and the event cannot confirm it, pause without inserting. A new
//! press resumes. A late release alone never resumes or inserts.

use crate::pause::{Change, Session};
use crate::shared::hotkeys::modifier::{Edge, PressMode};
use crate::shared::hotkeys::trigger::Hold;

/// Where the dictation is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Listening,
    Paused,
    /// The words are being transcribed and inserted.
    Working,
}

/// What the coordinator does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    None,
    /// Open the microphone and show the bar.
    Start,
    /// Stop feeding speech; the bar says Paused.
    Pause,
    /// Feed speech again.
    Resume,
    /// Stop the microphone, transcribe and insert.
    Finish,
    /// Stop the microphone and drop what it heard.
    Cancel,
}

/// What the bar can promise about a hold while listening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldFinish {
    PressAndRelease,
    ReleaseLast,
    ButtonOnly,
}

/// One dictation at a time. Every time is milliseconds on the dictation's own clock.
#[derive(Debug, Default)]
pub struct Controller {
    /// The pause rule's state, while listening or paused.
    session: Option<Session>,
    working: bool,
    tap_armed: bool,
    /// The press under way started the dictation (hold mode: a chord drops it).
    started_by_press: bool,
    /// The press under way resumed it (hold mode: a chord pauses it again).
    resumed_by_press: bool,
    /// The cancel key went down since the key's last Down: its release does nothing.
    cancelled_in_press: bool,
    /// The dictation started with no press of the key (`begin`), and no press has taken it yet.
    begun_without_key: bool,
    /// Hold mode: the key went down on this dictation, and its release has not come.
    held: bool,
    /// A chord can leave the session listening until the final unclean release.
    chorded: bool,
    /// The keys that can keep this hold listening, in input queue order.
    hold_keys: Hold,
}

impl Controller {
    pub fn phase(&self) -> Phase {
        match &self.session {
            Some(session) if session.is_paused() => Phase::Paused,
            Some(_) => Phase::Listening,
            None if self.working => Phase::Working,
            None => Phase::Idle,
        }
    }

    pub fn hold_finish(&self) -> HoldFinish {
        if self.hold_keys.uncertain() || self.chorded || (self.held && self.cancelled_in_press) {
            HoldFinish::ButtonOnly
        } else if self.held {
            HoldFinish::ReleaseLast
        } else {
            HoldFinish::PressAndRelease
        }
    }

    /// How long it has been paused in all at `now_ms`: the bar's timer stands still.
    #[cfg(test)]
    pub fn paused_ms(&self, now_ms: u64) -> u64 {
        self.session.as_ref().map_or(0, |s| s.paused_ms(now_ms))
    }

    /// An edge of the Dictate key (`shared::hotkeys::modifier`).
    pub fn key(&mut self, edge: Edge, mode: PressMode, now_ms: u64) -> Command {
        match mode {
            PressMode::Tap => {
                self.held = false;
                match edge {
                    Edge::Down => {
                        self.tap_armed = true;
                        self.cancelled_in_press = false;
                    }
                    Edge::Up { clean } => {
                        let spent = std::mem::take(&mut self.cancelled_in_press);
                        if std::mem::take(&mut self.tap_armed) && clean && !spent {
                            return self.tap(now_ms);
                        }
                    }
                    Edge::Chord => self.tap_armed = false,
                    Edge::HoldDown { .. } | Edge::HoldUp { .. } => {}
                }
                Command::None
            }
            PressMode::Hold => self.hold(edge, now_ms),
        }
    }

    fn tap(&mut self, now_ms: u64) -> Command {
        match self.phase() {
            Phase::Idle => self.start(),
            Phase::Listening => self.finish(),
            Phase::Paused => self.resume(now_ms),
            Phase::Working => Command::None,
        }
    }

    fn hold(&mut self, edge: Edge, now_ms: u64) -> Command {
        let Some(edge) = self.hold_keys.step(edge) else {
            return Command::None;
        };
        match edge {
            Edge::Chord => self.chorded = true,
            Edge::Up { .. } => self.chorded = false,
            _ => {}
        }
        match edge {
            Edge::HoldDown { .. } | Edge::HoldUp { .. } => unreachable!("unfolded hold"),
            Edge::Down => {
                // Another key of the list joins a hold: what Esc spent stays spent, unless this
                // key resumes it.
                let joins = std::mem::replace(&mut self.held, true);
                if !joins || self.phase() != Phase::Listening {
                    self.cancelled_in_press = false;
                }
                self.started_by_press = false;
                self.resumed_by_press = false;
                let begun_without_key = std::mem::take(&mut self.begun_without_key);
                match self.phase() {
                    Phase::Idle => {
                        self.started_by_press = true;
                        self.start()
                    }
                    Phase::Paused => {
                        self.resumed_by_press = true;
                        self.resume(now_ms)
                    }
                    // A dictation that started with no press: this press takes it, so its
                    // release inserts (a chord pauses it).
                    Phase::Listening if begun_without_key => {
                        self.resumed_by_press = true;
                        Command::None
                    }
                    Phase::Listening | Phase::Working => Command::None,
                }
            }
            Edge::Chord => {
                if std::mem::take(&mut self.started_by_press) {
                    self.cancel()
                } else if std::mem::take(&mut self.resumed_by_press)
                    && self.phase() == Phase::Listening
                {
                    self.toggle_pause(now_ms)
                } else {
                    Command::None
                }
            }
            Edge::Up { clean } => {
                self.started_by_press = false;
                self.resumed_by_press = false;
                let spent = std::mem::take(&mut self.cancelled_in_press);
                // A dictation that started on its own during the hold goes on.
                if !std::mem::take(&mut self.held) || self.phase() != Phase::Listening {
                    Command::None
                } else if clean && !spent {
                    self.finish()
                } else {
                    self.toggle_pause(now_ms)
                }
            }
        }
    }

    fn start(&mut self) -> Command {
        self.session = Some(Session::default());
        self.begun_without_key = false;
        Command::Start
    }

    /// Starts a dictation with no press of the key (Capture's new thread), only when none
    /// runs: listening, paused or working, it does nothing.
    pub fn begin(&mut self) -> Command {
        if self.phase() != Phase::Idle {
            return Command::None;
        }
        self.started_by_press = false;
        self.resumed_by_press = false;
        self.held = false;
        self.hold_keys.mark_suspect();
        let command = self.start();
        self.begun_without_key = true;
        command
    }

    /// Transfer only the controls. The take and all earlier words stay owned by the caller.
    pub fn leave_bar(&mut self) {
        debug_assert_ne!(self.phase(), Phase::Working);
        *self = Self::default();
    }

    /// Returning does not start a second microphone. An Esc echo or an Up left over
    /// from the previous mode must not discard, insert or resume these words.
    pub fn return_to_bar(&mut self, paused: bool, now_ms: u64) {
        self.leave_bar();
        self.begin();
        if paused {
            self.cancel_key(now_ms);
        }
    }

    /// Once a hold contains speech, a chord may pause it but cannot discard it.
    pub fn protect_hold(&mut self) {
        if self.started_by_press {
            self.started_by_press = false;
            self.resumed_by_press = true;
        }
    }

    fn resume(&mut self, now_ms: u64) -> Command {
        self.apply(|s| s.resume(now_ms))
    }

    /// The cancel key went down: it pauses a running dictation and cancels a paused one
    /// (`pause::Session::press`).
    pub fn cancel_key(&mut self, now_ms: u64) -> Command {
        self.cancelled_in_press = true;
        let command = self.apply(|s| s.press(now_ms));
        if command == Command::None {
            // Even a debounced Esc spends the press.
            self.hold_keys.mark_suspect();
        } else if command == Command::Pause {
            // Esc spent the press: a chord in it acts on nothing.
            self.started_by_press = false;
            self.resumed_by_press = false;
        }
        command
    }

    /// The bar's Pause or Resume button.
    pub fn toggle_pause(&mut self, now_ms: u64) -> Command {
        self.apply(|s| s.toggle(now_ms))
    }

    /// The bar's Cancel button.
    pub fn cancel(&mut self) -> Command {
        self.apply(Session::cancel)
    }

    /// The bar's Finish button, or the key: what was heard goes in, paused or not.
    pub fn finish(&mut self) -> Command {
        match self.session.as_mut().map(Session::finish) {
            Some(Some(_)) => {
                self.session = None;
                self.hold_keys.mark_suspect();
                self.working = true;
                Command::Finish
            }
            _ => Command::None,
        }
    }

    /// The words went in, or the dictation failed: the next press starts a new one.
    pub fn done(&mut self) {
        self.hold_keys.mark_suspect();
        self.working = false;
    }

    fn apply(&mut self, change: impl FnOnce(&mut Session) -> Change) -> Command {
        let Some(session) = self.session.as_mut() else {
            return Command::None;
        };
        match change(session) {
            Change::None => Command::None,
            Change::Paused => {
                self.hold_keys.mark_suspect();
                Command::Pause
            }
            Change::Resumed => Command::Resume,
            Change::Cancelled => {
                self.hold_keys.mark_suspect();
                self.session = None;
                self.started_by_press = false;
                self.resumed_by_press = false;
                Command::Cancel
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::hotkeys::trigger::{KeyTrigger, Listener, TriggerKey};

    const TAP: Edge = Edge::Up { clean: true };
    const CHORDED: Edge = Edge::Up { clean: false };

    fn tap(c: &mut Controller, now_ms: u64) -> Command {
        assert_eq!(c.key(Edge::Down, PressMode::Tap, now_ms), Command::None);
        c.key(TAP, PressMode::Tap, now_ms + 80)
    }

    #[test]
    fn a_tap_starts_and_the_next_tap_inserts() {
        let mut c = Controller::default();
        assert_eq!(c.phase(), Phase::Idle);
        assert_eq!(tap(&mut c, 0), Command::Start);
        assert_eq!(c.phase(), Phase::Listening);
        assert_eq!(tap(&mut c, 4_000), Command::Finish);
        assert_eq!(c.phase(), Phase::Working);
        // A tap while the words are worked on does nothing.
        assert_eq!(tap(&mut c, 4_500), Command::None);
        c.done();
        assert_eq!(c.phase(), Phase::Idle);
        assert_eq!(tap(&mut c, 9_000), Command::Start);
    }

    #[test]
    fn right_option_with_a_letter_starts_nothing_in_tap_mode() {
        let mut c = Controller::default();
        assert_eq!(c.key(Edge::Down, PressMode::Tap, 0), Command::None);
        assert_eq!(c.key(Edge::Chord, PressMode::Tap, 30), Command::None);
        assert_eq!(c.key(CHORDED, PressMode::Tap, 90), Command::None);
        assert_eq!(c.phase(), Phase::Idle);
    }

    #[test]
    fn hold_talks_while_down_and_inserts_on_release() {
        let mut c = Controller::default();
        assert_eq!(c.key(Edge::Down, PressMode::Hold, 0), Command::Start);
        assert_eq!(c.phase(), Phase::Listening);
        assert_eq!(c.key(TAP, PressMode::Hold, 3_000), Command::Finish);
        assert_eq!(c.phase(), Phase::Working);
        c.done();
        // A chord drops the dictation its press started, and its release does nothing.
        assert_eq!(c.key(Edge::Down, PressMode::Hold, 5_000), Command::Start);
        assert_eq!(c.key(Edge::Chord, PressMode::Hold, 5_050), Command::Cancel);
        assert_eq!(c.key(CHORDED, PressMode::Hold, 5_100), Command::None);
        assert_eq!(c.phase(), Phase::Idle);
    }

    #[test]
    fn esc_pauses_the_key_resumes_and_a_second_esc_cancels() {
        let mut c = Controller::default();
        tap(&mut c, 0);
        assert_eq!(c.cancel_key(2_000), Command::Pause);
        assert_eq!(c.phase(), Phase::Paused);
        // The same press seen twice (the key tap and the bar) pauses once.
        assert_eq!(c.cancel_key(2_010), Command::None);
        assert_eq!(c.paused_ms(5_000), 3_000, "the timer stands still");
        assert_eq!(tap(&mut c, 5_000), Command::Resume);
        assert_eq!(c.phase(), Phase::Listening);
        // After a resume Esc pauses again, and the next Esc cancels at any delay.
        assert_eq!(c.cancel_key(6_000), Command::Pause);
        assert_eq!(c.cancel_key(60_000), Command::Cancel);
        assert_eq!(c.phase(), Phase::Idle);
        assert_eq!(c.cancel_key(61_000), Command::None, "nothing left to cancel");
        // A cancelled dictation is never worked on: the next tap starts a new one.
        assert_eq!(tap(&mut c, 62_000), Command::Start);
    }

    #[test]
    fn hold_mode_resumes_on_the_next_press_and_esc_during_a_hold_keeps_it_paused() {
        let mut c = Controller::default();
        assert_eq!(c.key(Edge::Down, PressMode::Hold, 0), Command::Start);
        assert_eq!(c.cancel_key(1_000), Command::Pause);
        // Letting go while paused inserts nothing.
        assert_eq!(c.key(TAP, PressMode::Hold, 1_500), Command::None);
        assert_eq!(c.phase(), Phase::Paused);
        assert_eq!(c.key(Edge::Down, PressMode::Hold, 4_000), Command::Resume);
        // A chord on the resuming press pauses it again rather than dropping it.
        assert_eq!(c.key(Edge::Chord, PressMode::Hold, 4_050), Command::Pause);
        assert_eq!(c.key(CHORDED, PressMode::Hold, 4_100), Command::None);
        assert_eq!(c.key(Edge::Down, PressMode::Hold, 6_000), Command::Resume);
        assert_eq!(c.key(TAP, PressMode::Hold, 9_000), Command::Finish);
    }

    /// Right ⌃ (Parley Dev) or Right ⌥ held, then Esc: the first Esc pauses, letting go keeps
    /// it paused, the key resumes, and a second Esc cancels. One pause rule in both modes.
    #[test]
    fn esc_while_the_key_is_held_pauses_and_the_release_keeps_it_paused() {
        for mode in [PressMode::Hold, PressMode::Tap] {
            let mut c = Controller::default();
            if mode == PressMode::Tap {
                tap(&mut c, 0);
                assert_eq!(c.key(Edge::Down, mode, 1_000), Command::None);
            } else {
                assert_eq!(c.key(Edge::Down, mode, 0), Command::Start);
            }
            assert_eq!(c.cancel_key(2_000), Command::Pause, "{mode:?}");
            assert_eq!(c.key(TAP, mode, 2_300), Command::None, "{mode:?}: no insert, no resume");
            assert_eq!(c.phase(), Phase::Paused);
            let resumed = match mode {
                PressMode::Hold => c.key(Edge::Down, mode, 4_000),
                PressMode::Tap => tap(&mut c, 4_000),
            };
            assert_eq!(resumed, Command::Resume, "{mode:?}");
            assert_eq!(c.cancel_key(5_000), Command::Pause);
            assert_eq!(c.cancel_key(9_000), Command::Cancel, "{mode:?}: a second Esc cancels");
            assert_eq!(c.key(TAP, mode, 9_200), Command::None);
            assert_eq!(c.phase(), Phase::Idle);
        }
    }

    #[test]
    fn a_dictation_begun_with_no_press_is_inserted_by_the_next_tap_or_hold() {
        let mut c = Controller::default();
        assert_eq!(c.begin(), Command::Start);
        assert_eq!(c.phase(), Phase::Listening);
        assert_eq!(c.begin(), Command::None, "one dictation at a time");
        assert_eq!(tap(&mut c, 3_000), Command::Finish);
        assert_eq!(c.begin(), Command::None, "not while the words are worked on");
        c.done();

        // Hold mode: the next press and release inserts it.
        assert_eq!(c.begin(), Command::Start);
        assert_eq!(c.key(Edge::Down, PressMode::Hold, 2_000), Command::None);
        assert_eq!(c.phase(), Phase::Listening);
        assert_eq!(c.key(TAP, PressMode::Hold, 2_200), Command::Finish);
        c.done();

        // Esc pauses it, a second Esc cancels: the one pause rule.
        assert_eq!(c.begin(), Command::Start);
        assert_eq!(c.cancel_key(1_000), Command::Pause);
        assert_eq!(c.cancel_key(1_500), Command::Cancel);
        assert_eq!(c.phase(), Phase::Idle);

        // A chord on the press that took it pauses it rather than dropping it.
        assert_eq!(c.begin(), Command::Start);
        assert_eq!(c.key(Edge::Down, PressMode::Hold, 2_000), Command::None);
        assert_eq!(c.key(Edge::Chord, PressMode::Hold, 2_050), Command::Pause);
        assert_eq!(c.key(CHORDED, PressMode::Hold, 2_100), Command::None);
        assert_eq!(c.phase(), Phase::Paused);
    }

    #[test]
    fn the_bar_buttons_pause_resume_finish_and_cancel() {
        let mut c = Controller::default();
        assert_eq!(c.toggle_pause(0), Command::None, "nothing runs");
        assert_eq!(c.finish(), Command::None);
        tap(&mut c, 0);
        assert_eq!(c.toggle_pause(1_000), Command::Pause);
        assert_eq!(c.toggle_pause(1_100), Command::Resume);
        assert_eq!(c.toggle_pause(2_000), Command::Pause);
        // Finish while paused inserts what was heard before the pause.
        assert_eq!(c.finish(), Command::Finish);
        assert_eq!(c.cancel(), Command::None, "a finished one is not cancelled");
        c.done();
        tap(&mut c, 9_000);
        assert_eq!(c.cancel(), Command::Cancel);
        assert_eq!(c.phase(), Phase::Idle);
    }

    /// Esc spends the press it came in: a key or a click before the release drops and resumes
    /// nothing.
    #[test]
    fn a_chord_after_esc_in_the_same_hold_keeps_the_dictation_paused() {
        let mut c = Controller::default();
        assert_eq!(c.key(Edge::Down, PressMode::Hold, 0), Command::Start);
        assert_eq!(c.cancel_key(1_000), Command::Pause);
        assert_eq!(c.key(Edge::Chord, PressMode::Hold, 1_100), Command::None, "keeps the words");
        assert_eq!(c.key(CHORDED, PressMode::Hold, 1_200), Command::None);
        assert_eq!(c.phase(), Phase::Paused);
        assert_eq!(c.key(Edge::Down, PressMode::Hold, 4_000), Command::Resume);
        assert_eq!(c.cancel_key(5_000), Command::Pause);
        assert_eq!(c.key(Edge::Chord, PressMode::Hold, 5_100), Command::None, "stays paused");
        assert_eq!(c.key(CHORDED, PressMode::Hold, 5_200), Command::None);
        assert_eq!(c.phase(), Phase::Paused);
    }

    /// Two Esc presses worked through at once count as one, so the second paused nothing. The
    /// release still turns the microphone off.
    #[test]
    fn a_release_after_an_esc_that_changed_nothing_pauses() {
        for chord in [true, false] {
            let mut c = Controller::default();
            c.key(Edge::Down, PressMode::Hold, 0);
            assert_eq!(c.cancel_key(1_000), Command::Pause);
            c.key(TAP, PressMode::Hold, 1_010);
            assert_eq!(c.key(Edge::Down, PressMode::Hold, 1_020), Command::Resume);
            assert_eq!(c.cancel_key(1_030), Command::None, "one press seen twice");
            if chord {
                assert_eq!(c.key(Edge::Chord, PressMode::Hold, 1_035), Command::Pause);
                assert_eq!(c.key(CHORDED, PressMode::Hold, 1_039), Command::None);
            } else {
                assert_eq!(c.key(TAP, PressMode::Hold, 1_039), Command::Pause);
            }
            assert_eq!(c.phase(), Phase::Paused);
        }
    }

    #[test]
    fn hold_mode_inserts_a_dictation_the_bar_resumed() {
        let mut c = Controller::default();
        c.key(Edge::Down, PressMode::Hold, 0);
        c.cancel_key(1_000);
        c.key(TAP, PressMode::Hold, 1_500);
        assert_eq!(c.toggle_pause(2_000), Command::Resume);
        assert_eq!(c.hold_finish(), HoldFinish::PressAndRelease);
        assert_eq!(c.key(Edge::Down, PressMode::Hold, 3_000), Command::None);
        assert_eq!(c.hold_finish(), HoldFinish::ReleaseLast);
        assert_eq!(c.key(TAP, PressMode::Hold, 5_000), Command::Finish);
    }

    #[test]
    fn a_chord_after_button_resume_hides_the_finish_shortcut_until_release() {
        let mut c = Controller::default();
        let mut listener = Listener::new(KeyTrigger::one(TriggerKey::Fn, PressMode::Hold));
        let down = listener.flags_changed(63, 1 << 23)[0];
        assert_eq!(c.key(down, PressMode::Hold, 0), Command::Start);
        assert_eq!(c.cancel_key(1000), Command::Pause);
        let up = listener.flags_changed(63, 0)[0];
        assert_eq!(c.key(up, PressMode::Hold, 1500), Command::None);
        assert_eq!(c.toggle_pause(2000), Command::Resume);
        assert_eq!(c.hold_finish(), HoldFinish::PressAndRelease);
        let down = listener.flags_changed(63, 1 << 23)[0];
        assert_eq!(c.key(down, PressMode::Hold, 3000), Command::None);
        assert_eq!(c.hold_finish(), HoldFinish::ReleaseLast);
        assert_eq!(c.key(listener.other_input()[0], PressMode::Hold, 3200), Command::None);
        assert_eq!(c.hold_finish(), HoldFinish::ButtonOnly);
        let up = listener.flags_changed(63, 0)[0];
        assert_eq!(c.key(up, PressMode::Hold, 4000), Command::Pause);
        assert_eq!(c.toggle_pause(5000), Command::Resume);
        assert_eq!(c.hold_finish(), HoldFinish::PressAndRelease);
    }

    /// Capture can start a dictation while the key is still down from one that ended: the
    /// release is not that dictation's.
    #[test]
    fn a_release_leaves_a_dictation_that_started_on_its_own_during_the_hold() {
        let mut c = Controller::default();
        c.key(Edge::Down, PressMode::Hold, 0);
        assert_eq!(c.cancel(), Command::Cancel);
        assert_eq!(c.begin(), Command::Start);
        assert_eq!(c.hold_finish(), HoldFinish::PressAndRelease);
        assert_eq!(c.key(TAP, PressMode::Hold, 2_000), Command::None);
        assert_eq!(c.phase(), Phase::Listening);
    }

    /// Every order of 6 inputs in hold mode, through the real key listener: a hold or its
    /// release, Esc at once and Esc later, another key, a click, and the bar's Pause or Resume.
    /// After a release nothing listens. Words go only at a second Esc, or at a chord in the
    /// press that started the dictation, with no Esc before it.
    #[test]
    fn no_order_of_inputs_in_a_hold_leaves_the_microphone_on_or_loses_words() {
        /// `CGEventFlags` with the right ⌥ down.
        const RIGHT_OPTION: u64 = 1 << 19 | 0x40;
        const INPUTS: usize = 6;
        // Ordinary letters can arrive with or without device-specific bits.
        for (key, letter_flags) in [
            (TriggerKey::RightOption, RIGHT_OPTION),
            (TriggerKey::RightOption, 0),
            (TriggerKey::F18, 0),
        ] {
            for order in 0..INPUTS.pow(6) {
                let order: Vec<usize> = (0..6).map(|i| order / INPUTS.pow(i) % INPUTS).collect();
                let trigger = KeyTrigger::one(key, PressMode::Hold);
                let mut listener = Listener::new(trigger);
                let mut c = Controller::default();
                let (mut now_ms, mut down, mut spent) = (0, false, false);
                for &input in &order {
                    now_ms += if input == 1 { 10 } else { 1_000 };
                    let edges = match input {
                        0 => {
                            down = !down;
                            spent &= !down;
                            if key == TriggerKey::RightOption {
                                listener.flags_changed(61, if down { RIGHT_OPTION } else { 0 })
                            } else {
                                listener.key(key.key_code(), 0, down, false, false).1
                            }
                        }
                        1 | 2 => {
                            let paused = c.phase() == Phase::Paused;
                            let command = c.cancel_key(now_ms);
                            assert!(command != Command::Cancel || paused, "{key:?} {order:?}");
                            spent |= command == Command::Pause;
                            Vec::new()
                        }
                        3 => {
                            let flags = if down { letter_flags } else { 0 };
                            listener.key(0, flags, true, false, false).1
                        }
                        _ => listener.other_input(),
                    };
                    for edge in edges {
                        let command = c.key(edge, PressMode::Hold, now_ms);
                        assert!(command != Command::Cancel || !spent, "{key:?} {order:?}");
                    }
                    if input == 5 {
                        c.toggle_pause(now_ms);
                    }
                    if input == 0 && !down {
                        assert_ne!(c.phase(), Phase::Listening, "{key:?} {order:?}");
                    }
                    if c.phase() == Phase::Working {
                        c.done();
                    }
                }
            }
        }
    }

    /// What `events` on F18 and F20 do through the real listener: `(key, down)`, 1 s apart, with
    /// `between` run on both before each.
    fn two_keys(
        events: &[(u16, bool)],
        mut between: impl FnMut(usize, &mut Listener, &mut Controller),
    ) -> (Vec<Command>, Controller) {
        let keys = [TriggerKey::F18, TriggerKey::F20];
        let mut listener = Listener::new(KeyTrigger::new(keys, PressMode::Hold).unwrap());
        let mut c = Controller::default();
        let mut commands = Vec::new();
        for (i, &(code, down)) in events.iter().enumerate() {
            between(i, &mut listener, &mut c);
            for edge in listener.key(code, 0, down, false, false).1 {
                commands.push(c.key(edge, PressMode::Hold, i as u64 * 1_000));
            }
        }
        commands.retain(|command| *command != Command::None);
        (commands, c)
    }

    /// Keys of the list held at once are one hold: the words go in once, and not while one of
    /// the keys is still down.
    #[test]
    fn words_go_in_only_when_no_key_of_the_list_is_down() {
        let (f18, f20) = (TriggerKey::F18.key_code(), TriggerKey::F20.key_code());
        let overlap = [(f18, true), (f20, true), (f18, false), (f20, false)];
        let (commands, _) = two_keys(&overlap, |i, _, c| {
            assert!(i < 3 || c.phase() == Phase::Listening, "F20 is still down");
        });
        assert_eq!(commands, [Command::Start, Command::Finish]);
        let within = [(f18, true), (f20, true), (f20, false), (f18, false)];
        let (commands, _) = two_keys(&within, |i, _, c| {
            assert!(i < 3 || c.phase() == Phase::Listening, "F18 is still down");
        });
        assert_eq!(commands, [Command::Start, Command::Finish]);

        // F18 Up after Esc confirms the old press before F20 is released.
        let (commands, _) = two_keys(&overlap, |i, _, c| match i {
            1 => assert_eq!(c.cancel_key(100), Command::Pause),
            3 => assert_eq!(c.phase(), Phase::Listening),
            _ => {}
        });
        assert_eq!(commands, [Command::Start, Command::Resume, Command::Finish]);

        // Esc, the bar's Resume, and Esc again while the second key is down: it stays paused.
        let (commands, c) = two_keys(&overlap, |i, _, c| match i {
            1 => {
                assert_eq!(c.cancel_key(100), Command::Pause);
                assert_eq!(c.toggle_pause(200), Command::Resume);
            }
            3 => assert_eq!(c.cancel_key(2_500), Command::Pause),
            _ => {}
        });
        assert_eq!(commands, [Command::Start]);
        assert_eq!(c.phase(), Phase::Paused);
    }

    /// The listener lets go of a held key (Settings records a shortcut, the list changes): the
    /// hold ends paused, and the next one keeps the words too, as a key can still be down.
    #[test]
    fn a_hold_the_listener_lets_go_of_pauses_and_inserts_nothing() {
        let (f18, f20) = (TriggerKey::F18.key_code(), TriggerKey::F20.key_code());
        let events = [(f18, true), (f20, true), (f20, false)];
        let (commands, c) = two_keys(&events, |i, l, c| {
            if i == 1 {
                assert_eq!(l.let_go(), [CHORDED]);
                assert_eq!(c.key(CHORDED, PressMode::Hold, 500), Command::Pause);
                assert_eq!(l.let_go(), []);
            }
        });
        assert_eq!(commands, [Command::Start, Command::Resume, Command::Pause]);
        assert_eq!(c.phase(), Phase::Paused);
    }

    /// The tap missed F18 Up without reporting a gap. The same events as a nested hold,
    /// with no way to confirm F18 after the interruption. Keep the words until a fresh hold.
    #[test]
    fn a_silent_lost_release_after_finish_esc_or_cancel_pauses_on_the_next_release() {
        let (f18, f20) = (TriggerKey::F18.key_code(), TriggerKey::F20.key_code());
        let events = [(f18, true), (f20, true), (f20, false), (f18, true), (f18, false)];
        for action in [Command::Finish, Command::Pause, Command::Cancel] {
            let (commands, c) = two_keys(&events, |i, _, c| match i {
                1 => match action {
                    Command::Finish => {
                        assert_eq!(c.finish(), Command::Finish);
                        c.done();
                    }
                    Command::Pause => assert_eq!(c.cancel_key(500), Command::Pause),
                    Command::Cancel => assert_eq!(c.cancel(), Command::Cancel),
                    _ => unreachable!(),
                },
                3 => assert_eq!(c.phase(), Phase::Paused),
                _ => {}
            });
            let next = if action == Command::Pause { Command::Resume } else { Command::Start };
            assert_eq!(
                commands,
                [Command::Start, next, Command::Pause, Command::Resume, Command::Finish]
            );
            assert_eq!(c.phase(), Phase::Working);
        }
    }

    #[test]
    fn a_late_up_after_an_uncertain_release_neither_resumes_nor_inserts() {
        let (f18, f20) = (TriggerKey::F18.key_code(), TriggerKey::F20.key_code());
        let nested = [(f18, true), (f20, true), (f20, false), (f18, false)];
        let (commands, c) = two_keys(&nested, |i, _, c| match i {
            1 => assert_eq!(c.cancel_key(500), Command::Pause),
            3 => assert_eq!(c.phase(), Phase::Paused),
            _ => {}
        });
        assert_eq!(commands, [Command::Start, Command::Resume, Command::Pause]);
        assert_eq!(c.phase(), Phase::Paused);
    }

    #[test]
    fn a_repeat_is_no_resume_and_a_new_down_after_a_lost_up_is_unclean_once() {
        let f18 = TriggerKey::F18.key_code();
        let events = [(f18, true), (f18, true), (f18, false), (f18, true), (f18, false)];
        let (commands, _) = two_keys(&events, |i, l, c| {
            if i == 1 {
                assert_eq!(c.cancel_key(500), Command::Pause);
                assert!(l.key(f18, 0, true, true, false).1.is_empty());
            }
        });
        assert_eq!(
            commands,
            [Command::Start, Command::Resume, Command::Pause, Command::Resume, Command::Finish]
        );
    }

    #[test]
    fn a_missing_modifier_release_cannot_cancel_or_insert_the_next_dictation() {
        const FN: u64 = 1 << 23;
        for (key, held) in [
            (TriggerKey::RightOption, (1 << 19) | 0x40),
            (TriggerKey::RightControl, (1 << 18) | 0x2000),
            (TriggerKey::Fn, FN),
        ] {
            for flags in [0, FN] {
                let keys = [key, TriggerKey::F18];
                let mut l = Listener::new(KeyTrigger::new(keys, PressMode::Hold).unwrap());
                let mut c = Controller::default();
                let down = l.flags_changed(key.key_code(), held);
                assert_eq!(c.key(down[0], PressMode::Hold, 0), Command::Start);
                assert_eq!(c.finish(), Command::Finish);
                c.done();
                // Function keys can themselves carry the fn flag, even with fn up.
                let commands: Vec<_> = [true, false]
                    .into_iter()
                    .flat_map(|down| l.key(TriggerKey::F18.key_code(), flags, down, false, false).1)
                    .map(|edge| c.key(edge, PressMode::Hold, 1_000))
                    .filter(|&command| command != Command::None)
                    .collect();
                assert_eq!(commands, [Command::Start, Command::Pause], "{key:?} {flags}");
                assert_eq!(c.phase(), Phase::Paused);
            }
        }
    }

    #[test]
    fn a_tap_gap_pauses_at_once_even_if_the_same_keys_release_comes_later() {
        let key = TriggerKey::F18;
        let mut listener = Listener::new(KeyTrigger::one(key, PressMode::Hold));
        let mut c = Controller::default();
        let down = listener.key(key.key_code(), 0, true, false, false).1;
        assert_eq!(down, [Edge::HoldDown { key, clean: true }]);
        assert_eq!(c.key(down[0], PressMode::Hold, 0), Command::Start);
        let gap = listener.note_gap();
        assert_eq!(gap, [CHORDED]);
        assert_eq!(c.key(gap[0], PressMode::Hold, 500), Command::Pause);
        assert_eq!(c.phase(), Phase::Paused);
        assert_eq!(listener.note_gap(), []);
        assert_eq!(listener.key(key.key_code(), 0, false, false, false).1, []);
        assert_eq!(c.phase(), Phase::Paused);
    }

    /// After a gap the first new hold stays conservative, as when Settings lets go.
    #[test]
    fn a_release_that_went_by_unseen_holds_nothing_up() {
        let (f18, f20) = (TriggerKey::F18.key_code(), TriggerKey::F20.key_code());
        let events = [(f18, true), (f20, true), (f20, false), (f20, true), (f20, false)];
        let (commands, c) = two_keys(&events, |i, l, c| {
            if i == 1 {
                assert_eq!(l.note_gap(), [CHORDED]);
                assert_eq!(c.key(CHORDED, PressMode::Hold, 500), Command::Pause);
            }
        });
        assert_eq!(
            commands,
            [Command::Start, Command::Resume, Command::Pause, Command::Resume, Command::Finish]
        );
        assert_eq!(c.phase(), Phase::Working);
    }
}
