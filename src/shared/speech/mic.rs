//! One microphone for the lifetime of a take. The UI dates changes on the same monotonic
//! clock as capture. A callback may arrive after a change or even during teardown. Only a
//! joined buffer is split, at half-open sample boundaries relative to the first device stamp.

use super::Stream;
use crate::audio::{AudioRecorder, RecordedAudio};
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Dictate,
    Screen,
    Paused,
}

pub struct Take {
    source: Source,
    spans: Timeline,
}

enum Source {
    Device(AudioRecorder),
    #[cfg(any(debug_assertions, test))]
    Fixture(Stream),
}

#[derive(Debug)]
struct Timeline {
    changes: Vec<(Instant, Route)>,
    /// Beginning of the most recent addition, including any pauses and resumes in it.
    checkpoint: usize,
}

impl Timeline {
    fn new(started: Instant, route: Route) -> Self {
        Self {
            changes: vec![(started, route)],
            checkpoint: 0,
        }
    }

    fn change(&mut self, at: Instant, route: Route) {
        let (last, previous) = *self.changes.last().unwrap();
        if route != previous {
            self.changes.push((at.max(last), route));
        }
    }

    fn add_screen(&mut self, at: Instant) {
        self.checkpoint = self.changes.len();
        self.change(at, Route::Screen);
    }

    /// A cancelled addition is still speech, never part of a later movie.
    fn undo_screen(&mut self) {
        for (_, route) in &mut self.changes[self.checkpoint..] {
            if *route == Route::Screen {
                *route = Route::Dictate;
            }
        }
    }

    fn elapsed_ms(&self, now: Instant) -> u64 {
        self.intervals(now)
            .filter(|&(_, _, route)| route != Route::Paused)
            .map(|(start, end, _)| end.saturating_duration_since(start))
            .sum::<std::time::Duration>()
            .as_millis() as u64
    }

    fn intervals(&self, now: Instant) -> impl Iterator<Item = (Instant, Instant, Route)> + '_ {
        self.changes
            .iter()
            .enumerate()
            .map(move |(i, &(start, route))| {
                (
                    start,
                    self.changes.get(i + 1).map_or(now, |next| next.0),
                    route,
                )
            })
    }

    fn split(self, first: Instant, samples: Vec<f32>, finish: Finish) -> Parts {
        // Ceil selects the first sample heard at or after the transition. Adjacent spans
        // use exactly the same index, even at a fractional millisecond.
        let index = |at: Instant| crate::audio::sample_index(first, at).min(samples.len());
        let mut parts = Parts::default();
        let mut screen_ms = 0;
        let end = first + std::time::Duration::from_nanos(samples.len() as u64 * 62_500);
        for (start, stop, route) in self.intervals(end) {
            if route == Route::Paused {
                continue;
            }
            let piece = &samples[index(start)..index(stop)];
            if finish == Finish::Annotation && route == Route::Screen {
                if parts.screen.is_empty() && !piece.is_empty() {
                    parts.offset_ms =
                        screen_ms + first.saturating_duration_since(start).as_millis() as u64;
                }
                parts.screen.extend_from_slice(piece);
                screen_ms += stop.saturating_duration_since(start).as_millis() as u64;
            } else {
                if !piece.is_empty() {
                    parts.speech_spans.push(first.max(start)..end.min(stop));
                }
                parts.speech.push(piece);
            }
        }
        parts
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    Dictation,
    Annotation,
}

#[derive(Default)]
pub struct Parts {
    /// All unpaused words for Dictate, or the unmatched local-only words for Annotate.
    pub speech: Stream,
    /// Recovery requires verified focus for every span it would persist.
    pub speech_spans: Vec<std::ops::Range<Instant>>,
    screen: Vec<f32>,
    offset_ms: u64,
}

impl Parts {
    pub fn narration(&self) -> anyhow::Result<RecordedAudio> {
        RecordedAudio::from_samples(&self.screen, self.offset_ms)
    }
}

impl Take {
    pub fn open(started: Instant, route: Route) -> anyhow::Result<Self> {
        let device = if route == Route::Screen {
            AudioRecorder::start(started)?
        } else {
            AudioRecorder::for_speech(started)?
        };
        Ok(Self::from_device(started, route, device))
    }

    pub(crate) fn from_device(started: Instant, route: Route, device: AudioRecorder) -> Self {
        Self {
            source: Source::Device(device),
            spans: Timeline::new(started, route),
        }
    }

    #[cfg(any(debug_assertions, test))]
    pub fn fixture(started: Instant, stream: Stream) -> Self {
        Self {
            source: Source::Fixture(stream),
            spans: Timeline::new(started, Route::Dictate),
        }
    }

    pub fn had_screen(&self) -> bool {
        self.spans.checkpoint != 0 || self.spans.changes[0].1 == Route::Screen
    }

    pub fn heard_samples(&self) -> bool {
        match &self.source {
            Source::Device(recorder) => recorder.heard_samples(),
            #[cfg(any(debug_assertions, test))]
            Source::Fixture(stream) => !stream.is_empty(),
        }
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.spans.elapsed_ms(Instant::now())
    }

    fn mute(&self, at: Instant, paused: bool) {
        match &self.source {
            Source::Device(device) => device.set_muted(at, paused),
            #[cfg(any(debug_assertions, test))]
            Source::Fixture(_) => {}
        }
    }

    pub fn change(&mut self, at: Instant, route: Route) {
        self.mute(at, route == Route::Paused);
        self.spans.change(at, route);
    }

    /// The callback zeroes samples in place. Lift the mute before opening the overlay,
    /// but leave the original pause intact until the worker actually starts.
    pub fn prepare_screen(&self, at: Instant) {
        self.mute(at, false);
    }

    pub fn add_screen(&mut self, at: Instant) {
        self.spans.add_screen(at);
    }

    pub fn undo_screen(&mut self) {
        self.spans.undo_screen();
    }

    /// Consuming the only owner prevents a late callback or a second Finish delivering twice.
    pub fn finish(self, finish: Finish) -> anyhow::Result<Parts> {
        let (samples, first) = match self.source {
            Source::Device(recorder) => recorder.stop_samples()?,
            #[cfg(any(debug_assertions, test))]
            Source::Fixture(stream) => {
                // The debug harness supplies an entire scripted dictation at once.
                if finish == Finish::Dictation && self.spans.checkpoint == 0 {
                    return Ok(Parts {
                        speech: stream,
                        ..Default::default()
                    });
                }
                (stream.samples, self.spans.changes[0].0)
            }
        };
        Ok(self.spans.split(first, samples, finish))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn numbered(count: usize) -> Vec<f32> {
        (0..count).map(|i| i as f32).collect()
    }

    #[test]
    fn cancelling_four_seconds_after_89_seconds_keeps_every_word_once() {
        let start = Instant::now();
        let at = |sec| start + Duration::from_secs(sec);
        let mut timeline = Timeline::new(start, Route::Dictate);
        timeline.add_screen(at(89));
        timeline.change(at(93), Route::Paused);
        timeline.undo_screen();
        assert_eq!(timeline.elapsed_ms(at(101)), 93_000);
        timeline.change(at(101), Route::Dictate);
        timeline.change(at(102), Route::Paused);
        let input = numbered(103 * 16_000);
        let expected = [&input[..93 * 16_000], &input[101 * 16_000..102 * 16_000]].concat();
        let parts = timeline.split(start, input, Finish::Dictation);
        assert!(parts.screen.is_empty());
        assert_eq!(parts.speech.len(), 94 * 16_000);
        assert!(parts.speech.samples == expected);
    }

    #[test]
    fn retry_never_sends_cancelled_or_dictation_only_speech_to_a_frame() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut timeline = Timeline::new(start, Route::Dictate);
        timeline.add_screen(at(4));
        timeline.change(at(7), Route::Paused);
        timeline.change(at(8), Route::Screen);
        timeline.change(at(10), Route::Dictate);
        timeline.add_screen(at(12));
        timeline.change(at(14), Route::Paused);
        timeline.undo_screen();
        timeline.change(at(18), Route::Dictate);
        timeline.add_screen(at(20));
        timeline.change(at(23), Route::Paused);
        let input = numbered(25 * 16);
        let expected_screen = [&input[64..112], &input[128..160], &input[320..368]].concat();
        let expected_local = [&input[..64], &input[160..224], &input[288..320]].concat();
        let parts = timeline.split(start, input, Finish::Annotation);
        assert_eq!(parts.screen, expected_screen);
        assert_eq!(parts.speech.samples, expected_local);
        assert_eq!(parts.narration().unwrap().offset_ms, 0);
    }

    #[test]
    fn a_delayed_first_buffer_and_fractional_switch_use_the_capture_clock() {
        let start = Instant::now();
        let first = start + Duration::from_millis(225);
        let mut timeline = Timeline::new(start, Route::Dictate);
        timeline.add_screen(start + Duration::from_millis(100));
        timeline.change(first + Duration::from_micros(130), Route::Dictate);
        timeline.add_screen(first + Duration::from_micros(251));
        let parts = timeline.split(first, numbered(9), Finish::Annotation);
        assert_eq!(parts.offset_ms, 125);
        assert_eq!(parts.screen, [0., 1., 2., 5., 6., 7., 8.]);
        assert_eq!(parts.speech.samples, [3., 4.]);
    }

    #[test]
    fn picker_or_failed_start_never_commits_a_screen_interval() {
        let start = Instant::now();
        let mut timeline = Timeline::new(start, Route::Dictate);
        timeline.change(start + Duration::from_millis(20), Route::Paused);
        let parts = timeline.split(start, numbered(600), Finish::Dictation);
        assert_eq!(parts.speech.samples, numbered(320));
        assert!(parts.screen.is_empty());
    }

    #[test]
    fn all_unpaused_samples_survive_repeated_changes_and_a_late_callback() {
        let start = Instant::now();
        let mut timeline = Timeline::new(start, Route::Screen);
        for n in 1..=32 {
            let at = start + Duration::from_micros(63 * n);
            if n % 2 == 1 {
                timeline.change(at, Route::Dictate);
            } else {
                timeline.add_screen(at);
            }
        }
        timeline.change(start + Duration::from_millis(3), Route::Paused);
        // A callback delivered at shutdown straddles all 32 changes and Finish.
        let parts = timeline.split(start, numbered(64), Finish::Dictation);
        assert_eq!(parts.speech.samples, numbered(48));
        assert!(parts.screen.is_empty());
    }
}
