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
use std::cell::Cell;
use std::ffi::c_void;
use std::ops::Range;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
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

impl Guard {
    pub fn start() -> Self {
        let (request, rx) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("parley-dictate-focus".into())
            .spawn(move || watch(rx))
            .ok();
        let mut guard = Self { request, worker };
        guard.check();
        guard
    }

    /// Only called on the UI thread. Check Secure Input immediately and wake the AX
    /// reader at a handoff, even when the same field changed its protection in place.
    pub fn check(&mut self) {
        let secure = unsafe { IsSecureEventInputEnabled() } != 0;
        if self.request.send(secure).is_err() {
            self.worker = None;
        }
    }

    /// Only a complete, successful watch through the final focus check permits a copy.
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
        let (request, rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let history = History::default();
            for field in fields {
                history.check(field.map(|f| (1, f)));
            }
            for secure in rx {
                if secure {
                    return None;
                }
            }
            (!history.blocked.get())
                .then_some(Coverage(vec![since..since + Duration::from_secs(1)]))
        });
        Self {
            request,
            worker: Some(worker),
        }
    }
}

// Unsupported optional attributes are normal. An AX timeout, malformed protection
// flag, missing app identity or no focused element cannot establish safe focus.
fn read(element: AxElement) -> Option<(i32, insert::Field)> {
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
    Some((
        pid,
        insert::Field {
            role: Ok(Some(role)),
            subrole: Ok(string_attribute(element, "AXSubrole").ok()?),
            protected,
            bundle_id: Some(bundle),
            ..Default::default()
        },
    ))
}

#[derive(Default)]
struct History {
    blocked: Cell<bool>,
    deactivated: Cell<bool>,
}

impl History {
    fn check(&self, focus: Option<(i32, insert::Field)>) -> Option<i32> {
        if !self.blocked.get()
            && let Some((pid, field)) = focus
            && matches!(
                insert::plan(&field),
                insert::Plan::Accessibility | insert::Plan::Paste
            )
        {
            return Some(pid);
        }
        self.blocked.set(true);
        None
    }
}

unsafe extern "C" fn changed(
    _: AxElement,
    element: AxElement,
    name: CFStringRef,
    context: *mut c_void,
) {
    // AX supplies the element that received focus. Reading only the current element
    // would miss a password field that lost focus before this callback ran.
    let history = unsafe { &*context.cast::<History>() };
    if unsafe { CFString::wrap_under_get_rule(name) }
        == CFString::from_static_string("AXApplicationDeactivated")
    {
        history.deactivated.set(true);
    } else {
        history.check(read(element));
    }
}

fn observe(pid: i32, history: &History) -> Option<Owned> {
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
    // the worker's History goes out of scope.
    unsafe {
        AXUIElementSetMessagingTimeout(app.0, 0.2);
        let context = std::ptr::from_ref(history).cast_mut().cast();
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

fn watch(rx: Receiver<bool>) -> Option<Coverage> {
    let history = History::default();
    let current = || history.check(read(insert::focused_element()?.0));
    let mut pid = current()?;
    let mut observer = observe(pid, &history)?;
    let mut covered = Coverage(Vec::new());
    let mut since = Instant::now();
    let mut last = since;
    if current()? != pid {
        return None; // The initial field moved to another app during registration.
    }
    loop {
        // Also recheck app changes and in-place masking that don't send a focus event.
        let ending = match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(true) => return None, // Secure Input was on at the boundary.
            Ok(false) | Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => true,
        };
        loop {
            match CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, Duration::ZERO, true) {
                CFRunLoopRunResult::HandledSource if !history.blocked.get() => continue,
                CFRunLoopRunResult::TimedOut => break,
                _ => return None,
            }
        }
        let at = Instant::now();
        let next = current()?;
        if history.deactivated.replace(false) && next == pid {
            return None; // Another app had focus and was gone before it could be checked.
        }
        if next != pid {
            covered.0.push(since..last);
            observer = observe(next, &history)?;
            pid = next;
            since = Instant::now();
            last = since;
            continue; // Verify again under the new subscription, even at Finish.
        }
        last = at;
        if ending {
            drop(observer);
            covered.0.push(since..last);
            return Some(covered);
        }
    }
}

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
            request: mpsc::channel().0,
            worker: None,
        };
        assert!(!missing.allows(&spans));
    }
}
