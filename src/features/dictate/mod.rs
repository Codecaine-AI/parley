//! Dictate, Parley's speech-to-text mode. A tap of the Dictate key (Right Option, Right Control
//! in Parley Dev) starts a dictation and a second tap puts the words into the focused field;
//! `"dictateMode": "hold"` makes it hold to talk. The key is one trigger of the one hotkey
//! registry (`crate::shared::hotkeys`, a lone modifier on the key tap).
//!
//! 1. `control`: what each press, Esc or bar button does. Esc pauses, a second Esc cancels and
//!    the key resumes, by the one bar's rule (`crate::pause`).
//! 2. `Recording`: the microphone streams to `shared::speech` while the dictation listens, and
//!    not while it is paused.
//! 3. `deliver`: the words from `shared::speech` (Deepgram with its key on this Mac, else Apple
//!    Speech) go into the focused field (`insert`) and wait in the local queue (`queue`).
//!
//! Dictate builds only on `crate::shared` and the bar's pause rule, never on Annotate's or
//! Capture's modules.

pub mod cleanup;
#[cfg(debug_assertions)]
#[path = "../../../tools/dictate-e2e/harness.rs"]
mod e2e;
pub mod control;
mod focus;
pub use focus::warm_up;
pub mod insert;
pub mod queue;

use std::path::{Path, PathBuf};
#[cfg(test)]
use std::time::Duration;
use std::time::{Instant, SystemTime};

use crate::shared::log::parley_log;
use crate::shared::speech::mic::{Finish, Route, Take};
use crate::shared::speech::{self, Heard, Stream};

use self::insert::Plan;
use self::queue::{Delivery, Dictation};

/// Dictation metadata travels with the single microphone, even while another mode owns
/// the bar. The speech engine and delivery are started only by an explicit Finish.
pub struct Recording {
    pub mic: Take,
    pub started_at_ms: u64,
    pub started: Instant,
    cleanup_generation: Option<u64>,
    focus: focus::Guard,
}

impl Recording {
    pub fn start() -> anyhow::Result<Self> {
        let started = Instant::now();
        let (focus, ready) = focus::Guard::start();
        #[cfg(debug_assertions)]
        let mic = match e2e::source().map_err(anyhow::Error::msg)? {
            Some(stream) => Take::fixture(started, stream),
            None => Take::open(started, Route::Dictate, ready)?,
        };
        #[cfg(not(debug_assertions))]
        let mic = Take::open(started, Route::Dictate, ready)?;
        let mut recording = Self::new(started, mic, focus);
        recording.enter_dictate();
        Ok(recording)
    }

    pub fn screen(started: Instant) -> anyhow::Result<Self> {
        // Even a screen-first take can end as a mixed Dictate recovery.
        let (focus, ready) = focus::Guard::start();
        Ok(Self::new(started, Take::open(started, Route::Screen, ready)?, focus))
    }

    fn new(started: Instant, mic: Take, focus: focus::Guard) -> Self {
        Self {
            mic,
            started_at_ms: unix_ms(SystemTime::now()),
            started,
            cleanup_generation: None,
            focus,
        }
    }

    pub fn has_dictation(&self) -> bool {
        self.cleanup_generation.is_some()
    }

    pub fn enter_dictate(&mut self) {
        self.cleanup_generation.get_or_insert_with(cleanup::begin);
        self.focus.check();
        let _ = std::thread::Builder::new()
            .name("parley-dictate-web".into())
            .spawn(insert::enable_web_accessibility);
    }

    pub fn prepare_screen(&mut self, at: Instant) {
        self.mic.prepare_screen(at);
        self.focus.check();
    }

    pub fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.change_route(
            Instant::now(),
            if paused {
                Route::Paused
            } else {
                Route::Dictate
            },
        );
    }

    pub fn change_route(&mut self, at: Instant, route: Route) {
        self.mic.change(at, route);
        self.focus.check();
    }

    /// Only an explicit annotation Finish can leave unmatched speech on this Mac.
    pub fn finish_annotation(self) -> anyhow::Result<(speech::mic::Parts, Option<&'static str>)> {
        let parts = self.mic.finish(Finish::Annotation)?;
        let notice = if parts.speech.is_empty() {
            None
        } else {
            match save_unmatched(&parts.speech, &recovery_dir(), self.focus, &parts.speech_spans) {
                Ok(Some(_)) => Some("Dictate audio saved in Private Speech"),
                Ok(None) => Some("Could not verify safe focus. No private copy saved"),
                Err(error) => {
                    // A local disk failure must not throw away the synchronized narration too.
                    parley_log(format!("Private speech could not be saved: {error:#}"));
                    Some("Could not save private speech")
                }
            }
        };
        Ok((parts, notice))
    }
}

pub fn recovery_dir() -> PathBuf {
    queue::root().with_file_name("private-speech")
}

fn save_unmatched(
    stream: &Stream,
    dir: &Path,
    focus: focus::Guard,
    spans: &[std::ops::Range<Instant>],
) -> anyhow::Result<Option<PathBuf>> {
    use std::os::unix::fs::DirBuilderExt;
    if stream.is_empty() || !focus.allows(spans) {
        return Ok(None);
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    stream.write_wav(dir).map(Some)
}

fn unix_ms(at: SystemTime) -> u64 {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// How a dictation ended, as the bar shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// A line for the bar; `None` when the words simply went in.
    pub message: Option<String>,
    pub failed: bool,
    /// Its file in the queue, when it was queued.
    pub queued: Option<PathBuf>,
}

impl Outcome {
    fn failed(message: impl Into<String>) -> Self {
        Self {
            message: Some(message.into()),
            failed: true,
            queued: None,
        }
    }
}

/// What delivery asks of the Mac. `Live` is the real one.
pub trait Outside {
    /// An Accessibility element.
    type Element;
    /// The focused element and what it is, or `None` when nothing has focus.
    fn focused(&self) -> Option<(Self::Element, insert::Field)>;
    fn same(&self, a: &Self::Element, b: &Self::Element) -> bool;
    /// `element`'s selection, or `None` when it cannot be read.
    fn caret(&self, element: &Self::Element) -> Option<insert::Caret>;
    /// `element`'s length in characters, if it says (never its text).
    fn char_count(&self, element: &Self::Element) -> Option<usize>;
    /// Replaces `element`'s selection by Accessibility. `Err(true)` when the app may have taken
    /// the words anyway (it did not answer in time); `Err(false)` when it refused them.
    fn write_selection(&self, element: &Self::Element, text: &str) -> Result<(), bool>;
    /// How a paste reaches `element`'s app (`insert::Route` on the Mac).
    type Route;
    /// Finds the route; sends nothing. On the Mac it walks the app's menus, which takes time.
    fn paste_route(&self, element: &Self::Element) -> Result<Self::Route, String>;
    /// The focused element and what the last check before a paste needs, read as quickly as
    /// the system allows (`insert::focus_now`).
    fn focus_now(&self) -> Option<(Self::Element, insert::Field)>;
    /// Sends the paste by `route`.
    fn dispatch(&self, route: &Self::Route) -> Result<(), String>;
    /// The clipboard (`insert::Pasteboard`).
    fn clipboard_count(&self) -> i64;
    fn clipboard_snapshot(&self) -> insert::Snapshot;
    fn clipboard_write(&self, text: &str) -> Option<i64>;
    fn clipboard_restore(&self, snapshot: &insert::Snapshot);
    /// Leaves `text` on the clipboard.
    fn copy(&self, text: &str) -> Result<(), String> {
        self.clipboard_write(text)
            .map(|_| ())
            .ok_or_else(|| "the clipboard did not take the words".to_owned())
    }
    /// The pause between two reads of the caret (`insert::CONFIRM_EVERY`).
    fn wait(&self);
}

/// Where the words ended up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Put {
    /// In the field, and the caret confirmed it: by `Delivery::Accessibility` or `Paste`.
    Inserted(Delivery),
    /// On the clipboard (`Delivery::Clipboard`), or nowhere if the copy failed; `why` is the
    /// bar's line, and `failed` whether the user expected them in a field.
    Copied { why: &'static str, failed: bool },
    /// A paste that was not confirmed left the words on the clipboard already. Failed.
    LeftOnClipboard,
    /// Neither confirmed nor on the clipboard (something newer was copied): only the queue.
    Queued,
    /// A password field: nowhere.
    Refused,
}

/// One dictation's words, as speech gave them, into the focused field and the queue in
/// `queue_dir`. Words for a password field go nowhere, and are not queued.
///
/// The field checked is the one written to. No answer of a write or a paste is trusted; the
/// caret confirms it (`insert::confirms`):
///
/// - A web or Electron field (or one whose parents cannot be followed): no write, a paste.
/// - A native field whose caret cannot be read: no write (it could not be confirmed), a paste.
/// - A native write the caret confirms: done. One the app took with success but the caret did
///   not move: it was ignored, so a paste. One that timed out or moved the caret elsewhere:
///   unknown, so no paste (never two copies); the words go on the clipboard.
/// - Before a paste the focus is checked again (`insert::recheck`). A paste the caret does not
///   confirm leaves the words on the clipboard.
///
/// Anything not confirmed shows on the bar as failed, and is queued.
#[cfg(test)]
pub fn deliver<O: Outside>(
    outside: &O,
    queue_dir: &Path,
    heard: &Heard,
    started_at_ms: u64,
    duration_ms: u64,
) -> Outcome {
    deliver_prepared(outside, queue_dir, heard, None, started_at_ms, duration_ms)
}

fn deliver_prepared<O: Outside>(outside: &O, queue_dir: &Path, heard: &Heard,
    candidate: Option<&cleanup::Candidate>, started_at_ms: u64, duration_ms: u64) -> Outcome {
    let text = candidate.filter(|c| c.is_current()).map_or(heard.transcript.text.trim(), |c| c.text());
    if text.is_empty() {
        return Outcome::failed(match &heard.transcript.missing {
            Some(missing) => format!("No words: {}", missing.reason.trim_end_matches('.')),
            None => "Heard no words".to_owned(),
        });
    }
    let focused = outside.focused();
    let field = focused
        .as_ref()
        .map_or_else(insert::Field::default, |(_, field)| field.clone());
    let put = match (insert::plan(&field), &focused) {
        (Plan::Refuse, _) => Put::Refused,
        (Plan::Accessibility, Some((element, _))) => write(outside, element, text),
        (Plan::Paste, Some((element, _))) => paste(outside, element, text, field.web),
        _ => Put::Copied {
            why: "Copied: no text field has focus",
            failed: false,
        },
    };
    let (delivery, mut message, failed) = match put {
        Put::Refused => {
            parley_log("Dictate: a password field or manager has focus; nothing inserted");
            return Outcome::failed("Not inserted: a password field has focus");
        }
        Put::Inserted(delivery) => (delivery, None, false),
        Put::Copied { why, failed } => match outside.copy(text) {
            Ok(()) => (Delivery::Clipboard, Some(why), failed),
            Err(error) => {
                parley_log(format!("Dictate: copy failed: {error}"));
                (Delivery::None, Some("Not inserted: kept in the queue"), true)
            }
        },
        Put::LeftOnClipboard => (Delivery::Clipboard, Some(NOT_CONFIRMED), true),
        Put::Queued => (Delivery::None, Some("Not inserted: kept in the queue"), true),
    };
    if let Some(candidate) = candidate {
        cleanup::remember(candidate, heard.transcript.text.trim());
    }
    let dictation = Dictation {
        id: format!("{started_at_ms:x}{:x}", std::process::id()),
        started_at_ms,
        duration_ms,
        text: text.to_owned(),
        engine: heard.engine.id().to_owned(),
        fallback: heard.fallback.clone(),
        app: field.bundle_id.clone(),
        delivery,
    };
    let queued = match queue::enqueue(queue_dir, &dictation) {
        Ok(path) => {
            crate::shared::hub::nudge();
            Some(path)
        }
        Err(error) => {
            parley_log(format!("Dictate: not queued: {error}"));
            if delivery == Delivery::None {
                message = Some("Not inserted: the words could not be saved");
            }
            None
        }
    };
    // `delivery` is the path that really put the words in (confirmed), or where they wait.
    parley_log(format!(
        "Dictate: {} words by {}{} into {} ({delivery:?})",
        text.split_whitespace().count(),
        heard.engine.title(),
        heard
            .fallback
            .as_deref()
            .map(|reason| format!(" ({reason})"))
            .unwrap_or_default(),
        field.bundle_id.as_deref().unwrap_or("no app"),
    ));
    Outcome {
        message: message.map(str::to_owned),
        failed,
        queued,
    }
}

/// Reads `element`'s caret until it confirms `text` went over `before`, or the time is up.
fn watch<O: Outside>(outside: &O, element: &O::Element, before: insert::Caret, text: &str) -> insert::Seen {
    let mut seen = insert::Seen::Unknown;
    for attempt in 0..insert::CONFIRM_TRIES {
        if attempt > 0 {
            outside.wait();
        }
        seen = insert::confirms(before, outside.caret(element), text);
        if seen == insert::Seen::Confirmed {
            break;
        }
    }
    seen
}

/// Watches `element` after a paste for the time Transcriber gives an editor
/// (`insert::CONFIRM_TRIES`). `before`: its caret and length before the paste.
///
/// - Confirmed: the caret sits just past the words, or the length grew by at least half the
///   words (an editor may fold spaces; nothing else types in these 700 ms). Only lengths are
///   read, never text.
/// - Unverifiable: a web or Electron field that shows neither caret nor length before the
///   paste. The paste went to the checked field, so it counts as done after the full wait,
///   as Transcriber treats editors without caret metadata.
/// - Unconfirmed: anything else, as a native field without a caret, or a field that can be
///   read and shows no sign of the words.
fn observe<O: Outside>(
    outside: &O,
    element: &O::Element,
    before: (Option<insert::Caret>, Option<usize>),
    text: &str,
    web: bool,
) -> insert::Check {
    let words = text.encode_utf16().count();
    for attempt in 0..insert::CONFIRM_TRIES {
        if attempt > 0 {
            outside.wait();
        }
        let caret = before
            .0
            .is_some_and(|b| insert::confirms(b, outside.caret(element), text) == insert::Seen::Confirmed);
        let grew = before.1.is_some_and(|b| {
            outside
                .char_count(element)
                .is_some_and(|now| now >= b && 2 * (now - b) >= words)
        });
        if caret || grew {
            return insert::Check::Confirmed;
        }
    }
    if web && before.0.is_none() && before.1.is_none() {
        insert::Check::Unverifiable
    } else {
        insert::Check::Unconfirmed
    }
}

const NOT_CONFIRMED: &str = "Not confirmed: the words are on the clipboard";

/// A native field: the Accessibility write, confirmed by the caret.
fn write<O: Outside>(outside: &O, element: &O::Element, text: &str) -> Put {
    let Some(before) = outside.caret(element) else {
        parley_log("Dictate: the field's caret cannot be read; pasting instead of a write");
        return paste(outside, element, text, false);
    };
    let answer = outside.write_selection(element, text);
    if answer == Err(false) {
        parley_log("Dictate: the field refused the write; pasting");
        return paste(outside, element, text, false);
    }
    match watch(outside, element, before, text) {
        insert::Seen::Confirmed => Put::Inserted(Delivery::Accessibility),
        insert::Seen::Unchanged if answer.is_ok() => {
            parley_log("Dictate: the write answered success but changed nothing; pasting");
            paste(outside, element, text, false)
        }
        _ => {
            parley_log("Dictate: the write was not confirmed; no paste, so never two copies");
            Put::Copied {
                why: NOT_CONFIRMED,
                failed: true,
            }
        }
    }
}

/// A paste, only if `checked` still has focus and is still no password field, then watched
/// (`observe`). The focus moved: the words stay on the clipboard. A password field has focus
/// now: nothing. `web`: the field is a web or Electron one.
fn paste<O: Outside>(outside: &O, checked: &O::Element, text: &str, web: bool) -> Put {
    let now = outside.focused();
    match insert::recheck(checked, now.as_ref().map(|(e, f)| (e, f)), |a, b| outside.same(a, b)) {
        insert::Recheck::Refuse => return Put::Refused,
        insert::Recheck::Moved => {
            parley_log("Dictate: the focus moved before the paste; the words stay on the clipboard");
            return Put::Copied {
                why: "Not inserted: the focus moved; the words are on the clipboard",
                failed: true,
            };
        }
        insert::Recheck::Paste => {}
    }
    let before = (outside.caret(checked), outside.char_count(checked));
    // The route first (the menu walk takes time), then the clipboard, then the last look at
    // the focus right before the paste goes out.
    let route = match outside.paste_route(checked) {
        Ok(route) => route,
        Err(error) => {
            parley_log(format!("Dictate: no way to paste: {error}"));
            return Put::Copied {
                why: "Not inserted: the words are on the clipboard",
                failed: true,
            };
        }
    };
    let last_check = || {
        let now = outside.focus_now();
        insert::recheck(checked, now.as_ref().map(|(e, f)| (e, f)), |a, b| outside.same(a, b))
    };
    let confirm = |_: &mut Board<'_, O>| observe(outside, checked, before, text, web);
    let sent = insert::paste(
        &mut Board(outside),
        text,
        last_check,
        || outside.dispatch(&route),
        confirm,
    );
    if let Ok(pasted) = &sent
        && pasted.clipboard == insert::Clipboard::KeptNewer
    {
        parley_log("Dictate: the clipboard changed during the paste; the newer copy stays");
    }
    match sent {
        Ok(pasted) if pasted.check == insert::Check::Confirmed => Put::Inserted(Delivery::Paste),
        Ok(pasted) if pasted.check == insert::Check::Unverifiable => {
            parley_log("Dictate: Paste, not verified: the field shows neither caret nor length");
            Put::Inserted(Delivery::PasteUnverified)
        }
        Ok(pasted) => {
            parley_log("Dictate: the paste was not confirmed by the caret or the length");
            match pasted.clipboard {
                // The words are already on the clipboard.
                insert::Clipboard::KeptWords => Put::LeftOnClipboard,
                // Something newer was copied: it is not overwritten.
                _ => Put::Queued,
            }
        }
        Err(insert::Stopped::Refused) => Put::Refused,
        Err(insert::Stopped::Moved) => {
            parley_log("Dictate: the focus moved right before the paste; the words stay on the clipboard");
            Put::Copied {
                why: "Not inserted: the focus moved; the words are on the clipboard",
                failed: true,
            }
        }
        Err(insert::Stopped::NotSent(error)) => {
            parley_log(format!("Dictate: paste failed: {error}"));
            Put::Copied {
                why: "Not inserted: the words are on the clipboard",
                failed: true,
            }
        }
    }
}

/// `Outside`'s clipboard as `insert::paste` needs it.
struct Board<'a, O>(&'a O);

impl<O: Outside> insert::Pasteboard for Board<'_, O> {
    fn change_count(&self) -> i64 {
        self.0.clipboard_count()
    }
    fn snapshot(&self) -> insert::Snapshot {
        self.0.clipboard_snapshot()
    }
    fn write_text(&mut self, text: &str) -> Option<i64> {
        self.0.clipboard_write(text)
    }
    fn restore(&mut self, snapshot: &insert::Snapshot) {
        self.0.clipboard_restore(snapshot);
    }
}

#[cfg(target_os = "macos")]
pub use live::finish_live;

#[cfg(target_os = "macos")]
mod live {
    use super::insert::{self, MacPasteboard, Pasteboard};
    use super::{Outcome, Outside, Recording, queue};
    use std::time::Instant;
    use crate::shared::speech;

    /// The real Mac.
    pub(crate) struct Live;

    impl Outside for Live {
        type Element = insert::Owned;

        /// An Electron app (T3 Code) that has not built its Accessibility tree yet is asked
        /// to now, and given up to `TREE_WAIT` for the field's caret to show: with the
        /// tree, the composer has a caret and a length that confirm the paste. The dictation
        /// may have started in another app (Capture opens T3 Code as it starts one).
        fn focused(&self) -> Option<(insert::Owned, insert::Field)> {
            const TREE_WAIT: usize = 25;
            if insert::enable_web_accessibility() {
                for _ in 0..TREE_WAIT {
                    if insert::focused().is_some_and(|(e, _)| insert::caret(&e).is_some()) {
                        break;
                    }
                    std::thread::sleep(insert::CONFIRM_EVERY);
                }
            }
            insert::focused()
        }

        fn char_count(&self, element: &insert::Owned) -> Option<usize> {
            insert::char_count(element)
        }

        fn same(&self, a: &insert::Owned, b: &insert::Owned) -> bool {
            insert::same_element(a, b)
        }

        fn caret(&self, element: &insert::Owned) -> Option<insert::Caret> {
            insert::caret(element)
        }

        fn write_selection(&self, element: &insert::Owned, text: &str) -> Result<(), bool> {
            insert::write_selection(element, text).map_err(|status| status == insert::AX_TIMED_OUT)
        }

        type Route = insert::Route;

        fn paste_route(&self, element: &insert::Owned) -> Result<insert::Route, String> {
            insert::paste_route(element)
        }

        fn focus_now(&self) -> Option<(insert::Owned, insert::Field)> {
            insert::focus_now()
        }

        fn dispatch(&self, route: &insert::Route) -> Result<(), String> {
            insert::dispatch(route)
        }

        fn clipboard_count(&self) -> i64 {
            MacPasteboard.change_count()
        }

        fn clipboard_snapshot(&self) -> insert::Snapshot {
            MacPasteboard.snapshot()
        }

        fn clipboard_write(&self, text: &str) -> Option<i64> {
            MacPasteboard.write_text(text)
        }

        fn clipboard_restore(&self, snapshot: &insert::Snapshot) {
            MacPasteboard.restore(snapshot);
        }

        fn wait(&self) {
            std::thread::sleep(insert::CONFIRM_EVERY);
        }
    }

    /// Stops `recording`, transcribes what speech was fed and delivers it. Runs off the main
    /// thread: the transcript can take seconds.
    pub fn finish_live(recording: Recording) -> Outcome {
        #[cfg(debug_assertions)]
        let finish_started = Instant::now();
        let generation = recording.cleanup_generation.expect("Dictate owns the bar");
        let started_at_ms = recording.started_at_ms;
        let mixed = recording.mic.had_screen();
        let (stream, spans) = match recording.mic.finish(super::Finish::Dictation) {
            Ok(parts) => (parts.speech, parts.speech_spans),
            Err(error) => {
                super::parley_log(format!("Dictate: microphone: {error}"));
                return Outcome::failed("The microphone did not open");
            }
        };
        let duration_ms = stream.len() as u64 / 16;
        // Only a mixed take with no transcript needs a local audio fallback. A refusal
        // during delivery is final and never creates a recovery copy.
        let failed_transcript = |message: &str| {
            if mixed
                && !stream.is_empty()
                && let Ok(Some(_)) = super::save_unmatched(
                    &stream, &super::recovery_dir(), recording.focus, &spans,
                )
            {
                return Outcome::failed("No transcript. Audio saved in Private Speech");
            }
            Outcome::failed(message)
        };
        let scratch = std::env::temp_dir().join("parley-dictate");
        let source = match stream.finish_dictation(&scratch, speech::prefers_deepgram()) {
            Ok(heard) => heard,
            Err(error) => {
                super::parley_log(format!("Dictate: no audio file: {error:#}"));
                return failed_transcript("Not transcribed: the audio could not be saved");
            }
        };
        if mixed && source.heard.transcript.text.trim().is_empty() {
            return failed_transcript("Heard no words");
        }
        #[cfg(debug_assertions)]
        let raw = source.heard.transcript.text.clone();
        let ready = Instant::now();
        let (heard, candidate) = super::cleanup::prepare(source, generation, ready, duration_ms);
        let outcome = super::deliver_prepared(&Live, &queue::root(), &heard, candidate.as_ref(), started_at_ms, duration_ms);
        #[cfg(debug_assertions)]
        super::e2e::report(&raw, &heard, candidate.as_ref(), &outcome, finish_started.elapsed());
        outcome
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TranscriptData;
    use crate::shared::speech::Engine;
    use insert::Caret;
    use std::cell::{Cell, RefCell};

    /// A fake Accessibility tree and clipboard. Each read of the focus takes the next of
    /// `focus` (the last one stays); an element is a number, `None` means nothing has focus.
    /// The focused field has one caret; a write or a paste that lands moves it past the words.
    struct Fake {
        focus: RefCell<Vec<Option<(u32, insert::Field)>>>,
        caret: Cell<Option<Caret>>,
        /// `AXNumberOfCharacters`, when the field says.
        chars: Cell<Option<usize>>,
        write: Result<(), bool>,
        /// The app really takes a write (T3 Code's composer answers success and does not).
        write_lands: bool,
        /// The write moves the caret here instead, a place the words do not explain.
        write_jumps: Option<Caret>,
        send: Result<(), String>,
        copy_fails: bool,
        paste_lands: bool,
        asked: RefCell<Vec<String>>,
        /// Every step of a paste, in order: route, clipboard, focus, dispatch, restore.
        calls: RefCell<Vec<&'static str>>,
        clipboard: RefCell<String>,
        clipboard_count: Cell<i64>,
    }

    impl Fake {
        fn new(field: insert::Field) -> Self {
            let focus = (field != insert::Field::default()).then_some((1, field));
            Self::moving(vec![focus])
        }

        fn moving(focus: Vec<Option<(u32, insert::Field)>>) -> Self {
            Self {
                focus: RefCell::new(focus),
                caret: Cell::new(Some(Caret {
                    location: 5,
                    length: 0,
                })),
                chars: Cell::new(None),
                write: Ok(()),
                write_lands: true,
                write_jumps: None,
                send: Ok(()),
                copy_fails: false,
                paste_lands: true,
                asked: RefCell::default(),
                calls: RefCell::default(),
                clipboard: RefCell::new("mine".into()),
                clipboard_count: Cell::new(0),
            }
        }

        fn land(&self, text: &str) {
            if let Some(n) = self.chars.get() {
                self.chars.set(Some(n + text.encode_utf16().count()));
            }
            if let Some(at) = self.caret.get() {
                self.caret.set(Some(Caret {
                    location: at.location + text.encode_utf16().count(),
                    length: 0,
                }));
            }
        }

        fn asked(&self) -> Vec<String> {
            self.asked.borrow().clone()
        }
    }

    impl Outside for Fake {
        type Element = u32;
        fn focused(&self) -> Option<(u32, insert::Field)> {
            let mut focus = self.focus.borrow_mut();
            if focus.len() > 1 {
                focus.remove(0)
            } else {
                focus[0].clone()
            }
        }
        fn same(&self, a: &u32, b: &u32) -> bool {
            a == b
        }
        fn caret(&self, _: &u32) -> Option<Caret> {
            self.caret.get()
        }
        fn char_count(&self, _: &u32) -> Option<usize> {
            self.chars.get()
        }
        fn write_selection(&self, element: &u32, text: &str) -> Result<(), bool> {
            self.asked.borrow_mut().push(format!("write {text} to {element}"));
            if let Some(jump) = self.write_jumps {
                self.caret.set(Some(jump));
            } else if self.write_lands && self.write != Err(false) {
                self.land(text);
            }
            self.write
        }
        type Route = ();
        fn paste_route(&self, _: &u32) -> Result<(), String> {
            self.calls.borrow_mut().push("route");
            Ok(())
        }
        fn focus_now(&self) -> Option<(u32, insert::Field)> {
            self.calls.borrow_mut().push("focus");
            self.focused()
        }
        fn dispatch(&self, _: &()) -> Result<(), String> {
            self.send.clone()?;
            self.calls.borrow_mut().push("dispatch");
            let text = self.clipboard.borrow().clone();
            self.asked.borrow_mut().push(format!("paste {text}"));
            if self.paste_lands {
                self.land(&text);
            }
            Ok(())
        }
        fn clipboard_count(&self) -> i64 {
            self.clipboard_count.get()
        }
        fn clipboard_snapshot(&self) -> insert::Snapshot {
            vec![vec![("public.utf8-plain-text".into(), self.clipboard.borrow().as_bytes().to_vec())]]
        }
        fn clipboard_write(&self, text: &str) -> Option<i64> {
            self.calls.borrow_mut().push("clipboard");
            *self.clipboard.borrow_mut() = text.to_owned();
            self.clipboard_count.set(self.clipboard_count.get() + 1);
            Some(self.clipboard_count.get())
        }
        fn clipboard_restore(&self, snapshot: &insert::Snapshot) {
            self.calls.borrow_mut().push("restore");
            *self.clipboard.borrow_mut() = String::from_utf8_lossy(&snapshot[0][0].1).into_owned();
            self.clipboard_count.set(self.clipboard_count.get() + 1);
        }
        fn copy(&self, text: &str) -> Result<(), String> {
            self.asked.borrow_mut().push(format!("copy {text}"));
            if self.copy_fails {
                return Err("refused".into());
            }
            *self.clipboard.borrow_mut() = text.to_owned();
            Ok(())
        }
        fn wait(&self) {}
    }

    fn text_field(role: &str, web: bool) -> insert::Field {
        insert::Field {
            role: Ok(Some(role.into())),
            settable: true,
            web,
            bundle_id: Some("com.google.Chrome".into()),
            ..insert::Field::default()
        }
    }

    fn password() -> insert::Field {
        insert::Field {
            subrole: Ok(Some("AXSecureTextField".into())),
            ..text_field("AXTextField", false)
        }
    }

    fn heard(text: &str, engine: Engine, fallback: Option<&str>) -> Heard {
        Heard {
            transcript: TranscriptData {
                source: "x".into(),
                text: text.into(),
                ..Default::default()
            },
            engine,
            fallback: fallback.map(str::to_owned),
        }
    }

    fn one(fake: &Fake, dir: &Path, text: &str, at: u64) -> Outcome {
        deliver(fake, dir, &heard(text, Engine::Deepgram, None), at, 1)
    }

    #[test]
    fn the_words_go_in_and_stay_in_the_queue_with_no_hub() {
        let dir = queue::tests::temp("deliver");
        let fake = Fake::new(text_field("AXTextArea", true));
        let outcome = deliver(
            &fake,
            &dir,
            &heard(" Hello there. ", Engine::Apple, Some("no DEEPGRAM_API_KEY")),
            1_800_000_000_000,
            2_400,
        );
        assert_eq!((outcome.message.as_deref(), outcome.failed), (None, false));
        assert_eq!(fake.asked(), ["paste Hello there."]);
        let waiting = queue::pending(&dir);
        assert_eq!(waiting.len(), 1);
        assert_eq!(Some(&waiting[0].0), outcome.queued.as_ref());
        let queued = &waiting[0].1;
        assert_eq!(
            (
                queued.text.as_str(),
                queued.engine.as_str(),
                queued.fallback.as_deref(),
                queued.delivery,
                queued.duration_ms,
                queued.app.as_deref()
            ),
            (
                "Hello there.",
                "apple",
                Some("no DEEPGRAM_API_KEY"),
                Delivery::Paste,
                2_400,
                Some("com.google.Chrome")
            )
        );
        // A second dictation joins it; nothing took the first.
        deliver(&fake, &dir, &heard("More.", Engine::Deepgram, None), 1_800_000_009_000, 900);
        assert_eq!(queue::pending(&dir).len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_confirmed_native_write_is_not_pasted() {
        let dir = queue::tests::temp("native");
        let fake = Fake::new(text_field("AXTextField", false));
        let outcome = one(&fake, &dir, "one", 1);
        assert_eq!(fake.asked(), ["write one to 1"]);
        assert!(!outcome.failed);
        assert_eq!(queue::pending(&dir)[0].1.delivery, Delivery::Accessibility);
        assert_eq!(*fake.clipboard.borrow(), "mine", "the clipboard is not touched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// T3 Code's composer: the write answers success and nothing changes.
    #[test]
    fn a_write_that_answers_success_and_changes_nothing_is_pasted_once() {
        let dir = queue::tests::temp("ignored");
        let mut fake = Fake::new(text_field("AXTextArea", false));
        fake.write_lands = false;
        let outcome = one(&fake, &dir, "six words for the composer here", 1);
        assert_eq!(
            fake.asked(),
            [
                "write six words for the composer here to 1",
                "paste six words for the composer here"
            ]
        );
        assert!(!outcome.failed);
        assert_eq!(queue::pending(&dir)[0].1.delivery, Delivery::Paste);
        assert_eq!(*fake.clipboard.borrow(), "mine", "restored after a confirmed paste");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_field_in_a_web_area_is_pasted_with_no_write() {
        let dir = queue::tests::temp("web");
        let fake = Fake::new(text_field("AXTextArea", true));
        one(&fake, &dir, "hello", 1);
        assert_eq!(fake.asked(), ["paste hello"]);
        // A native field whose caret cannot be read is not written either: it could not be
        // confirmed.
        let fake = Fake::new(text_field("AXTextField", false));
        fake.caret.set(None);
        let outcome = one(&fake, &dir, "hello", 2);
        assert_eq!(fake.asked(), ["paste hello"]);
        assert!(outcome.failed, "a paste with no caret is not confirmed either");
        assert_eq!(*fake.clipboard.borrow(), "hello", "the words stay on the clipboard");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// T3 Code's composer before its tree is built: no caret, no length. The paste went to
    /// the checked field, so it counts as done, as Transcriber treats such editors.
    #[test]
    fn a_paste_into_a_web_field_that_shows_nothing_is_done_but_not_verified() {
        let dir = queue::tests::temp("unverified");
        let fake = Fake::new(text_field("AXTextArea", true));
        fake.caret.set(None);
        let outcome = one(&fake, &dir, "six words for the composer here", 1);
        assert_eq!(fake.asked(), ["paste six words for the composer here"]);
        assert_eq!((outcome.message.as_deref(), outcome.failed), (None, false));
        assert_eq!(*fake.clipboard.borrow(), "mine", "the old clipboard is back");
        assert_eq!(queue::pending(&dir)[0].1.delivery, Delivery::PasteUnverified);
        // The same field when the paste cannot be sent: failed, the words on the clipboard.
        let mut fake = Fake::new(text_field("AXTextArea", true));
        fake.caret.set(None);
        fake.send = Err("no ⌘V event".into());
        let outcome = one(&fake, &dir, "words", 2);
        assert!(outcome.failed);
        assert_eq!(*fake.clipboard.borrow(), "words");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The composer with its tree: a length that grows by the words confirms the paste, even
    /// with no caret.
    #[test]
    fn a_length_that_grows_by_the_words_confirms_a_paste() {
        let dir = queue::tests::temp("length");
        let fake = Fake::new(text_field("AXTextArea", true));
        fake.caret.set(None);
        fake.chars.set(Some(1));
        let outcome = one(&fake, &dir, "hello there", 1);
        assert!(!outcome.failed);
        assert_eq!(queue::pending(&dir)[0].1.delivery, Delivery::Paste);
        // A length that does not grow is no sign: the words stay on the clipboard.
        let mut fake = Fake::new(text_field("AXTextArea", true));
        fake.caret.set(None);
        fake.chars.set(Some(1));
        fake.paste_lands = false;
        let outcome = one(&fake, &dir, "hello there", 2);
        assert!(outcome.failed);
        assert_eq!(*fake.clipboard.borrow(), "hello there");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_that_may_have_landed_is_never_pasted() {
        let dir = queue::tests::temp("timeout");
        // Timed out and the caret never moved; or the caret moved somewhere unexpected.
        let mut timed_out = Fake::new(text_field("AXTextField", false));
        timed_out.write = Err(true);
        timed_out.write_lands = false;
        let outcome = one(&timed_out, &dir, "three", 1);
        assert_eq!(timed_out.asked(), ["write three to 1", "copy three"]);
        assert!(outcome.failed);
        let mut elsewhere = Fake::new(text_field("AXTextField", false));
        elsewhere.write_jumps = Some(Caret {
            location: 99,
            length: 0,
        });
        let outcome = one(&elsewhere, &dir, "four", 2);
        assert_eq!(elsewhere.asked(), ["write four to 1", "copy four"]);
        assert!(outcome.failed);
        assert_eq!(queue::pending(&dir).len(), 2, "both are queued");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_refused_write_is_pasted() {
        let dir = queue::tests::temp("refused-write");
        let mut fake = Fake::new(text_field("AXTextField", false));
        fake.write = Err(false);
        one(&fake, &dir, "two", 1);
        assert_eq!(fake.asked(), ["write two to 1", "paste two"]);
        assert_eq!(queue::pending(&dir)[0].1.delivery, Delivery::Paste);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unconfirmed_write_and_a_paste_the_recheck_refuses_fail_with_the_words_kept() {
        let dir = queue::tests::temp("unconfirmed-moved");
        // The write changes nothing, then the focus moves before the paste.
        let mut fake = Fake::moving(vec![
            Some((1, text_field("AXTextArea", false))),
            Some((2, text_field("AXTextArea", false))),
        ]);
        fake.write_lands = false;
        let outcome = one(&fake, &dir, "keep me", 1);
        assert_eq!(fake.asked(), ["write keep me to 1", "copy keep me"]);
        assert!(outcome.failed);
        assert!(outcome.message.is_some());
        assert_eq!(*fake.clipboard.borrow(), "keep me");
        assert_eq!(queue::pending(&dir)[0].1.delivery, Delivery::Clipboard);
        // The focus moved to a password field instead: nothing is pasted, copied or queued.
        let mut fake = Fake::moving(vec![Some((1, text_field("AXTextArea", false))), Some((2, password()))]);
        fake.write_lands = false;
        let outcome = one(&fake, &dir, "secret plan", 2);
        assert!(outcome.failed);
        assert_eq!(fake.asked(), ["write secret plan to 1"]);
        assert_eq!(*fake.clipboard.borrow(), "mine");
        assert_eq!(queue::pending(&dir).len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unconfirmed_paste_fails_with_the_words_on_the_clipboard_and_queued() {
        let dir = queue::tests::temp("unconfirmed-paste");
        let mut fake = Fake::new(text_field("AXTextArea", true));
        fake.paste_lands = false;
        let outcome = one(&fake, &dir, "lost words", 1);
        assert_eq!(fake.asked(), ["paste lost words"], "no second paste");
        assert!(outcome.failed);
        assert_eq!(*fake.clipboard.borrow(), "lost words");
        assert_eq!(queue::pending(&dir)[0].1.delivery, Delivery::Clipboard);
        // A paste that could not be sent: the words go on the clipboard instead.
        let mut fake = Fake::new(text_field("AXTextArea", true));
        fake.send = Err("no ⌘V event".into());
        let outcome = one(&fake, &dir, "words", 2);
        assert_eq!(fake.asked(), ["copy words"]);
        assert!(outcome.failed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_paste_finds_its_route_writes_the_clipboard_checks_the_focus_then_sends() {
        let dir = queue::tests::temp("order");
        let fake = Fake::new(text_field("AXTextArea", true));
        let outcome = one(&fake, &dir, "hello", 1);
        assert!(!outcome.failed);
        assert_eq!(
            *fake.calls.borrow(),
            ["route", "clipboard", "focus", "dispatch", "restore"]
        );
        assert_eq!(fake.asked(), ["paste hello"], "one paste");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn privacy_a_password_field_focused_during_the_route_lookup_gets_nothing() {
        let dir = queue::tests::temp("lookup-secure");
        let field = text_field("AXTextArea", true);
        // Focus read by deliver, by the first recheck, then at the last check: a password field.
        let fake = Fake::moving(vec![
            Some((1, field.clone())),
            Some((1, field)),
            Some((2, password())),
        ]);
        let outcome = one(&fake, &dir, "secret plan", 1);
        assert!(outcome.failed);
        assert_eq!(*fake.calls.borrow(), ["route", "clipboard", "focus", "restore"]);
        assert!(fake.asked().is_empty(), "no paste, no copy: {:?}", fake.asked());
        assert_eq!(*fake.clipboard.borrow(), "mine", "the old clipboard is back");
        assert!(queue::pending(&dir).is_empty(), "not queued");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn another_field_focused_during_the_route_lookup_gets_no_paste() {
        let dir = queue::tests::temp("lookup-moved");
        let field = text_field("AXTextArea", true);
        let fake = Fake::moving(vec![
            Some((1, field.clone())),
            Some((1, field.clone())),
            Some((2, field)),
        ]);
        let outcome = one(&fake, &dir, "note", 1);
        assert!(outcome.failed);
        assert_eq!(*fake.calls.borrow(), ["route", "clipboard", "focus", "restore"]);
        assert_eq!(fake.asked(), ["copy note"], "no paste; the words go on the clipboard");
        assert_eq!(*fake.clipboard.borrow(), "note");
        assert_eq!(queue::pending(&dir)[0].1.delivery, Delivery::Clipboard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn privacy_words_for_a_password_field_are_not_pasted_or_queued() {
        let dir = queue::tests::temp("secure");
        let fake = Fake::new(password());
        let outcome = one(&fake, &dir, "hunter2", 1);
        assert!(outcome.failed);
        assert!(fake.asked().is_empty(), "{:?}", fake.asked());
        assert!(queue::pending(&dir).is_empty());
    }

    #[test]
    fn privacy_no_paste_when_the_focus_moves_to_a_password_field_after_the_check() {
        let dir = queue::tests::temp("moved-secure");
        let fake = Fake::moving(vec![Some((1, text_field("AXTextArea", true))), Some((2, password()))]);
        let outcome = one(&fake, &dir, "secret plan", 1);
        assert!(outcome.failed);
        assert!(fake.asked().is_empty(), "{:?}", fake.asked());
        assert!(queue::pending(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_focus_moving_to_another_field_or_nothing_leaves_the_words_on_the_clipboard() {
        let dir = queue::tests::temp("moved");
        for (at, later) in [(1, Some((2, text_field("AXTextArea", true)))), (2, None)] {
            let fake = Fake::moving(vec![Some((1, text_field("AXTextArea", true))), later]);
            let outcome = one(&fake, &dir, "note", at);
            assert_eq!(fake.asked(), ["copy note"]);
            assert!(outcome.failed, "the words did not go where the user meant");
        }
        let queued = queue::pending(&dir);
        assert_eq!(queued.len(), 2, "both are queued");
        assert!(queued.iter().all(|(_, d)| d.delivery == Delivery::Clipboard));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_words_inserts_and_queues_nothing() {
        let dir = queue::tests::temp("empty");
        let fake = Fake::new(text_field("AXTextField", false));
        let outcome = one(&fake, &dir, "  ", 1);
        assert_eq!(outcome.message.as_deref(), Some("Heard no words"));
        assert!(fake.asked().is_empty());
        assert!(queue::pending(&dir).is_empty());
    }

    #[test]
    fn no_focused_field_leaves_the_words_on_the_clipboard() {
        let dir = queue::tests::temp("nofield");
        let fake = Fake::new(insert::Field::default());
        let outcome = one(&fake, &dir, "note", 1);
        assert_eq!(fake.asked(), ["copy note"]);
        assert!(!outcome.failed);
        assert_eq!(queue::pending(&dir)[0].1.delivery, Delivery::Clipboard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn words_that_reached_neither_the_clipboard_nor_the_queue_are_not_called_queued() {
        let dir = queue::tests::temp("blocked");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("file");
        std::fs::write(&file, "in the way").unwrap();
        let mut fake = Fake::new(insert::Field::default());
        fake.copy_fails = true;
        let lost = one(&fake, &file.join("queue"), "note", 1);
        assert!(lost.failed);
        assert_eq!(lost.message.as_deref(), Some("Not inserted: the words could not be saved"));
        let kept = one(&fake, &dir.join("queue"), "note", 1);
        assert!(kept.failed);
        assert_eq!(kept.message.as_deref(), Some("Not inserted: kept in the queue"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mixed_cancel_then_finish_while_paused_delivers_93_seconds_once_through_normal_privacy() {
        use control::{Command, Controller};
        let dir = queue::tests::temp("mixed-delivery");
        let fake = Fake::new(text_field("AXTextField", false));
        let start = Instant::now();
        let mut controller = Controller::default();
        assert_eq!(controller.begin(), Command::Start);
        let mut source = Stream::default();
        source.push(&vec![0.125; 89 * 16_000]);
        source.push(&vec![0.25; 4 * 16_000]);
        source.push(&vec![-0.5; 16_000]);
        let mut take = Take::fixture(start, source);
        controller.leave_bar();
        take.add_screen(start + Duration::from_secs(89));
        take.change(start + Duration::from_secs(93), Route::Paused);
        take.undo_screen();
        controller.return_to_bar(true, 93_000);
        assert_eq!(controller.cancel_key(93_015), Command::None);
        assert!(fake.asked().is_empty() && !dir.exists());
        assert_eq!(controller.finish(), Command::Finish);
        assert_eq!(controller.finish(), Command::None);
        let stream = take.finish(Finish::Dictation).unwrap().speech;
        assert_eq!(stream.len(), 1_488_000);
        let duration = stream.len() as u64 / 16;
        let text = heard("before and after", Engine::Apple, None);
        let outcome = deliver(&fake, &dir, &text, 100, duration);
        assert!(!outcome.failed);
        assert_eq!(fake.asked(), ["write before and after to 1"]);
        assert_eq!(*fake.clipboard.borrow(), "mine");
        let queued = queue::pending(&dir);
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].1.duration_ms, 93_000);
        let refused = Fake::new(password());
        assert!(deliver(&refused, &dir, &text, 200, duration).failed);
        assert!(refused.asked().is_empty());
        assert_eq!(queue::pending(&dir).len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn privacy_mixed_recovery_refuses_a_transient_password_or_a_gap_even_after_focus_returns() {
        let dir = queue::tests::temp("recovery-focus");
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let normal = || Some(text_field("AXTextField", false));
        for finish in [Finish::Annotation, Finish::Dictation] {
            let mut source = Stream::default();
            source.push(&[0.25; 480]);
            let mut take = Take::fixture(start, source);
            take.add_screen(at(10));
            take.change(at(20), Route::Paused);
            take.undo_screen();
            take.add_screen(at(25));
            let parts = take.finish(finish).unwrap();
            assert_eq!(parts.speech_spans[0], start..at(10));
            assert_eq!(parts.speech_spans[1], at(10)..at(20));
            assert!(parts.speech.len() >= 320); // includes the cancelled screen visit
            for guard in [
                focus::Guard::fixture(start, [normal(), Some(password()), normal()]),
                focus::Guard::fixture(start, [normal(), None, normal()]),
                focus::Guard::fixture(start, [normal(), Some(password())]),
                focus::Guard::fixture(at(1), [normal()]),
            ] {
                assert!(save_unmatched(&parts.speech, &dir, guard, &parts.speech_spans).unwrap().is_none());
            }
            assert!(!dir.exists());
        }
    }

    #[test]
    fn privacy_unmatched_speech_is_private_outside_both_queues_and_refused_for_passwords() {
        use std::os::unix::fs::PermissionsExt;
        let root = queue::tests::temp("mixed");
        let dir = root.join("private-speech");
        let mut words = Stream::default();
        words.push(&[0.25; 160]);
        let at = Instant::now();
        let guard = |field| focus::Guard::fixture(at, [Some(field)]);
        let spans = [at..at + Duration::from_millis(10)];
        assert!(save_unmatched(&words, &dir, guard(password()), &spans).unwrap().is_none());
        assert!(!dir.exists());
        let normal = guard(text_field("AXTextField", false));
        let path = save_unmatched(&words, &dir, normal, &spans).unwrap().unwrap();
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            crate::audio::decode_wav_16k(&std::fs::read(path).unwrap())
                .unwrap()
                .len(),
            160
        );
        assert!(!recovery_dir().starts_with(queue::root()));
        assert!(!recovery_dir().starts_with(crate::handoff::builtin_captures_dir()));
        assert!(!root.join("dictations").exists());
        assert!(!root.join("captures").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cleanup_pipe_failures_deliver_complete_original_exactly_once() {
        use cleanup::worker::{Assets, Pool, MODEL};
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("cleanup-delivery-{}-{}", std::process::id(), unix_ms(SystemTime::now())));
        std::fs::create_dir_all(&root).unwrap();
        let raw = "Um try this now";
        let generation = cleanup::generation();
        for mode in ["missing-model", "bad-digest", "worker-killed", "delayed", "malformed", "stale", "invalid-scores", "missing-unit", "extra-unit", "bad-backend", "legacy-version", "clean"] {
            let script = root.join(mode);
            let take = if mode == "stale" { "stale".to_owned() } else { generation.to_string() };
            let score = if mode == "invalid-scores" { 2 } else { 0 };
            let mut reply = serde_json::json!({"version":2,"take":take,"digest":MODEL,"scores":[[[score,0],[0,0],[0,0],[0,0]]]});
            if mode == "missing-unit" {reply["scores"]=serde_json::json!([]);}
            if mode == "extra-unit" {reply["scores"].as_array_mut().unwrap().push(serde_json::json!([[0,0]]));}
            if mode == "legacy-version" {reply["version"]=serde_json::json!(1);}
            let answer = match mode {
                "worker-killed" => "kill -KILL $$".to_owned(),
                "delayed" => "read again".to_owned(),
                "malformed" => "printf '{bad\\n'".to_owned(),
                _ => format!("printf '%s\\n' '{reply}'"),
            };
            let digest = if mode == "bad-digest" { "bad" } else { MODEL };
            let ready = serde_json::json!({"version":2,"ready":true,"backend":if mode=="bad-backend" {"coreml"} else {"cpu-f32"},"digest":digest});
            let prefix = if mode == "missing-model" { "test -f \"$2\" || exit 1\n" } else { "" };
            let code = format!("#!/bin/sh\n{prefix}printf '%s\\n' '{ready}'\nread request\n{answer}\n");
            std::fs::write(&script, code).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
            let assets = Assets { worker: script, model: root.join("model"), runtime: root.join("runtime"), tokenizer: root.join("tokenizer") };
            let pool = Pool::start(&assets, Instant::now()+Duration::from_secs(5));
            let source = speech::DictateResult { heard: heard(raw, Engine::Deepgram, None), original: Some(speech::Original { text:raw.into(), language:Some("en".into()), words:raw.split_whitespace().enumerate().map(|(i,w)|speech::SourceWord { text:w.into(), start:i as f64*0.2, end:(i+1) as f64*0.2 }).collect() }), vocabulary:Default::default() };
            let candidate = cleanup::run(&source, pool.as_ref(), generation, Instant::now()+cleanup::budget(60_000)).ok();
            assert_eq!(candidate.is_some(), mode == "clean", "{mode}");
            let fake = Fake::new(text_field("AXTextArea", false));
            let out = deliver_prepared(&fake, &root.join(mode).with_extension("queue"), &source.heard, candidate.as_ref(), 1, 800);
            assert!(!out.failed, "{mode}");
            let expected = if mode == "clean" { "Try this now" } else { raw };
            assert_eq!(fake.asked(), [format!("write {expected} to 1")], "{mode}");
            drop(pool);
        }
        cleanup::clear_original();
        std::fs::remove_dir_all(root).unwrap();
    }

}
