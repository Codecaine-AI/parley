//! Permission to write a private recovery WAV belongs to the entire microphone take.
//! Screen speech can become Dictate speech on Cancel or a failed mixed transcription.
//! Watch even those intervals, without reading field values or waiting for AX on the UI.
use super::insert;
use crate::shared::ax::tree::{
    AXUIElementCreateApplication, AXUIElementSetMessagingTimeout, AxElement, Owned, pid_of,
    read_attribute, string_attribute,
};
use core_foundation::{
    base::{CFType, TCFType},
    boolean::CFBoolean,
    runloop::{
        CFRunLoop, CFRunLoopAddSource, CFRunLoopRunResult, CFRunLoopSourceRef,
        kCFRunLoopDefaultMode,
    },
    string::{CFString, CFStringRef},
};
use flume::{Receiver, RecvTimeoutError, Sender};
use std::cell::Cell;
use std::ffi::c_void;
use std::ops::Range;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn IsSecureEventInputEnabled() -> u8;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXObserverCreate(
        pid: i32,
        callback: unsafe extern "C" fn(AxElement, AxElement, CFStringRef, *mut c_void),
        observer: *mut AxElement,
    ) -> i32;
    fn AXObserverAddNotification(
        observer: AxElement,
        app: AxElement,
        name: CFStringRef,
        context: *mut c_void,
    ) -> i32;
    fn AXObserverGetRunLoopSource(observer: AxElement) -> CFRunLoopSourceRef;
}

// An app switch leaves a gap between the old and new AX subscriptions. A gap
// during a pause is harmless. A gap in any speech being saved rules out the WAV.
struct Coverage(Vec<Range<Instant>>);

/// Between checks the AX observer queues each focus change and app switch, and the next check
/// reads them, so none is missed. This only bounds how late a field that turns protected in
/// place is seen. Each check is several calls the front app answers itself, for the whole take,
/// and it is the app being drawn on: at 50 ms Parley waited on it for 7% of a dictation.
const CHECK_EVERY: Duration = Duration::from_millis(250);

impl Coverage {
    fn covers(&self, speech: &[Range<Instant>]) -> bool {
        !speech.is_empty()
            && speech.iter().all(|span| {
                self.0
                    .iter()
                    .any(|seen| seen.start <= span.start && span.end <= seen.end)
            })
    }
}

pub(super) struct Guard {
    request: Sender<bool>,
    worker: Option<JoinHandle<Option<Coverage>>>,
}

thread_local! {
    static NEXT: Cell<(Guard, Receiver<Instant>)> = Cell::new(Guard::prepare());
}

pub fn warm_up() {
    NEXT.with(|_| {});
}

impl Guard {
    fn prepare() -> (Self, Receiver<Instant>) {
        let (request, rx) = flume::unbounded();
        let (ready, wait) = flume::unbounded();
        let worker = std::thread::Builder::new()
            .name("parley-dictate-focus".into())
            .spawn(move || watch(rx, ready))
            .ok();
        (Self { request, worker }, wait)
    }

    pub fn start() -> (Self, Receiver<Instant>) {
        let (guard, wait) = NEXT.replace(Self::prepare());
        guard.check();
        (guard, wait)
    }

    /// Only called on the UI thread. Check Secure Input immediately and wake the AX
    /// reader at a handoff, even when the same field changed its protection in place.
    pub fn check(&self) {
        let secure = unsafe { IsSecureEventInputEnabled() } != 0;
        let _ = self.request.send(secure);
    }

    /// Join after the final check. Every saved span must have uninterrupted coverage.
    pub fn allows(self, spans: &[Range<Instant>]) -> bool {
        drop(self.request);
        self.worker
            .and_then(|worker| worker.join().ok().flatten())
            .is_some_and(|coverage| coverage.covers(spans))
    }

    #[cfg(test)]
    pub(super) fn fixture<const N: usize>(
        since: Instant,
        fields: [Option<insert::Field>; N],
    ) -> Self {
        let (request, rx) = flume::unbounded();
        for _ in 1..N {
            request.send(false).unwrap();
        }
        let worker = std::thread::spawn(move || {
            let mut reads = fields.into_iter();
            let mut at = since;
            track(rx, flume::unbounded().0, || {
                let read = at..at;
                let safe = reads.next().is_none_or(|f| f.as_ref().is_some_and(allowed));
                at += Duration::from_millis(if reads.len() == 0 { 1000 } else { 1 });
                (read, safe.then_some(1))
            })
        });
        Self {
            request,
            worker: Some(worker),
        }
    }
}

// Unsupported optional attributes are normal. An AX timeout, malformed protection
// flag, missing app identity or no focused element cannot establish safe focus.
fn read(element: AxElement) -> Option<i32> {
    if element.is_null() {
        return None;
    }
    unsafe { AXUIElementSetMessagingTimeout(element, 0.2) };
    let pid = pid_of(element)?;
    let bundle = objc2::rc::autoreleasepool(|_| insert::running_bundle_id(pid))?;
    let role = string_attribute(element, "AXRole").ok()??;
    if matches!(role.as_str(), "AXApplication" | "AXUnknown") {
        return None;
    }
    let protected = match read_attribute(element, "AXProtectedContent").ok()? {
        Some(value) => {
            bool::from(unsafe { CFType::wrap_under_get_rule(value.0) }.downcast::<CFBoolean>()?)
        }
        None => false,
    };
    allowed(&insert::Field {
        role: Ok(Some(role)),
        subrole: Ok(string_attribute(element, "AXSubrole").ok()?),
        protected,
        bundle_id: Some(bundle),
        ..Default::default()
    })
    .then_some(pid)
}

fn allowed(field: &insert::Field) -> bool {
    matches!(
        insert::plan(field),
        insert::Plan::Accessibility | insert::Plan::Paste
    )
}

unsafe extern "C" fn changed(
    _: AxElement,
    element: AxElement,
    name: CFStringRef,
    context: *mut c_void,
) {
    // AX supplies the element that received focus. Reading only the current element
    // would miss a password field that lost focus before this callback ran.
    let blocked = unsafe { &*context.cast::<Cell<bool>>() };
    if !blocked.get()
        && (unsafe { CFString::wrap_under_get_rule(name) }
            == CFString::from_static_string("AXApplicationDeactivated")
            || read(element).is_none())
    {
        blocked.set(true);
    }
}

fn observe(pid: i32, blocked: &Cell<bool>) -> Option<Owned> {
    let mut observer = std::ptr::null();
    if unsafe { AXObserverCreate(pid, changed, &mut observer) } != 0 || observer.is_null() {
        return None;
    }
    let observer = Owned(observer);
    let app = Owned(unsafe { AXUIElementCreateApplication(pid) });
    let source = unsafe { AXObserverGetRunLoopSource(observer.0) };
    if app.0.is_null() || source.is_null() {
        return None;
    }
    // This worker alone runs the source. Releasing the observer removes it before
    // the worker's flag goes out of scope.
    unsafe {
        AXUIElementSetMessagingTimeout(app.0, 0.2);
        let context = std::ptr::from_ref(blocked).cast_mut().cast();
        for notification in ["AXFocusedUIElementChanged", "AXApplicationDeactivated"] {
            let name = CFString::from_static_string(notification);
            if AXObserverAddNotification(observer.0, app.0, name.as_concrete_TypeRef(), context)
                != 0
            {
                return None;
            }
        }
        CFRunLoopAddSource(
            CFRunLoop::get_current().as_concrete_TypeRef(),
            source,
            kCFRunLoopDefaultMode,
        );
    }
    Some(observer)
}

fn drain() -> bool {
    loop {
        match CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, Duration::ZERO, true) {
            CFRunLoopRunResult::HandledSource => continue,
            result => return result == CFRunLoopRunResult::TimedOut,
        }
    }
}

fn watch(rx: Receiver<bool>, ready: Sender<Instant>) -> Option<Coverage> {
    let blocked = Cell::new(true);
    let subscribe = |pid| observe(pid, &blocked).map(|observer| (pid, observer));
    let mut subscription = None;
    let mut front = None;
    // Register ahead of the hotkey. While idle, discard notifications without reading fields.
    loop {
        let pid = crate::shared::screen::front_app().map(|app| app.pid);
        if pid != front {
            subscription = pid.and_then(subscribe);
            front = pid;
        }
        let request = rx.recv_timeout(Duration::from_millis(500));
        drain();
        match request {
            Ok(false) => break,
            Err(RecvTimeoutError::Timeout) => continue,
            _ => return None,
        }
    }
    let current = || read(insert::focused_element()?.0);
    track(rx, ready, || {
        let start = Instant::now();
        blocked.set(false);
        let mut pid = current();
        if pid.is_some() && pid != subscription.as_ref().map(|s| s.0) {
            subscription = pid.and_then(subscribe);
            pid = current(); // Verify under the new subscription.
        }
        let clean = drain() && !blocked.get();
        let verified = pid.filter(|&id| clean && subscription.as_ref().is_some_and(|s| s.0 == id));
        (start..Instant::now(), verified)
    })
}

fn track(
    rx: Receiver<bool>,
    ready: Sender<Instant>,
    mut check: impl FnMut() -> (Range<Instant>, Option<i32>),
) -> Option<Coverage> {
    let mut covered = Coverage(Vec::new());
    let mut previous = None;
    let mut ready = Some(ready);
    let mut ending = false;
    loop {
        let (read, pid) = check();
        // Only extend through consecutive successful checks. A new range starts
        // after verification, never at the earlier request or across a gap.
        match pid {
            Some(_) if pid == previous => covered.0.last_mut().unwrap().end = read.start,
            Some(_) => covered.0.push(read.end..read.end),
            None => {}
        }
        previous = pid;
        // Closing without a timestamp still releases ordinary recording on unsupported fields.
        if let (Some(ready), Some(_)) = (ready.take(), pid) {
            let _ = ready.send(read.end);
        }
        if ending {
            return Some(covered);
        }
        ending = match rx.recv_timeout(CHECK_EVERY) {
            Ok(true) => return None, // Secure Input was on at the boundary.
            Ok(false) | Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => true,
        };
    }
}

#[cfg(test)]
mod intervals;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacy_only_a_gap_outside_the_saved_audio_allows_recovery() {
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        let covered = Coverage(vec![now..at(20), at(30)..at(50)]);
        assert!(covered.covers(&[now..at(20), at(30)..at(45)]));
        assert!(!covered.covers(&[now..at(40)]));
        assert!(!covered.covers(&[now..at(10), at(22)..at(24)]));
        assert!(!covered.covers(&[]));
    }

    #[test]
    fn privacy_secure_handoff_or_missing_watcher_denies_recovery() {
        let first = Instant::now();
        let spans = [first..first + Duration::from_millis(1)];
        let guard = Guard::fixture(first, []);
        guard.request.send(true).unwrap();
        assert!(!guard.allows(&spans));
        let missing = Guard {
            request: flume::unbounded().0,
            worker: None,
        };
        assert!(!missing.allows(&spans));
    }
}
