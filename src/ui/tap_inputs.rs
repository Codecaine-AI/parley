//! The UI loop's one ordered step for `capture::TapInput`: Dictate key edges, the cancel key and
//! the capture shortcut, applied strictly in the order the key tap saw them. Nothing that acts on
//! a dictation is read from a second channel, so a release can never overtake the Esc before it.

use crate::capture::TapInput;
use crate::features::dictate::control::Phase;
use crate::shared::hotkeys::modifier::{Edge, PressMode};

/// During Annotate a switch requires an entire, clean Dictate press. In hold mode a
/// down edge may be the start of a chord, so the decision waits for the last release.
#[derive(Default)]
pub struct SwitchPress {
    hold: crate::shared::hotkeys::trigger::Hold,
    armed: bool,
}

impl SwitchPress {
    pub fn accept(&mut self, edge: Edge, phase: Phase) -> bool {
        // A standalone screen take can start while the previous dictation is delivered.
        // Even a press straddling completion must leave that worker's controller alone.
        if phase == Phase::Working {
            *self = Self::default();
            return false;
        }
        match self.hold.step(edge) {
            Some(Edge::Down) => self.armed = true,
            Some(Edge::Chord) => self.armed = false,
            Some(Edge::Up { clean }) => return std::mem::take(&mut self.armed) && clean,
            _ => {}
        }
        false
    }
}

/// What the ordered inputs act on: the coordinator, or a fake in the tests.
pub trait Target {
    /// A dictation has the bar (listening, paused or working).
    fn dictating(&self) -> bool;
    /// Consume Escape on a pending transition before considering the old bar.
    fn cancel_pending_shortcut(&mut self) -> bool;
    fn dictate_key(&mut self, edge: Edge, press: PressMode);
    /// Keep the tap time even if a picker has closed since the press.
    fn dictate_cancel(&mut self, at_ms: u64);
    /// The cancel key, to Annotate's picker or recording, at `at_ms` on the capture clock.
    fn annotate_cancel(&mut self, at_ms: u64);
    fn capture_shortcut(&mut self);
}

/// Applies `inputs` in order. The cancel key goes to a dictation when one has the bar at that
/// point in the order; else to Annotate, unless it came with the held Dictate key.
pub fn apply(inputs: impl IntoIterator<Item = TapInput>, target: &mut impl Target) {
    for input in inputs {
        match input {
            TapInput::DictateKey(edge, press) => target.dictate_key(edge, press),
            TapInput::Cancel {
                at_ms,
                dictate_only,
            } => {
                if target.cancel_pending_shortcut() {
                    continue;
                }
                if target.dictating() {
                    target.dictate_cancel(at_ms);
                } else if !dictate_only {
                    target.annotate_cancel(at_ms);
                }
            }
            TapInput::CaptureShortcut => target.capture_shortcut(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::dictate::control::{Command, Controller, Phase};

    /// The coordinator's dictation part: the real controller, a clock, and what it was told.
    #[derive(Default)]
    struct Fake {
        controller: Controller,
        now_ms: u64,
        commands: Vec<Command>,
        annotate: Vec<&'static str>,
        /// Annotate has the bar. A whole clean Dictate press is needed to switch.
        annotate_active: bool,
        switch_press: SwitchPress,
        pending: bool,
    }

    impl Fake {
        fn run(&mut self, command: Command) {
            self.now_ms += 100;
            if command != Command::None {
                self.commands.push(command);
            }
        }

        fn inserted(&self) -> bool {
            self.commands.contains(&Command::Finish)
        }
    }

    impl Target for Fake {
        fn dictating(&self) -> bool {
            !self.annotate_active && self.controller.phase() != Phase::Idle
        }
        fn cancel_pending_shortcut(&mut self) -> bool {
            self.switch_press = Default::default();
            std::mem::take(&mut self.pending)
        }
        fn dictate_key(&mut self, edge: Edge, press: PressMode) {
            if self.annotate_active {
                if self.switch_press.accept(edge, self.controller.phase()) {
                    self.annotate_active = false;
                    self.controller.return_to_bar(press == PressMode::Hold, self.now_ms);
                }
                return;
            }
            let command = self.controller.key(edge, press, self.now_ms);
            self.run(command);
        }
        fn dictate_cancel(&mut self, at_ms: u64) {
            let command = self.controller.cancel_key(at_ms);
            self.run(command);
        }
        fn annotate_cancel(&mut self, _at_ms: u64) {
            self.annotate.push("cancel");
        }
        fn capture_shortcut(&mut self) {
            // Taking the bar spends any pending release, without finishing or cancelling.
            self.annotate.push("shortcut");
            if self.dictating() && self.controller.phase() != Phase::Working {
                self.controller.leave_bar();
            }
            self.annotate_active = true;
        }
    }

    const DOWN: TapInput = TapInput::DictateKey(Edge::Down, PressMode::Hold);
    const UP: TapInput = TapInput::DictateKey(Edge::Up { clean: true }, PressMode::Hold);
    /// Esc with the held Right ⌃ (Parley Dev).
    const ESC_HELD: TapInput = TapInput::Cancel {
        at_ms: 0,
        dictate_only: true,
    };
    const ESC: TapInput = TapInput::Cancel {
        at_ms: 0,
        dictate_only: false,
    };

    fn drained(inputs: &[TapInput]) -> Fake {
        let mut fake = Fake::default();
        apply(inputs.iter().copied(), &mut fake);
        fake
    }

    #[test]
    fn picker_escape_queued_before_the_return_cannot_discard_even_when_delivered_late() {
        for delay in [8, 39, 40, 80, 2_000] {
            let mut fake = Fake::default();
            fake.controller.return_to_bar(true, 89_000);
            fake.now_ms = 89_000 + delay;
            apply([TapInput::Cancel { at_ms: 88_999, dictate_only: false }], &mut fake);
            assert_eq!(fake.controller.phase(), Phase::Paused, "delay {delay}");
            apply([TapInput::Cancel { at_ms: 91_100, dictate_only: false }], &mut fake);
            assert_eq!(fake.commands, [Command::Cancel]);
        }
    }

    #[test]
    fn standalone_annotate_waits_for_delivery_before_switching_back() {
        let mut fake = drained(&[DOWN, UP, TapInput::CaptureShortcut, DOWN, UP, DOWN]);
        assert!(fake.annotate_active);
        assert_eq!(fake.controller.phase(), Phase::Working);
        assert_eq!(fake.commands, [Command::Start, Command::Finish]);
        fake.controller.done();
        apply([UP], &mut fake);
        assert!(fake.annotate_active, "a press begun during delivery is spent");
        apply([DOWN, UP], &mut fake);
        assert!(!fake.annotate_active);
        assert_eq!(fake.controller.phase(), Phase::Paused);
    }

    #[test]
    fn cancelling_a_pending_shortcut_does_not_discard_a_previously_paused_dictation() {
        for cancel in [ESC, ESC_HELD] {
            let mut fake = drained(&[DOWN, ESC, UP]);
            fake.pending = true;
            apply([cancel], &mut fake);
            assert!(!fake.pending);
            assert_eq!(fake.controller.phase(), Phase::Paused);
            assert_eq!(fake.commands, [Command::Start, Command::Pause]);
        }
    }

    #[test]
    fn hold_down_esc_up_in_one_drain_pauses_and_inserts_nothing() {
        let fake = drained(&[DOWN, ESC_HELD, UP]);
        assert_eq!(fake.controller.phase(), Phase::Paused);
        assert_eq!(fake.commands, [Command::Start, Command::Pause]);
        assert!(!fake.inserted());
        // The same with Right ⌥ (Parley), whose Esc is the shared cancel key.
        let fake = drained(&[DOWN, ESC, UP]);
        assert_eq!(fake.controller.phase(), Phase::Paused);
        assert!(!fake.inserted());
        assert!(fake.annotate.is_empty(), "Annotate never sees it");
    }

    #[test]
    fn esc_between_two_held_keys_marks_only_the_earlier_key_uncertain_in_one_drain() {
        use crate::shared::hotkeys::trigger::{KeyTrigger, Listener, TriggerKey};
        let keys = [TriggerKey::F18, TriggerKey::F20];
        let mut listener = Listener::new(KeyTrigger::new(keys, PressMode::Hold).unwrap());
        let mut press = |key: TriggerKey, down| {
            let edges = listener.key(key.key_code(), 0, down, false, false).1;
            assert_eq!(edges.len(), 1);
            TapInput::DictateKey(edges[0], PressMode::Hold)
        };
        let fake = drained(&[
            press(TriggerKey::F18, true),
            ESC,
            press(TriggerKey::F20, true),
            press(TriggerKey::F20, false),
        ]);
        assert_eq!(
            fake.commands,
            [Command::Start, Command::Pause, Command::Resume, Command::Pause]
        );
        assert_eq!(fake.controller.phase(), Phase::Paused);
    }

    #[test]
    fn hold_down_esc_up_down_in_one_drain_resumes() {
        let fake = drained(&[DOWN, ESC_HELD, UP, DOWN]);
        assert_eq!(fake.controller.phase(), Phase::Listening);
        assert_eq!(
            fake.commands,
            [Command::Start, Command::Pause, Command::Resume]
        );
    }

    #[test]
    fn hold_down_esc_esc_up_in_one_drain_cancels_and_inserts_nothing() {
        let second = TapInput::Cancel { at_ms: 100, dictate_only: true };
        let fake = drained(&[DOWN, ESC_HELD, second, UP]);
        assert_eq!(fake.controller.phase(), Phase::Idle);
        assert_eq!(
            fake.commands,
            [Command::Start, Command::Pause, Command::Cancel]
        );
        assert!(!fake.inserted());
    }

    #[test]
    fn tap_mode_tap_esc_down_pauses_then_the_next_tap_resumes() {
        let tap_down = TapInput::DictateKey(Edge::Down, PressMode::Tap);
        let tap_up = TapInput::DictateKey(Edge::Up { clean: true }, PressMode::Tap);
        let fake = drained(&[tap_down, tap_up, ESC, tap_down]);
        assert_eq!(fake.controller.phase(), Phase::Paused);
        assert_eq!(fake.commands, [Command::Start, Command::Pause]);
        let mut fake = fake;
        apply([tap_up], &mut fake);
        assert_eq!(fake.controller.phase(), Phase::Listening);
        assert_eq!(fake.commands.last(), Some(&Command::Resume));
    }

    #[test]
    fn esc_then_down_with_no_dictation_starts_one_normally() {
        let fake = drained(&[ESC, DOWN]);
        assert_eq!(fake.controller.phase(), Phase::Listening);
        assert_eq!(fake.commands, [Command::Start]);
        // An Esc before any dictation is Annotate's; one with the held key is nobody's.
        assert_eq!(fake.annotate, ["cancel"]);
        let fake = drained(&[ESC_HELD, DOWN]);
        assert!(fake.annotate.is_empty());
        assert_eq!(fake.commands, [Command::Start]);
    }

    #[test]
    fn the_capture_shortcut_keeps_its_place_among_dictate_inputs() {
        // Release (insert) before the shortcut: the words go in, then Annotate takes the bar.
        let fake = drained(&[DOWN, UP, TapInput::CaptureShortcut]);
        assert!(fake.inserted());
        // The shortcut before the release: keep the take and spend the release.
        let fake = drained(&[DOWN, TapInput::CaptureShortcut, UP]);
        assert_eq!(fake.commands, [Command::Start]);
        assert!(!fake.inserted());
        // The shortcut before the press: Annotate has the bar, no dictation starts.
        let fake = drained(&[TapInput::CaptureShortcut, DOWN, UP]);
        assert!(fake.commands.is_empty());
    }

    #[test]
    fn escape_with_a_held_modifier_cannot_switch_a_recording_on_release() {
        for esc in [ESC, ESC_HELD] {
            let fake = drained(&[TapInput::CaptureShortcut, DOWN, esc, UP]);
            assert!(fake.annotate_active);
            assert!(fake.commands.is_empty());
        }
        let fake = drained(&[TapInput::CaptureShortcut, DOWN, UP]);
        assert!(!fake.annotate_active);
        assert_eq!(fake.controller.phase(), Phase::Paused);
    }

    #[test]
    fn a_switch_needs_an_entire_clean_press_and_chords_cannot_switch() {
        let mut switch = SwitchPress::default();
        let up = Edge::Up { clean: true };
        let mut accept = |edge| switch.accept(edge, Phase::Idle);
        assert!(!accept(up));
        assert!(!accept(Edge::Down));
        assert!(!accept(Edge::Chord));
        assert!(!accept(up));
        assert!(!accept(Edge::Down));
        assert!(!accept(Edge::Up { clean: false }));
        assert!(!accept(Edge::Down));
        assert!(accept(up));
        assert!(!accept(up));
    }

    #[test]
    fn cancel_returns_paused_and_a_late_release_or_escape_echo_cannot_deliver_or_drop() {
        let mut control = Controller::default();
        assert_eq!(control.begin(), Command::Start);
        control.leave_bar();
        control.return_to_bar(true, 93_000);
        assert_eq!(control.cancel_key(93_010), Command::None);
        for mode in [PressMode::Tap, PressMode::Hold] {
            assert_eq!(
                control.key(Edge::Up { clean: true }, mode, 93_020),
                Command::None
            );
        }
        assert_eq!(control.phase(), Phase::Paused);
        assert_eq!(control.finish(), Command::Finish);
        assert_eq!(control.finish(), Command::None);
        assert_eq!(control.cancel(), Command::None);
    }

    #[test]
    fn a_hold_that_already_heard_words_can_chord_into_annotate_without_cancelling() {
        let mut control = Controller::default();
        assert_eq!(control.key(Edge::Down, PressMode::Hold, 0), Command::Start);
        control.protect_hold();
        assert_eq!(
            control.key(Edge::Chord, PressMode::Hold, 89_000),
            Command::Pause
        );
        control.leave_bar();
        control.return_to_bar(false, 95_000);
        assert_eq!(
            control.key(Edge::Up { clean: true }, PressMode::Hold, 95_001),
            Command::None
        );
        assert_eq!(control.phase(), Phase::Listening);
        assert_eq!(
            control.key(Edge::Down, PressMode::Hold, 96_000),
            Command::None
        );
        assert_eq!(
            control.key(Edge::Chord, PressMode::Hold, 96_002),
            Command::Pause
        );
        assert_eq!(control.phase(), Phase::Paused);
    }

    mod overflow {
        use super::*;
        use crate::capture::TapInputQueue;
        use crate::shared::hotkeys::{
            self,
            HotkeyKind::Dictate,
            trigger::{
                KeyTrigger,
                TriggerKey::{self, F18, F20, RightControl},
            },
        };
        use std::sync::{Arc, Barrier};
        use std::time::Instant;

        fn fill(q: &TapInputQueue, count: usize) {
            // Tap chords never start, resume or finish dictation.
            for _ in 0..count {
                q.push(TapInput::DictateKey(Edge::Chord, PressMode::Tap));
            }
        }

        fn key(key: TriggerKey, down: bool) {
            hotkeys::key_event(key.key_code(), 0, down, false, false);
        }

        fn with_keys(mode: PressMode, test: impl FnOnce(&TapInputQueue)) {
            let _guard = hotkeys::TEST_LOCK.lock().unwrap();
            let q = TapInputQueue::default();
            let sink = q.clone();
            hotkeys::set_modifier(Dictate, KeyTrigger::new([F18, F20, RightControl], mode));
            hotkeys::set_edge_handler(Dictate, move |e, m| sink.push(TapInput::DictateKey(e, m)));
            test(&q);
            hotkeys::set_modifier(Dictate, None);
            hotkeys::set_edge_handler(Dictate, |_, _| {});
        }

        #[test]
        fn tap_disable_at_input_257_pauses_without_another_key() {
            with_keys(PressMode::Hold, |q| {
                // Each Right Control + A produces Down, Chord, Up.
                let flags = (1 << 18) | 0x2000;
                for _ in 0..85 {
                    hotkeys::modifier_flags(RightControl.key_code(), flags);
                    hotkeys::key_event(0, flags, true, false, false);
                    hotkeys::key_event(0, flags, false, false, false);
                    hotkeys::modifier_flags(RightControl.key_code(), 0);
                }
                key(F18, true);
                hotkeys::tap_disabled();
                let fake = drained(&q.take(Instant::now));
                assert!(fake.commands.ends_with(&[Command::Start, Command::Pause]));
                assert!(!fake.inserted());
                key(F18, false);
                hotkeys::note_gap();
                assert!(q.take(Instant::now).is_empty());
            });
        }

        #[test]
        fn only_a_release_that_fits_can_insert() {
            with_keys(PressMode::Hold, |q| {
                for padding in 253..=256 {
                    fill(q, padding);
                    key(F18, true);
                    key(F18, false);
                    let mut fake = Fake::default();
                    apply(q.take(Instant::now), &mut fake);
                    let expected: &[Command] = match padding {
                        253 | 254 => &[Command::Start, Command::Finish],
                        255 => &[Command::Start, Command::Pause],
                        _ => &[],
                    };
                    assert_eq!(fake.commands, expected, "padding {padding}");
                    assert!(q.take(Instant::now).is_empty());
                }
            });
        }

        #[test]
        fn a_full_queue_releases_all_keys_once_before_the_next_hold() {
            with_keys(PressMode::Hold, |q| {
                for _ in 0..2 {
                    let mut fake = Fake::default();
                    fill(q, 254);
                    key(F18, true);
                    key(F20, true);
                    for _ in 0..1_000 {
                        hotkeys::note_gap();
                        key(F20, true);
                    }
                    hotkeys::note_gap();
                    let inputs = q.take(Instant::now);
                    assert_eq!(inputs.len(), 257);
                    assert_eq!(
                        inputs[256],
                        TapInput::DictateKey(Edge::Up { clean: false }, PressMode::Hold)
                    );
                    apply(inputs, &mut fake);
                    assert_eq!(fake.commands, [Command::Start, Command::Pause]);
                    key(F18, false);
                    key(F20, false);
                    hotkeys::note_gap();
                    assert!(q.take(Instant::now).is_empty());
                    // After a reported gap the listener spends the first fresh hold.
                    for _ in 0..2 {
                        key(F18, true);
                        key(F18, false);
                        apply(q.take(Instant::now), &mut fake);
                    }
                    assert_eq!(
                        fake.commands,
                        [
                            Command::Start,
                            Command::Pause,
                            Command::Resume,
                            Command::Pause,
                            Command::Resume,
                            Command::Finish,
                        ]
                    );
                }
            });
        }

        #[test]
        fn a_lost_joining_down_cannot_leave_the_first_hold_live_or_insert_later() {
            with_keys(PressMode::Hold, |q| {
                fill(q, 255);
                key(F18, true);
                key(F20, true);
                let mut fake = Fake::default();
                apply(q.take(Instant::now), &mut fake);
                assert_eq!(fake.commands, [Command::Start, Command::Pause]);
                key(F18, false);
                // F20 is still down. Forgetting it and marking just one hold unclean
                // would let the second F18 release insert.
                for _ in 0..2 {
                    key(F18, true);
                    key(F18, false);
                    apply(q.take(Instant::now), &mut fake);
                    assert_eq!(fake.commands, [Command::Start, Command::Pause]);
                }
                key(F20, false);
                apply(q.take(Instant::now), &mut fake);
                assert_eq!(fake.controller.phase(), Phase::Paused);
                key(F20, true);
                key(F20, false);
                apply(q.take(Instant::now), &mut fake);
                assert_eq!(fake.controller.phase(), Phase::Working);
            });
        }

        #[test]
        fn a_tap_whose_down_was_lost_cannot_toggle_after_the_drain() {
            with_keys(PressMode::Tap, |q| {
                let mut fake = Fake::default();
                for _ in 0..2 {
                    fill(q, 256);
                    key(F18, true);
                    apply(q.take(Instant::now), &mut fake);
                    let before = fake.controller.phase();
                    key(F18, false);
                    apply(q.take(Instant::now), &mut fake);
                    assert_eq!(fake.controller.phase(), before);
                    key(F20, true);
                    key(F20, false);
                    apply(q.take(Instant::now), &mut fake);
                }
                assert_eq!(fake.commands, [Command::Start, Command::Finish]);
            });
        }

        #[test]
        fn cancel_and_record_at_capacity_keep_their_order_and_meaning() {
            let _guard = hotkeys::TEST_LOCK.lock().unwrap();
            let q = TapInputQueue::default();
            for esc in [ESC, ESC_HELD] {
                fill(&q, 255);
                for input in [DOWN, esc, esc, TapInput::CaptureShortcut, UP] {
                    q.push(input);
                }
                let mut inputs = q.take(Instant::now);
                assert_eq!(inputs.len(), 260);
                // The synthetic drain dates both presses at zero. Model two distinct
                // presses on the capture clock without sleeping in the test.
                let TapInput::Cancel { at_ms, .. } = &mut inputs[257] else { panic!() };
                *at_ms = 100;
                let mut fake = drained(&inputs[..258]);
                assert_eq!(
                    fake.commands,
                    [Command::Start, Command::Pause, Command::Cancel]
                );
                assert!(fake.annotate.is_empty());
                apply(inputs[258..].iter().copied(), &mut fake);
                assert_eq!(fake.annotate, ["shortcut"]);
            }
        }

        #[test]
        fn a_callback_in_flight_at_the_drain_cannot_restart_the_lost_hold() {
            with_keys(PressMode::Hold, |q| {
                fill(q, 255);
                key(F18, true);
                hotkeys::note_gap();
                // Stop a subsequent Down after the registry saw it but before the queue.
                let gate = Arc::new(Barrier::new(2));
                let wait = Arc::clone(&gate);
                let sink = q.clone();
                hotkeys::set_edge_handler(Dictate, move |edge, mode| {
                    if matches!(edge, Edge::HoldDown { key: F20, .. }) {
                        wait.wait();
                        wait.wait();
                    }
                    sink.push(TapInput::DictateKey(edge, mode));
                });
                let producer = std::thread::spawn(|| key(F20, true));
                gate.wait();
                let first = q.take(Instant::now);
                // F20 Up is after the reset. The fresh F18 must follow it, even
                // though the same producer still owns the registry drain.
                key(F20, false);
                key(F18, true);
                gate.wait();
                producer.join().unwrap();
                let mut fake = drained(&first);
                assert_eq!(fake.commands, [Command::Start, Command::Pause]);
                let next = q.take(Instant::now);
                assert_eq!(
                    next,
                    [TapInput::DictateKey(
                        Edge::HoldDown {
                            key: F18,
                            clean: true
                        },
                        PressMode::Hold,
                    )]
                );
                apply(next, &mut fake);
                key(F18, false);
                apply(q.take(Instant::now), &mut fake);
                assert_eq!(fake.controller.phase(), Phase::Paused);
                assert!(!fake.inserted());
            });
        }
    }
}
