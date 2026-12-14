//! Final Dictate cleanup. The delivery caller keeps raw text and remains the only inserter.
//! Core behavior is from personal-asr 21260002e8725385b0528ae17d10b6b41f3f5046.
pub mod core;
mod recovery;
pub mod worker;
use crate::shared::speech::{DictateResult, Engine};
pub use recovery::{clear_original, copy_original, has_original};
use std::{
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

/// Delivery owns the deadline, based on recorded audio, excluding pauses.
pub fn budget(duration_ms: u64) -> Duration {
    Duration::from_millis(150 + 50 * duration_ms.div_ceil(60_000).min(17))
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Raw {
    Disabled,
    Engine,
    Language,
    Guard,
    NoModel,
    Worker,
    Late,
    Stale,
}
impl Raw {
    fn code(self) -> &'static str {
        match self {
            Self::Disabled => "raw:disabled",
            Self::Engine => "raw:engine",
            Self::Language => "raw:language",
            Self::Guard => "raw:guard",
            Self::NoModel => "raw:no-model",
            Self::Worker => "raw:worker",
            Self::Late => "raw:late",
            Self::Stale => "raw:stale",
        }
    }
}
struct Status {
    segments: usize,
    words_in: usize,
}
impl Status {
    fn from_source(source: &DictateResult) -> Self {
        let words: Vec<_> = source
            .original
            .as_ref()
            .map(|o| {
                o.words
                    .iter()
                    .map(|w| core::Word {
                        text: w.text.clone(),
                        start: w.start,
                        end: w.end,
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            segments: core::segment(&words).len(),
            words_in: source.original.as_ref().map_or_else(
                || source.heard.transcript.text.split_whitespace().count(),
                |o| o.words.len(),
            ),
        }
    }
    fn line(&self, result: &Result<Candidate, Raw>, elapsed: Duration) -> String {
        let (code, cut) = match result {
            Ok(c) if c.words_cut > 0 => ("cleaned", c.words_cut),
            Ok(_) => ("unchanged", 0),
            Err(reason) => (reason.code(), 0),
        };
        format!(
            "Dictate cleanup: {code} segments={} words_in={} words_cut={cut} cleanup_ms={}",
            self.segments,
            self.words_in,
            elapsed.as_millis()
        )
    }
}
static GENERATION: AtomicU64 = AtomicU64::new(0);
static MANAGER: OnceLock<mpsc::SyncSender<Job>> = OnceLock::new();
enum Job {
    Warm,
    Clean {
        source: DictateResult,
        generation: u64,
        deadline: Instant,
        answer: mpsc::SyncSender<Result<Candidate, Raw>>,
    },
}
/// Only a complete validated cleanup can construct this delivery candidate.
pub struct Candidate {
    text: String,
    generation: u64,
    words_cut: usize,
}
impl Candidate {
    pub fn is_current(&self) -> bool {
        self.generation == generation()
    }
    pub fn text(&self) -> &str {
        &self.text
    }
}

pub fn enabled() -> bool {
    crate::app_identity::Variant::current() == crate::app_identity::Variant::Dev
        && crate::handoff::dictate_wording() != "verbatim"
}
pub(super) fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}
pub fn begin() -> u64 {
    clear_original();
    let generation = GENERATION.load(Ordering::Acquire);
    if enabled() {
        let _ = manager().try_send(Job::Warm);
    }
    generation
}
fn unavailable() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        crate::shared::log::parley_log("Dictate cleanup unavailable; using original dictation")
    });
}
fn manager() -> &'static mpsc::SyncSender<Job> {
    MANAGER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(1);
        let _ = std::thread::Builder::new()
            .name("cleanup-manager".into())
            .spawn(move || {
                let mut pool = None;
                // Hashing and cold loading happen here, never in the microphone or delivery task.
                let assets = std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent()?.parent().map(|p| p.to_owned()))
                    .and_then(|contents| {
                        worker::Assets::bundled(
                            &contents,
                            option_env!("PARLEY_CLEANUP_MANIFEST_SHA256")?,
                        )
                    });
                if assets.is_none() {
                    unavailable();
                }
                while let Ok(job) = rx.recv() {
                    match job {
                        Job::Warm => {
                            if pool.is_none() {
                                pool = assets.as_ref().and_then(|a| {
                                    worker::Pool::start(a, Instant::now() + Duration::from_secs(1))
                                });
                                if pool.is_none() {
                                    unavailable();
                                }
                            }
                        }
                        Job::Clean {
                            source,
                            generation,
                            deadline,
                            answer,
                        } => {
                            if generation != GENERATION.load(Ordering::Acquire)
                                || Instant::now() >= deadline
                                || aligned(&source).is_none()
                            {
                                let _ = answer.try_send(Err(
                                    if generation != GENERATION.load(Ordering::Acquire) {
                                        Raw::Stale
                                    } else if Instant::now() >= deadline {
                                        Raw::Late
                                    } else {
                                        Raw::Guard
                                    },
                                ));
                                continue;
                            }
                            let candidate = run(&source, pool.as_ref(), generation, deadline);
                            // Discard all workers after any failure. Never consume an expired reply.
                            if candidate.is_err() {
                                pool = None;
                            }
                            let _ = answer.try_send(candidate);
                        }
                    }
                }
            });
        tx
    })
}
pub(super) fn run(
    source: &DictateResult,
    pool: Option<&worker::Pool>,
    generation: u64,
    deadline: Instant,
) -> Result<Candidate, Raw> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if generation != GENERATION.load(Ordering::Acquire) || Instant::now() >= deadline {
            return Err(if generation != GENERATION.load(Ordering::Acquire) {
                Raw::Stale
            } else {
                Raw::Late
            });
        }
        let pool = pool.ok_or(Raw::NoModel)?;
        let (words, terms, edits) = aligned(source).ok_or(Raw::Guard)?;
        let (scores, _) = pool
            .score(worker::requests(&words, &generation.to_string()), deadline)
            .ok_or(if Instant::now() >= deadline {
                Raw::Late
            } else {
                Raw::Worker
            })?;
        let original = source.original.as_ref().ok_or(Raw::Guard)?;
        let out = core::clean(&original.text, &words, &terms, |r| {
            scores.get(r.unit).cloned()
        });
        if out.fallback {
            return Err(Raw::Guard);
        }
        let text = project(&words, &out, &edits).ok_or(Raw::Guard)?;
        if Instant::now() >= deadline || generation != GENERATION.load(Ordering::Acquire) {
            return Err(if generation != GENERATION.load(Ordering::Acquire) {
                Raw::Stale
            } else {
                Raw::Late
            });
        }
        Ok(Candidate {
            text,
            generation,
            words_cut: words.len() - out.kept.len(),
        })
    }))
    .unwrap_or(Err(Raw::Worker))
}

/// Caller retains `source.heard` and raw. A closed channel or panic cannot lose that baseline.
pub fn prepare(
    source: DictateResult,
    generation: u64,
    ready: Instant,
    duration_ms: u64,
) -> (crate::shared::speech::Heard, Option<Candidate>) {
    let raw = source.heard.clone();
    let status = Status::from_source(&source);
    let deadline = ready + budget(duration_ms);
    let result = (|| {
        if !enabled() {
            return Err(Raw::Disabled);
        }
        if source.heard.engine != Engine::Deepgram {
            return Err(Raw::Engine);
        }
        if !source
            .original
            .as_ref()
            .and_then(|o| o.language.as_deref())
            .is_some_and(|l| l == "en" || l.starts_with("en-"))
        {
            return Err(Raw::Language);
        }
        if aligned(&source).is_none() {
            return Err(Raw::Guard);
        }
        let (tx, rx) = mpsc::sync_channel(1);
        manager()
            .try_send(Job::Clean {
                source,
                generation,
                deadline,
                answer: tx,
            })
            .map_err(|_| Raw::Worker)?;
        let candidate = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|e| match e {
                mpsc::RecvTimeoutError::Timeout => Raw::Late,
                mpsc::RecvTimeoutError::Disconnected => Raw::Worker,
            })??;
        if !candidate.is_current() {
            return Err(Raw::Stale);
        }
        if Instant::now() >= deadline {
            return Err(Raw::Late);
        }
        Ok(candidate)
    })();
    crate::shared::log::parley_log(status.line(&result, ready.elapsed()));
    (raw, result.ok())
}

type Edits = Vec<(std::ops::Range<usize>, String)>;
fn aligned(source: &DictateResult) -> Option<(Vec<core::Word>, Vec<String>, Edits)> {
    if source.heard.engine != Engine::Deepgram {
        return None;
    }
    let original = source.original.as_ref()?;
    let lang = original.language.as_deref()?;
    if lang != "en" && !lang.starts_with("en-") {
        return None;
    }
    if original.words.is_empty() || original.words.len() > 20_000 {
        return None;
    }
    let words: Vec<_> = original
        .words
        .iter()
        .map(|w| core::Word {
            text: w.text.clone(),
            start: w.start,
            end: w.end,
        })
        .collect();
    if words.iter().any(|w| {
        !w.start.is_finite()
            || !w.end.is_finite()
            || w.start < 0.
            || w.end < w.start
            || w.text.is_empty()
            || w.text.contains(char::is_whitespace)
            || w.text.contains(char::is_control)
    }) {
        return None;
    }
    let strings: Vec<_> = words.iter().map(|w| w.text.clone()).collect();
    if strings.join(" ") != original.text {
        return None;
    }
    let edits = source.vocabulary.projection(&strings)?;
    let baseline = core::Output {
        text: original.text.clone(),
        kept: (0..words.len()).collect(),
        fallback: false,
    };
    if project(&words, &baseline, &edits)? != source.heard.transcript.text.trim() {
        return None;
    }
    Some((words, source.vocabulary.protection(), edits))
}
fn project(words: &[core::Word], out: &core::Output, edits: &Edits) -> Option<String> {
    let mut tokens: Vec<_> = out.text.split(' ').map(str::to_owned).collect();
    if tokens.len() != out.kept.len() {
        return None;
    }
    for (range, replacement) in edits.iter().rev() {
        let pos = out.kept.iter().position(|&i| i == range.start)?;
        if out.kept.get(pos..pos + range.len())? != range.clone().collect::<Vec<_>>() {
            return None;
        }
        // A spelling edit's words were protected. Any seam change inside it is ambiguous.
        if tokens.get(pos..pos + range.len())?
            != words[range.clone()]
                .iter()
                .map(|w| w.text.clone())
                .collect::<Vec<_>>()
        {
            return None;
        }
        tokens.splice(pos..pos + range.len(), [replacement.clone()]);
    }
    Some(tokens.join(" "))
}
pub fn remember(candidate: &Candidate, original: &str) {
    if candidate.generation == GENERATION.load(Ordering::Acquire) && candidate.text != original {
        recovery::remember(original.to_owned(), candidate.generation);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::speech::{Heard, Original, SourceWord};
    #[test]
    fn privacy_cleanup_status_contains_only_codes_and_counts() {
        let private = "PrivateTranscriptCanary";
        let source = DictateResult {
            heard: Heard {
                transcript: crate::model::TranscriptData {
                    text: private.into(),
                    ..Default::default()
                },
                engine: Engine::Apple,
                fallback: None,
            },
            original: Some(Original {
                text: private.into(),
                language: Some("en".into()),
                words: vec![SourceWord {
                    text: private.into(),
                    start: 0.,
                    end: 1.,
                }],
            }),
            vocabulary: Default::default(),
        };
        let status = Status::from_source(&source);
        for (result, code, cut) in [
            (
                Ok(Candidate {
                    text: private.into(),
                    generation: 0,
                    words_cut: 1,
                }),
                "cleaned",
                1,
            ),
            (
                Ok(Candidate {
                    text: private.into(),
                    generation: 0,
                    words_cut: 0,
                }),
                "unchanged",
                0,
            ),
            (Err(Raw::Worker), "raw:worker", 0),
        ] {
            let line = status.line(&result, Duration::from_millis(12));
            assert_eq!(
                line,
                format!(
                    "Dictate cleanup: {code} segments=1 words_in=1 words_cut={cut} cleanup_ms=12"
                )
            );
            assert!(!line.contains(private));
        }
    }

    #[test]
    fn delivery_budget_scales_from_audio_duration_and_caps() {
        for (audio_ms, limit_ms) in [
            (0, 150),
            (1, 200),
            (60_000, 200),
            (60_001, 250),
            (120_000, 250),
            (300_000, 400),
            (600_000, 650),
            (1_020_000, 1_000),
            (u64::MAX, 1_000),
        ] {
            assert_eq!(budget(audio_ms), Duration::from_millis(limit_ms));
        }
    }

    #[test]
    fn unsupported_or_unaligned_speech_is_ineligible_before_scoring() {
        let make = || DictateResult {
            heard: Heard {
                transcript: crate::model::TranscriptData {
                    text: "Um try this now".into(),
                    ..Default::default()
                },
                engine: Engine::Deepgram,
                fallback: None,
            },
            original: Some(Original {
                text: "Um try this now".into(),
                language: Some("en".into()),
                words: ["Um", "try", "this", "now"]
                    .iter()
                    .enumerate()
                    .map(|(i, w)| SourceWord {
                        text: w.to_string(),
                        start: i as f64 * 0.2,
                        end: (i + 1) as f64 * 0.2,
                    })
                    .collect(),
            }),
            vocabulary: Default::default(),
        };
        assert!(aligned(&make()).is_some());
        for mode in [
            "apple",
            "unknown-language",
            "non-english",
            "untimed",
            "negative",
            "reversed",
            "nonfinite",
            "join-mismatch",
        ] {
            let mut result = make();
            let original = result.original.as_mut().unwrap();
            match mode {
                "apple" => result.heard.engine = Engine::Apple,
                "unknown-language" => original.language = None,
                "non-english" => original.language = Some("fr".into()),
                "untimed" => original.words.clear(),
                "negative" => original.words[0].start = -1.,
                "reversed" => original.words[0].end = -0.1,
                "nonfinite" => original.words[0].end = f64::NAN,
                _ => original.text.push('!'),
            }
            assert!(aligned(&result).is_none(), "{mode}");
            assert_eq!(result.heard.transcript.text, "Um try this now");
        }
    }
}
