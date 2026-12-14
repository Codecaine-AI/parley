//! Opt-in debug-only synthetic WAV source. Not a CLI, setting, or shipped release surface.
//! The real key, finish, speech options, cleanup and delivery remain unchanged.
use super::{Outcome, Stream, cleanup};
use crate::shared::speech::Heard;
use std::{
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
static ACTIVE: AtomicBool = AtomicBool::new(false);
fn root() -> Option<PathBuf> {
    if cfg!(test) || crate::app_identity::Variant::current() != crate::app_identity::Variant::Dev {
        return None;
    }
    std::env::var_os("PARLEY_DICTATE_E2E").map(PathBuf::from)
}
pub(super) fn source() -> Result<Option<Stream>, String> {
    let Some(root) = root() else { return Ok(None) };
    let input = root.join("input.wav");
    if !input.exists() {
        return Ok(None);
    }
    let samples = crate::audio::decode_wav_16k(&std::fs::read(&input).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    if samples.len() > 100 * 16_000 {
        return Err("synthetic take exceeds 100 seconds".into());
    }
    std::fs::rename(input, root.join("consumed.wav")).map_err(|e| e.to_string())?;
    ACTIVE.store(true, Ordering::Release);
    let mut stream = Stream::default();
    stream.push(&samples);
    Ok(Some(stream))
}
pub(super) fn report(
    raw: &str,
    heard: &Heard,
    candidate: Option<&cleanup::Candidate>,
    outcome: &Outcome,
    elapsed: Duration,
) {
    if !ACTIVE.swap(false, Ordering::AcqRel) {
        return;
    }
    let Some(root) = root() else { return };
    let report = serde_json::json!({"raw": raw, "selected": candidate.map_or(heard.transcript.text.trim(), |c| c.text()), "engine": heard.engine.id(), "failed": outcome.failed, "message": outcome.message, "original_available": cleanup::has_original(), "finish_ms": elapsed.as_millis()});
    let _ = std::fs::write(
        root.join("result.json"),
        serde_json::to_vec_pretty(&report).unwrap(),
    );
}
