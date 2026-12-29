//! The one registry of Parley's global hotkeys. Each mode has a `HotkeyKind` and a trigger
//! (`crate::capture::Trigger`):
//!
//! - a chord, as a Carbon hotkey (`RegisterEventHotKey`), which needs no permission: Annotate's
//!   Record (⌥⇧S, ⌃⌥S in Parley Dev) and Capture (⌥⇧C, ⌃⌥C in Parley Dev);
//! - a list of lone keys, each tapped or held (`trigger`, `modifier`), seen by the key event
//!   tap, which needs Accessibility: Dictate (Right Option, Right Control in Parley Dev, or any
//!   of Right ⌥, Right ⌃, fn and F13 to F20). The tap swallows a function key of the list.
//!
//! The defaults and the stored chords are `crate::capture::ShortcutKind`'s and
//! `crate::settings::Shortcuts`'s; this module only registers what it is given and calls the
//! kind's handler on a press.
//!
//! Every chord of every kind is registered again whenever one kind changes, so a change never
//! leaves another kind's chord behind. While Settings records a new shortcut (`pause`), none is
//! registered.

#[cfg(target_os = "macos")]
mod carbon;
pub mod modifier;
pub mod trigger;

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use self::modifier::{Edge, PressMode, SideModifier};
use self::trigger::{KeyTrigger, KeyVerdict, Listener};

/// What a global chord starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HotkeyKind {
    /// Annotate: start, finish or resume a recording.
    Record,
    /// Capture: one app shot of the front window, posted to Intake.
    Capture,
    /// Dictate: start, stop or resume a dictation into the focused field.
    Dictate,
}

impl HotkeyKind {
    /// The first Carbon hotkey id of this kind. A kind has ids from here up to the next kind's.
    const fn first_id(self) -> u32 {
        match self {
            Self::Record => 1,
            Self::Capture => 100,
            Self::Dictate => 200,
        }
    }
}

/// The Carbon hotkey id of `kind`'s combo number `index`: Record keeps the ids it always had
/// (1 for its own chord, 4 and up for its aliases), Capture's start at 100.
pub fn hotkey_id(kind: HotkeyKind, index: usize) -> u32 {
    match (kind, index) {
        (HotkeyKind::Record, 0) => 1,
        (HotkeyKind::Record, i) => 3 + i as u32,
        (kind, i) => kind.first_id() + i as u32,
    }
}

/// Which kind a pressed hotkey id belongs to.
pub fn kind_of(id: u32) -> Option<HotkeyKind> {
    match id {
        0 => None,
        1..100 => Some(HotkeyKind::Record),
        100..200 => Some(HotkeyKind::Capture),
        200..300 => Some(HotkeyKind::Dictate),
        _ => None,
    }
}

/// One Carbon hotkey to register: a key code and Carbon modifier bits, under an id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Registration {
    pub kind: HotkeyKind,
    pub id: u32,
    pub code: u32,
    pub mods: u32,
}

/// The combos each kind has now: its own chord first, then its aliases.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chords(BTreeMap<HotkeyKind, Vec<(u32, u32)>>);

impl Chords {
    pub fn set(&mut self, kind: HotkeyKind, combos: Vec<(u32, u32)>) {
        self.0.insert(kind, combos);
    }

    /// Every hotkey to register, kind by kind. A combo an earlier kind holds is not registered
    /// twice: macOS would refuse it, and the first kind keeps it.
    pub fn registrations(&self) -> Vec<Registration> {
        let mut out: Vec<Registration> = Vec::new();
        for (&kind, combos) in &self.0 {
            for (index, &(code, mods)) in combos.iter().enumerate() {
                if out.iter().any(|r| r.code == code && r.mods == mods) {
                    continue;
                }
                out.push(Registration {
                    kind,
                    id: hotkey_id(kind, index),
                    code,
                    mods,
                });
            }
        }
        out
    }
}

type Handler = Arc<dyn Fn() + Send + Sync>;
type EdgeHandler = Arc<dyn Fn(Edge, PressMode) + Send + Sync>;

type Deliveries = VecDeque<Box<dyn FnOnce() + Send>>;

/// Once macOS attaches a tap, callbacks from a stopped or replaced tap cannot start holds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TapSource {
    Unbound,
    Running(std::thread::ThreadId),
    Stopped,
}

struct Registry {
    chords: Chords,
    handlers: BTreeMap<HotkeyKind, Handler>,
    /// The kinds whose trigger is a list of lone keys, each with its presses so far.
    modifiers: BTreeMap<HotkeyKind, Listener>,
    edge_handlers: BTreeMap<HotkeyKind, EdgeHandler>,
    pending: Deliveries,
    draining: bool,
    tap: TapSource,
    installed: bool,
    paused: bool,
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    chords: Chords(BTreeMap::new()),
    handlers: BTreeMap::new(),
    modifiers: BTreeMap::new(),
    edge_handlers: BTreeMap::new(),
    pending: VecDeque::new(),
    draining: false,
    tap: TapSource::Unbound,
    installed: false,
    paused: false,
});

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    REGISTRY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Append whole batches in the same critical section as the listener changes. Only the
/// first producer drains. Concurrent and reentrant producers append and return their verdict
/// without waiting for a handler. Checking for an empty queue and giving up ownership must
/// happen under the same lock, or a final release could wait forever for another event.
fn dispatch<T>(change: impl FnOnce(&mut Registry) -> T) -> T {
    let mut state = registry();
    let result = change(&mut state);
    if state.draining || state.pending.is_empty() {
        return result;
    }
    state.draining = true;
    let mut failure = None;
    while let Some(deliver) = state.pending.pop_front() {
        drop(state);
        // Propagate a handler panic only after handing on pending releases and relinquishing
        // the drain. Otherwise every subsequent producer would queue behind a dead owner.
        if let Err(error) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(deliver)) {
            failure.get_or_insert(error);
        }
        state = registry();
    }
    state.draining = false;
    drop(state);
    if let Some(error) = failure {
        std::panic::resume_unwind(error);
    }
    result
}

/// Esc and Record share the UI queue with Dictate. They must not pass an earlier edge
/// when the poller or Settings is the producer draining it.
pub(crate) fn after_edges(deliver: impl FnOnce() + Send + 'static) {
    dispatch(|state| state.pending.push_back(Box::new(deliver)));
}

/// The UI supplies an unclean release after its accepted prefix. Discard any press
/// that straddles the loss, including a tap. Reopen the queue after every
/// delivery from before this reset, before any from a fresh press.
pub(crate) fn reset_dictate_after_overflow(reopen: impl FnOnce() + Send + 'static) {
    dispatch(|state| {
        if let Some(listener) = state.modifiers.get_mut(&HotkeyKind::Dictate) {
            listener.discard_current_press();
        }
        state.pending.push_back(Box::new(reopen));
    });
}

fn queue_edges(
    pending: &mut Deliveries,
    handler: Option<&EdgeHandler>,
    press: PressMode,
    edges: Vec<Edge>,
) {
    if edges.is_empty() {
        return;
    }
    let Some(handler) = handler.cloned() else {
        return;
    };
    pending.push_back(Box::new(move || {
        for edge in edges {
            handler(edge, press);
        }
    }));
}

/// What a press of `kind`'s chord does. It runs on the thread that gets the hotkey event (the
/// main thread), so it must only hand the press on.
pub fn set_handler(kind: HotkeyKind, handler: impl Fn() + Send + Sync + 'static) {
    registry().handlers.insert(kind, Arc::new(handler));
}

/// A press of the hotkey `id`: its kind's handler, if it has one.
pub fn pressed(id: u32) {
    let Some(kind) = kind_of(id) else {
        return;
    };
    let handler = registry().handlers.get(&kind).cloned();
    if let Some(handler) = handler {
        handler();
    }
}

/// What each press of one of `kind`'s lone keys does (`modifier::Edge`), with how the keys are
/// pressed. The tap, poller or Settings can be draining, so only hand the edge on.
pub fn set_edge_handler(
    kind: HotkeyKind,
    handler: impl Fn(Edge, PressMode) + Send + Sync + 'static,
) {
    // Drop the previous handler's captures outside the registry lock.
    let _old = registry().edge_handlers.insert(kind, Arc::new(handler));
}

/// Makes `kind`'s trigger a list of lone keys, or takes it away (`None`). A press under way is
/// forgotten; a hold's handler hears that it ended (`Listener::let_go`).
pub fn set_modifier(kind: HotkeyKind, trigger: Option<KeyTrigger>) {
    dispatch(|state| {
        let old = state.modifiers.get(&kind).map(|l| l.trigger().press);
        let edges = match (trigger, state.modifiers.get_mut(&kind)) {
            (Some(trigger), Some(listener)) => listener.replace(trigger),
            (Some(trigger), None) => {
                state.modifiers.insert(kind, Listener::new(trigger));
                Vec::new()
            }
            (None, _) => state
                .modifiers
                .remove(&kind)
                .map_or_else(Vec::new, |mut listener| listener.let_go()),
        };
        if let Some(press) = old {
            queue_edges(
                &mut state.pending,
                state.edge_handlers.get(&kind),
                press,
                edges,
            );
        }
    });
}

/// The key tap was off for a while. The poller can report this even without another key.
pub fn note_gap() {
    dispatch(|state| state.step(|listener| (KeyVerdict::Other, listener.note_gap())));
}

/// A disable notice belongs to its own tap. A late one from an old run loop must not
/// release keys held on the new tap. Poller reports use `note_gap` instead.
pub(crate) fn tap_disabled() {
    feed(|listener| (KeyVerdict::Other, listener.note_gap()));
}

/// Retire the tap before disabling its port. An in-flight callback either precedes the
/// release or cannot start another hold, even if a new run loop has already started.
pub(crate) fn set_tap_thread(thread: Option<std::thread::ThreadId>) {
    dispatch(|state| {
        let source = thread.map_or(TapSource::Stopped, TapSource::Running);
        if state.tap != source {
            state.tap = source;
            state.release_all();
        }
    });
}

/// An old loop can exit after its replacement has started. Only retire its own holds.
pub(crate) fn tap_thread_exited() {
    dispatch(|state| {
        if state.tap == TapSource::Running(std::thread::current().id()) {
            state.tap = TapSource::Stopped;
            state.release_all();
        }
    });
}

/// Read one snapshot under the registry lock. The UI never consumes a key event.
pub fn shortcut_hint(kind: HotkeyKind) -> Option<trigger::ShortcutHint> {
    registry()
        .modifiers
        .get(&kind)
        .map(Listener::shortcut_hint)
}

/// A flags-changed event at the key tap: `code` is the modifier that changed, `flags` the
/// `CGEventFlags` now. Each lone-key kind's handler gets what it made of it.
pub fn modifier_flags(code: u16, flags: u64) {
    feed(|listener| (KeyVerdict::Other, listener.flags_changed(code, flags)));
}

/// A key press (`down`) or release at the key tap, `repeat` when the key is held and repeating,
/// `cancel` when it is the cancel key (no chord).
/// `Swallow` when it is a key of a lone-key kind's list: the tap keeps it from the front app.
/// While Settings records a shortcut, nothing is swallowed.
pub fn key_event(code: u16, flags: u64, down: bool, repeat: bool, cancel: bool) -> KeyVerdict {
    feed(|listener| listener.key(code, flags, down, repeat, cancel))
}

/// The lone modifier key that is down now, if any (Dictate's, while it is held).
pub fn held_modifier() -> Option<SideModifier> {
    let registry = registry();
    if registry.paused {
        return None;
    }
    registry.modifiers.values().find_map(Listener::held_side)
}

/// A key press, a system key or a click at the key tap: a lone modifier (or fn) held through
/// it was a chord.
pub fn other_input() {
    feed(|listener| (KeyVerdict::Other, listener.other_input()));
}

/// Steps every lone-key kind's listener and calls the handlers with what they made of it. The
/// strongest verdict wins: one kind swallowing the key keeps it from the app.
fn feed(step: impl Fn(&mut Listener) -> (KeyVerdict, Vec<Edge>)) -> KeyVerdict {
    dispatch(|state| {
        if state.paused
            || (state.tap != TapSource::Unbound
                && state.tap != TapSource::Running(std::thread::current().id()))
        {
            return KeyVerdict::Other;
        }
        state.step(step)
    })
}

impl Registry {
    fn release_all(&mut self) {
        self.step(|listener| (KeyVerdict::Other, listener.let_go()));
    }

    fn step(&mut self, step: impl Fn(&mut Listener) -> (KeyVerdict, Vec<Edge>)) -> KeyVerdict {
        let mut verdict = KeyVerdict::Other;
        for (kind, listener) in &mut self.modifiers {
            let (said, edges) = step(listener);
            verdict = match (verdict, said) {
                (KeyVerdict::Swallow, _) | (_, KeyVerdict::Swallow) => KeyVerdict::Swallow,
                (KeyVerdict::Ignore, _) | (_, KeyVerdict::Ignore) => KeyVerdict::Ignore,
                _ => KeyVerdict::Other,
            };
            queue_edges(
                &mut self.pending,
                self.edge_handlers.get(kind),
                listener.trigger().press,
                edges,
            );
        }
        verdict
    }
}

/// Installs the Carbon event handler once and registers every chord set so far.
pub fn install() {
    #[cfg(target_os = "macos")]
    carbon::install_handler();
    let mut registry = registry();
    registry.installed = true;
    let _ = apply(&registry);
}

/// Sets `kind`'s combos (its own chord first) and registers every kind's again. `Err` when
/// macOS refused that kind's own chord (another app may hold it); the other combos stay
/// registered. Before `install`, or while paused, they are kept and registered later.
pub fn set_chords(kind: HotkeyKind, combos: Vec<(u32, u32)>) -> Result<(), HotkeyKind> {
    let mut registry = registry();
    registry.chords.set(kind, combos);
    match apply(&registry) {
        Err(refused) if refused.contains(&kind) => Err(kind),
        _ => Ok(()),
    }
}

/// While Settings records a shortcut, no chord or lone modifier answers; after, every one does
/// again.
pub fn pause(paused: bool) {
    dispatch(|state| {
        state.paused = paused;
        if paused {
            // Settings can take the release. Do not wait for a later input.
            state.release_all();
        }
        let _ = apply(state);
    });
}

/// Registers what `registry` holds, or nothing while it is paused or not installed. `Err`
/// names each kind whose own chord macOS refused.
fn apply(registry: &Registry) -> Result<(), Vec<HotkeyKind>> {
    let wanted = if registry.installed && !registry.paused {
        registry.chords.registrations()
    } else {
        Vec::new()
    };
    #[cfg(target_os = "macos")]
    {
        let refused = carbon::register_all(&wanted);
        let own_refused: Vec<HotkeyKind> = refused
            .into_iter()
            .filter(|r| r.id == hotkey_id(r.kind, 0))
            .map(|r| r.kind)
            .collect();
        if !own_refused.is_empty() {
            return Err(own_refused);
        }
    }
    let _ = wanted;
    Ok(())
}

/// Tests which drive the process-wide registry or its input queue must run one at a time.
#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use super::trigger::TriggerKey::{self, F18, F20, RightControl};
    use crate::features::dictate::control::{Command, Controller, Phase};
    use std::sync::{Barrier, mpsc};
    use std::thread;

    const DICTATE: HotkeyKind = HotkeyKind::Dictate;
    const LOST: Edge = Edge::Up { clean: false };

    fn held(key: TriggerKey) -> Edge {
        Edge::HoldDown { key, clean: true }
    }

    fn key(key: TriggerKey, down: bool) -> KeyVerdict {
        key_event(key.key_code(), 0, down, false, false)
    }

    /// Stop just before the handler would append F20 Down to the UI queue. The poller can
    /// report a gap in that window. Only Down waits: its thread may also drain the release.
    fn gap_during_down(overlap: bool, before_append: bool) {
        let _guard = TEST_LOCK.lock().unwrap();
        let (send, queue) = mpsc::channel();
        let barrier = Arc::new(Barrier::new(2));
        let gate = Arc::clone(&barrier);
        set_modifier(DICTATE, KeyTrigger::new([F18, F20], PressMode::Hold));
        set_edge_handler(DICTATE, move |edge, mode| {
            if matches!(edge, Edge::HoldDown { key: F20, .. }) {
                gate.wait();
                gate.wait();
            }
            send.send((edge, mode)).unwrap();
        });

        let mut controller = Controller::default();
        if overlap {
            key(F18, true);
            let (edge, mode) = queue.try_recv().unwrap();
            assert_eq!(controller.key(edge, mode, 0), Command::Start);
        }
        let tap = thread::spawn(|| key(F20, true));
        barrier.wait();
        if before_append {
            note_gap();
        }
        barrier.wait();
        assert_eq!(tap.join().unwrap(), KeyVerdict::Swallow);
        if !before_append {
            note_gap();
        }

        let commands: Vec<_> = queue
            .try_iter()
            .map(|(edge, mode)| controller.key(edge, mode, 500))
            .collect();
        // This must already have paused with no further input.
        let phase = controller.phase();
        note_gap();
        key(F20, false);
        key(F18, false);
        set_modifier(DICTATE, None);
        assert_eq!(phase, Phase::Paused);
        let down = if overlap {
            Command::None
        } else {
            Command::Start
        };
        assert_eq!(commands, [down, Command::Pause]);
        assert!(queue.try_recv().is_err(), "late releases must do nothing");
    }

    #[test]
    fn a_gap_cannot_pass_the_first_down() {
        gap_during_down(false, true);
    }

    #[test]
    fn a_gap_cannot_pass_a_down_joining_an_existing_hold() {
        gap_during_down(true, true);
    }

    #[test]
    fn a_gap_after_delivery_also_pauses_both_holds() {
        gap_during_down(false, false);
        gap_during_down(true, false);
    }

    #[test]
    fn a_reentrant_replacement_keeps_the_whole_batch_and_the_old_handler_and_mode() {
        let _guard = TEST_LOCK.lock().unwrap();
        let (send, queue) = mpsc::channel();
        set_modifier(
            DICTATE,
            KeyTrigger::new([RightControl, F20], PressMode::Hold),
        );
        set_edge_handler(DICTATE, move |edge, mode| {
            if matches!(edge, Edge::HoldDown { key: F20, .. }) {
                set_modifier(DICTATE, Some(KeyTrigger::one(F18, PressMode::Tap)));
                let next = send.clone();
                set_edge_handler(DICTATE, move |e, m| next.send(("new", e, m)).unwrap());
                assert_eq!(key(F20, false), KeyVerdict::Other);
                key(F18, true);
                key(F18, false);
            }
            send.send(("old", edge, mode)).unwrap();
        });
        modifier_flags(RightControl.key_code(), (1 << 18) | 0x2000);
        // This press also reveals a missing modifier release in the same listener step.
        key(F20, true);
        set_modifier(DICTATE, None);
        let hold = PressMode::Hold;
        let stale = Edge::HoldUp {
            key: RightControl,
            clean: false,
            flags: 0,
        };
        assert_eq!(
            queue.try_iter().collect::<Vec<_>>(),
            [
                ("old", held(RightControl), hold),
                ("old", held(F20), hold),
                ("old", stale, hold),
                ("old", LOST, hold),
                ("new", Edge::Down, PressMode::Tap),
                ("new", Edge::Up { clean: true }, PressMode::Tap),
            ]
        );
    }

    #[test]
    fn concurrent_gap_and_removal_release_a_pending_hold_just_once() {
        let _guard = TEST_LOCK.lock().unwrap();
        let (send, queue) = mpsc::channel();
        let barrier = Arc::new(Barrier::new(3));
        let gate = Arc::clone(&barrier);
        set_modifier(DICTATE, Some(KeyTrigger::one(F20, PressMode::Hold)));
        set_edge_handler(DICTATE, move |edge, _| {
            if matches!(edge, Edge::HoldDown { .. }) {
                gate.wait();
                gate.wait();
            }
            send.send(edge).unwrap();
        });
        thread::scope(|scope| {
            scope.spawn(|| key(F20, true));
            scope.spawn(|| {
                barrier.wait();
                note_gap();
                barrier.wait();
            });
            barrier.wait();
            set_modifier(DICTATE, None);
            barrier.wait();
        });
        assert_eq!(queue.try_iter().collect::<Vec<_>>(), [held(F20), LOST]);
    }

    #[test]
    fn settings_pause_releases_without_another_input() {
        let _guard = TEST_LOCK.lock().unwrap();
        let (send, queue) = mpsc::channel();
        set_modifier(DICTATE, Some(KeyTrigger::one(F20, PressMode::Hold)));
        set_edge_handler(DICTATE, move |edge, _| send.send(edge).unwrap());
        key(F20, true);
        assert_eq!(queue.try_recv().unwrap(), held(F20));
        pause(true);
        assert_eq!(queue.try_recv().unwrap(), LOST);
        assert_eq!(key(F20, true), KeyVerdict::Other);
        pause(false);
        assert_eq!(key(F20, false), KeyVerdict::Other);
        set_modifier(DICTATE, None);
        assert!(queue.try_recv().is_err());
    }

    #[test]
    fn tap_shutdown_releases_without_input_and_rejects_retired_callbacks() {
        let _guard = TEST_LOCK.lock().unwrap();
        let (send, queue) = mpsc::channel();
        set_modifier(DICTATE, Some(KeyTrigger::one(F20, PressMode::Hold)));
        set_edge_handler(DICTATE, move |edge, _| send.send(edge).unwrap());
        let start = || {
            assert_eq!(key(F20, true), KeyVerdict::Swallow);
            assert_eq!(queue.try_recv().unwrap(), held(F20));
        };
        set_tap_thread(Some(thread::current().id()));
        start();
        thread::spawn(note_gap).join().unwrap();
        assert_eq!(queue.try_recv().unwrap(), LOST);
        start();
        tap_disabled();
        assert_eq!(queue.try_recv().unwrap(), LOST);
        start();
        thread::spawn(|| set_tap_thread(None)).join().unwrap();
        assert_eq!(queue.try_recv().unwrap(), LOST);
        assert_eq!(key(F20, true), KeyVerdict::Other);
        set_tap_thread(Some(thread::current().id()));
        start();
        thread::spawn(|| {
            // A callback or loop exit from a retired tap cannot touch this hold.
            assert_eq!(key(F20, true), KeyVerdict::Other);
            tap_disabled();
            tap_thread_exited();
        })
        .join()
        .unwrap();
        assert!(queue.try_recv().is_err());
        tap_thread_exited();
        assert_eq!(queue.try_recv().unwrap(), LOST);
        set_modifier(DICTATE, None);
        registry().tap = TapSource::Unbound;
    }

    #[test]
    fn a_panicking_handler_does_not_strand_its_release_or_the_next_producer() {
        let _guard = TEST_LOCK.lock().unwrap();
        let (send, queue) = mpsc::channel();
        set_modifier(DICTATE, Some(KeyTrigger::one(F20, PressMode::Hold)));
        set_edge_handler(DICTATE, move |edge, _| {
            if matches!(edge, Edge::HoldDown { .. }) {
                note_gap();
                panic!("failed handoff");
            }
            send.send(edge).unwrap();
        });
        assert!(std::panic::catch_unwind(|| key(F20, true)).is_err());
        assert_eq!(queue.try_recv().unwrap(), LOST);
        set_modifier(DICTATE, None);
        let (send, next) = mpsc::channel();
        after_edges(move || send.send(()).unwrap());
        next.try_recv().unwrap();
    }

    const OPT_SHIFT: u32 = (1 << 11) | (1 << 9);
    const CTRL_OPT: u32 = (1 << 12) | (1 << 11);

    #[test]
    fn annotate_and_capture_chords_register_side_by_side_under_their_own_ids() {
        let mut chords = Chords::default();
        chords.set(
            HotkeyKind::Record,
            vec![(1, OPT_SHIFT), (1, CTRL_OPT | (1 << 9))],
        );
        chords.set(HotkeyKind::Capture, vec![(8, OPT_SHIFT)]);
        let registered = chords.registrations();
        assert_eq!(
            registered,
            vec![
                Registration {
                    kind: HotkeyKind::Record,
                    id: 1,
                    code: 1,
                    mods: OPT_SHIFT
                },
                Registration {
                    kind: HotkeyKind::Record,
                    id: 4,
                    code: 1,
                    mods: CTRL_OPT | (1 << 9)
                },
                Registration {
                    kind: HotkeyKind::Capture,
                    id: 100,
                    code: 8,
                    mods: OPT_SHIFT
                },
            ]
        );
        for r in &registered {
            assert_eq!(kind_of(r.id), Some(r.kind));
        }
    }

    /// Dictate's lone keys answer through the same registry as the chords: one handler per
    /// kind, a function key of the list kept from the app, and nothing (nor any key kept) while
    /// Settings records a shortcut or once the key is off the list.
    #[test]
    fn a_lone_key_kind_gets_its_edges_and_none_while_paused_or_removed() {
        use std::sync::Mutex as M;
        static SEEN: M<Vec<Edge>> = M::new(Vec::new());
        let _guard = TEST_LOCK.lock().unwrap();
        let keys = [TriggerKey::RightControl, TriggerKey::F18];
        let trigger = KeyTrigger::new(keys, PressMode::Hold).unwrap();
        set_modifier(HotkeyKind::Dictate, Some(trigger.clone()));
        set_edge_handler(HotkeyKind::Dictate, |edge, press| {
            assert_eq!(press, PressMode::Hold);
            // A handler can call the registry again, including during gap delivery.
            let _ = shortcut_hint(HotkeyKind::Dictate);
            SEEN.lock().unwrap().push(edge);
        });
        assert_eq!(shortcut_hint(HotkeyKind::Dictate).map(|h| h.trigger), Some(trigger));
        let down = (1 << 18) | 0x2000;
        modifier_flags(62, down);
        other_input();
        modifier_flags(62, 0);
        assert_eq!(key_event(79, 0, true, false, false), KeyVerdict::Swallow);
        assert_eq!(key_event(79, 0, false, false, false), KeyVerdict::Swallow);
        assert_eq!(key_event(79, 0, true, false, false), KeyVerdict::Swallow);
        note_gap();
        note_gap();
        assert_eq!(SEEN.lock().unwrap().last(), Some(&Edge::Up { clean: false }));
        pause(true);
        modifier_flags(62, down);
        modifier_flags(62, 0);
        assert_eq!(key_event(79, 0, true, false, false), KeyVerdict::Other);
        assert_eq!(key_event(79, 0, false, false, false), KeyVerdict::Other);
        pause(false);
        set_modifier(
            HotkeyKind::Dictate,
            Some(KeyTrigger::one(TriggerKey::RightControl, PressMode::Hold)),
        );
        assert_eq!(key_event(79, 0, true, false, false), KeyVerdict::Other);
        assert_eq!(key_event(79, 0, false, false, false), KeyVerdict::Other);
        set_modifier(HotkeyKind::Dictate, None);
        modifier_flags(62, down);
        assert_eq!(
            *SEEN.lock().unwrap(),
            [
                Edge::HoldDown { key: TriggerKey::RightControl, clean: true },
                Edge::Chord,
                Edge::HoldUp { key: TriggerKey::RightControl, clean: false, flags: 0 },
                Edge::HoldDown { key: TriggerKey::F18, clean: true },
                Edge::HoldUp { key: TriggerKey::F18, clean: true, flags: 0 },
                Edge::HoldDown { key: TriggerKey::F18, clean: true },
                Edge::Up { clean: false }
            ]
        );
        assert_eq!(kind_of(hotkey_id(HotkeyKind::Dictate, 0)), Some(HotkeyKind::Dictate));
    }

    #[test]
    fn a_capture_chord_on_record_s_combo_never_takes_it_from_record() {
        let mut chords = Chords::default();
        chords.set(HotkeyKind::Record, vec![(1, OPT_SHIFT)]);
        chords.set(HotkeyKind::Capture, vec![(1, OPT_SHIFT)]);
        let registered = chords.registrations();
        assert_eq!(registered.len(), 1);
        assert_eq!(registered[0].kind, HotkeyKind::Record);
    }
}
