//! Original text is never queued or written to disk. Its lifetime has one owner.
use super::{GENERATION, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
const TTL: Duration = Duration::from_secs(300);
struct Original {
    until: Instant,
    text: String,
    generation: u64,
}
impl Original {
    fn available(&self, now: Instant, generation: u64) -> bool {
        self.until > now && self.generation == generation
    }
}
fn state() -> &'static (Mutex<Option<Original>>, Condvar) {
    static STATE: OnceLock<(Mutex<Option<Original>>, Condvar)> = OnceLock::new();
    STATE.get_or_init(|| {
        std::thread::spawn(|| {
            let (mutex, changed) = state();
            let mut guard = mutex
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            loop {
                guard = if let Some(value) = guard.as_ref() {
                    let left = value.until.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        *guard = None;
                        continue;
                    }
                    changed
                        .wait_timeout(guard, left)
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .0
                } else {
                    changed
                        .wait(guard)
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                };
            }
        });
        (Mutex::new(None), Condvar::new())
    })
}
pub fn clear_original() {
    if !cfg!(test) && crate::app_identity::Variant::current() != crate::app_identity::Variant::Dev {
        return;
    }
    GENERATION.fetch_add(1, Ordering::AcqRel);
    let (mutex, changed) = state();
    *mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    changed.notify_one();
}
pub(super) fn remember(text: String, generation: u64) {
    let (mutex, changed) = state();
    let mut value = mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if generation == GENERATION.load(Ordering::Acquire) {
        *value = Some(Original {
            until: Instant::now() + TTL,
            text,
            generation,
        });
        changed.notify_one();
    }
}
pub fn has_original() -> bool {
    state().0.lock().ok().is_some_and(|v| {
        v.as_ref()
            .is_some_and(|v| v.available(Instant::now(), GENERATION.load(Ordering::Acquire)))
    })
}
pub fn copy_original() {
    use crate::features::dictate::insert::{self, Pasteboard};
    // Opening the menu must not expose an original to a password field or manager.
    if insert::focused().is_some_and(|(_, field)| insert::plan(&field) == insert::Plan::Refuse) {
        clear_original();
        return;
    }
    let guard = state()
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(value) = guard
        .as_ref()
        .filter(|v| v.available(Instant::now(), GENERATION.load(Ordering::Acquire)))
    {
        let _ = insert::MacPasteboard.write_text(&value.text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn original_is_not_available_after_expiry_or_a_new_generation() {
        let now = Instant::now();
        let original = Original {
            until: now + TTL,
            text: "Synthetic original".into(),
            generation: 7,
        };
        assert!(original.available(now, 7));
        assert!(!original.available(now + TTL, 7));
        assert!(!original.available(now, 8));
    }
}
