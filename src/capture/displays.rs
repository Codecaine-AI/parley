//! A visit starts on a press, not when ScreenCaptureKit finishes opening the stream.
//! Input stays in display-local points for the overlay and AX. Only at finish do we put
//! it on the movie canvas, with the same aspect fit that the movie and candidates use.

use std::sync::{Arc, Mutex};

use crate::model::{InteractionEvent, RgbaFrame, SCALE, Stroke, TargetFrame, TargetInfo};
use crate::screens::Screen;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Visit {
    pub t: u64,
    pub display_id: u32,
    pub frame: TargetFrame,
}

/// A recording owns this history. The sampler consumes changes in order, even if the
/// pointer already came back to the original display before the worker woke up.
#[derive(Clone, Debug, Default)]
pub(crate) struct Track(Arc<Mutex<Vec<Visit>>>, Arc<std::sync::atomic::AtomicBool>);

impl Track {
    pub(super) fn pop(&self) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop();
    }

    pub(super) fn set_suspended(&self, value: bool) {
        self.1.store(value, std::sync::atomic::Ordering::Release);
    }

    pub fn suspended(&self) -> bool {
        self.1.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn current(&self) -> Option<Visit> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last()
            .copied()
    }

    pub fn at(&self, index: usize) -> Option<Visit> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(index)
            .copied()
    }

    pub(super) fn push(&self, visit: Visit) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(visit);
    }
}

pub(super) struct Follow {
    pub track: Track,
    screens: Vec<Screen>,
}

impl Follow {
    pub fn new(display_id: u32, frame: TargetFrame, screens: Vec<Screen>) -> Self {
        let track = Track::default();
        track.push(Visit {
            t: 0,
            display_id,
            frame,
        });
        Self { track, screens }
    }

    pub fn destination(&self, point: [f64; 2], t: u64) -> Option<Visit> {
        // Never snap a gap between different-height displays to its nearest screen.
        let screen = self
            .screens
            .iter()
            .find(|s| crate::screens::contains(s.frame, point))?;
        Some(Visit {
            t,
            display_id: screen.id,
            frame: crate::screens::with_scale(screen.frame, screen.scale),
        })
    }
}

/// Half-open intervals separate visits, including two visits to the same display.
pub(crate) fn boundaries(events: &[InteractionEvent]) -> Vec<u64> {
    let mut times: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            InteractionEvent::DisplayChange { t, .. } => Some(*t),
            _ => None,
        })
        .collect();
    times.sort_unstable();
    times
}

pub(crate) fn span(changes: &[u64], t: u64) -> std::ops::Range<u64> {
    let i = changes.partition_point(|&at| at <= t);
    let start = if i == 0 { 0 } else { changes[i - 1] };
    start..changes.get(i).copied().unwrap_or(u64::MAX)
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Fit {
    pub rect: [f64; 4],
    canvas: TargetFrame,
    source: TargetFrame,
}

impl Fit {
    pub fn new(canvas: TargetFrame, source: TargetFrame) -> Self {
        let scale = (canvas.width / source.width).min(canvas.height / source.height);
        let w = source.width * scale / canvas.width;
        let h = source.height * scale / canvas.height;
        Self {
            rect: [(1.0 - w) / 2.0, (1.0 - h) / 2.0, w, h],
            canvas,
            source,
        }
    }

    fn point(&self, x: &mut f32, y: &mut f32) {
        let [left, top, w, h] = self.rect.map(|v| v as f32);
        *x = left + *x * w;
        *y = top + *y * h;
    }

    fn bounds(&self, bounds: &mut [i32; 4]) {
        let [left, top, w, h] = self.rect;
        let [x, y, width, height] = bounds.map(f64::from);
        let sx = w * self.canvas.width / self.source.width;
        let sy = h * self.canvas.height / self.source.height;
        *bounds = [
            left * self.canvas.width + x * sx,
            top * self.canvas.height + y * sy,
            width * sx,
            height * sy,
        ]
        .map(|v| v.round() as i32);
    }

    pub fn candidate(&self, frame: RgbaFrame, (width, height): (u32, u32)) -> RgbaFrame {
        if self.canvas == self.source {
            return frame;
        }
        let mut out = RgbaFrame::new(
            frame.t_ms,
            width,
            height,
            [0, 0, 0, 255].repeat((width * height) as usize),
        );
        let [x, y, w, h] = self.rect.map(|v| v as f32);
        let (cw, ch) = (width as f32, height as f32);
        crate::render::blit_scaled(&mut out, &frame, [x * cw, y * ch, w * cw, h * ch], 0.0);
        out
    }
}

pub(crate) fn map_to_canvas(
    target: &TargetInfo,
    events: &mut [InteractionEvent],
    strokes: &mut [Stroke],
    log: &mut crate::windows::ActivityLog,
    shots: Option<&mut crate::appshot::Shots>,
) {
    let mut visits: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            InteractionEvent::DisplayChange { t, frame, .. } => {
                Some((*t, Fit::new(target.frame, *frame)))
            }
            _ => None,
        })
        .collect();
    if visits.is_empty() {
        return;
    }
    visits.sort_by_key(|v| v.0);
    let at = |t| {
        let i = visits.partition_point(|&(start, _)| start <= t);
        i.checked_sub(1).map(|i| visits[i].1)
    };
    for event in events {
        let Some(fit) = at(event.timestamp_ms()) else {
            continue;
        };
        match event {
            InteractionEvent::Click { x, y, .. }
            | InteractionEvent::Scroll { x, y, .. }
            | InteractionEvent::Point { x, y, .. } => fit.point(x, y),
            InteractionEvent::Drag {
                x0,
                y0,
                x1,
                y1,
                path,
                ..
            } => {
                fit.point(x0, y0);
                fit.point(x1, y1);
                for [x, y] in path {
                    fit.point(x, y);
                }
            }
            _ => {}
        }
    }
    for stroke in strokes {
        let Some(fit) = at(stroke.t0) else { continue };
        for p in stroke.pts.chunks_exact_mut(3) {
            let (mut x, mut y) = (p[0] as f32 / SCALE as f32, p[1] as f32 / SCALE as f32);
            fit.point(&mut x, &mut y);
            p[0] = (x * SCALE as f32).round() as i32;
            p[1] = (y * SCALE as f32).round() as i32;
        }
        stroke.fw = target.frame.width.round() as u32;
        stroke.fh = target.frame.height.round() as u32;
    }
    for snapshot in &mut log.windows {
        if let Some(fit) = at(snapshot.t) {
            for window in &mut snapshot.windows {
                fit.bounds(&mut window.bounds);
            }
        }
    }
    for sample in &mut log.cursor {
        if let Some(fit) = at(sample.0) {
            fit.point(&mut sample.1, &mut sample.2);
        }
    }
    if let Some(shots) = shots {
        for shot in &mut shots.timeline.observations {
            if let Some(fit) = at(shot.t) {
                fit.bounds(&mut shot.frame);
            }
        }
    }
}

/// One stream. start is mouse-down, offset is the first movie sample on the
/// common capture clock. The next start, never teardown latency, ends this clip.
pub(crate) struct Clip {
    pub path: Option<std::path::PathBuf>,
    pub start: u64,
    pub offset: u64,
    pub frame: TargetFrame,
}

#[derive(serde::Serialize)]
struct Part<'a> {
    path: Option<&'a std::path::Path>,
    fallback: Option<std::path::PathBuf>,
    at: u64,
    duration: u64,
    from: u64,
    delay: u64,
    rect: [f64; 4],
}

fn parts<'a>(
    target: &TargetInfo,
    clips: &'a [Clip],
    duration: u64,
    cuts: &crate::pause::Cuts,
) -> Vec<Part<'a>> {
    let mut parts = Vec::new();
    for (i, clip) in clips.iter().enumerate() {
        let end = clips.get(i + 1).map_or(duration, |next| next.start);
        let rect = Fit::new(target.frame, clip.frame).rect;
        for (start, end) in cuts.kept(clip.start, end) {
            parts.push(Part {
                fallback: None,
                path: clip.path.as_deref().filter(|_| clip.offset < end),
                at: cuts.shift(start),
                duration: end - start,
                from: start.saturating_sub(clip.offset),
                delay: clip.offset.saturating_sub(start),
                rect,
            });
        }
    }
    parts
}

pub(super) fn join(
    target: &TargetInfo,
    clips: &[Clip],
    duration: u64,
    cuts: &crate::pause::Cuts,
    frames: &[RgbaFrame],
) -> Option<std::path::PathBuf> {
    let dir = clips.iter().find_map(|c| c.path.as_ref())?.parent()?;
    let output = dir.join("recording.mp4");
    let temp = dir.join("recording.joined.mp4");
    let plan = dir.join("recording.join.json");
    let (width, height) = super::capture_size(target, 2560.0);
    let mut parts = parts(target, clips, duration, cuts);
    for (i, part) in parts.iter_mut().enumerate() {
        // These candidates already exclude pauses and fit the canvas.
        let at = frames.partition_point(|f| f.t_ms < part.at);
        if let Some(frame) = frames.get(at).filter(|f| f.t_ms < part.at + part.duration) {
            let path = dir.join(format!("recording.visit-{i}.png"));
            if crate::render::save_png(frame, &path).is_ok() {
                part.fallback = Some(path);
            }
        }
    }
    let made = (|| -> anyhow::Result<()> {
        std::fs::write(
            &plan,
            serde_json::to_vec(&serde_json::json!({
                "width": width, "height": height, "parts": parts,
            }))?,
        )?;
        let started = std::time::Instant::now();
        let copied = crate::helper::join_displays(&plan, &temp)?;
        super::parley_log(format!(
            "Joined {} clips in {} ms ({})",
            clips.len(),
            started.elapsed().as_millis(),
            if copied { "copied" } else { "encoded" },
        ));
        Ok(())
    })();
    // Atomically replace the first raw clip. Never publish raw clips with
    // pauses or teardown on failure. Keep only filtered candidates in that case.
    let published = made.and_then(|_| Ok(std::fs::rename(&temp, &output)?));
    let cleanup = |path: &std::path::Path| {
        if let Err(error) = std::fs::remove_file(path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            super::parley_log(format!("Could not remove {}: {error}", path.display()));
        }
    };
    cleanup(&plan);
    for path in clips
        .iter()
        .filter_map(|c| c.path.as_ref())
        .chain(parts.iter().filter_map(|p| p.fallback.as_ref()))
    {
        if published.is_err() || *path != output {
            cleanup(path);
        }
    }
    if let Err(error) = published {
        super::parley_log(format!("Could not join display recordings: {error:#}"));
        cleanup(&temp);
        return None;
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{SharedCaptureTelemetry, track_shift_ink};
    use crate::model::{CaptureMode, KeyframeReason, TranscriptData};
    use crate::pause::{Cuts, Span};
    use crate::windows::{ActivityLog, CursorSample};

    fn setup() -> (TargetInfo, Arc<SharedCaptureTelemetry>, Track) {
        let display = |id, frame, scale| Screen {
            id,
            frame,
            visible: frame,
            scale,
            safe_top: 0.,
        };
        let screens = vec![
            display(1, [0., 0., 320., 180.], 2.),
            display(2, [-360., -100., 360., 640.], 1.),
        ];
        let target = TargetInfo {
            mode: CaptureMode::Display,
            app: None,
            bundle_id: None,
            window_title: None,
            window_id: None,
            display_id: 1,
            frame: crate::screens::with_scale(screens[0].frame, 2.),
        };
        let follow = Follow::new(1, target.frame, screens);
        let track = follow.track.clone();
        let input = SharedCaptureTelemetry::new(flume::unbounded().0);
        input.set_capture_target(CaptureMode::Display, None);
        input.reset_input(target.frame, Some(follow));
        (target, input, track)
    }

    #[test]
    fn only_accepted_presses_move_the_recording_and_the_first_press_counts() {
        let (target, input, track) = setup();
        let draw = input.draw_mask();
        track_shift_ink(&input, (-270., 60.), true, false);
        assert!(
            !input.block_press(-270., 60., draw, || true),
            "excluded panel"
        );
        assert!(!input.block_press(310., -20., draw, || false), "gap");
        assert!(track.at(1).is_none());
        input.pointer_down(100, -270., 60.);
        input.pointer_up(120, -270., 60., false);
        assert_eq!(track.at(1).unwrap().display_id, 2);
        assert!(input.contains_screen_point(-1., 0.));
        assert!(
            !input.contains_screen_point(0., 0.),
            "seam belongs to primary"
        );
        input.pause_input();
        assert!(!input.block_press(100., 90., draw, || false));
        input.pointer_down(140, 100., 90.);
        assert!(track.at(2).is_none());
        input.resume_input();
        *input.started_at.lock().unwrap() =
            std::time::Instant::now() - std::time::Duration::from_millis(180);
        assert!(input.block_press(0., 90., draw, || false));
        assert!(input.release_press(0., 90.));
        assert_eq!(track.at(2).unwrap().display_id, 1);
        *input.started_at.lock().unwrap() =
            std::time::Instant::now() - std::time::Duration::from_millis(260);
        assert!(input.block_press(-270., 60., draw, || false));
        assert!(input.release_press(-90., 380.));
        assert_eq!(track.at(3).unwrap().display_id, 2);
        let (events, strokes) = input.finish_session();
        assert!(
            matches!(&events[1], InteractionEvent::Click { t: 100, x, y, .. } if (*x,*y) == (0.25,0.25))
        );
        assert_eq!(strokes.len(), 2);
        assert_eq!(strokes[0].pin, Some(1));
        assert_eq!(strokes[0].normalized_points(), [[0., 0.5]]);
        assert!(strokes[1].boxed);
        assert_eq!(strokes[1].normalized_points(), [[0.25, 0.25], [0.75, 0.75]]);
        input.reset_for_session(target.frame);
        assert!(
            !input.block_press(-270., 60., draw, || false),
            "fixed target"
        );
        assert!(input.display_visit().is_none());
        assert!(input.finish_session().0.is_empty());
    }

    #[test]
    fn two_quick_clicks_at_the_same_relative_point_keep_both_visits() {
        let (target, input, track) = setup();
        for (t, x, y) in [(100, -180., 220.), (180, 160., 90.)] {
            input.pointer_down(t, x, y);
            input.pointer_up(t + 20, x, y, false);
        }
        let (mut events, mut strokes) = input.finish_session();
        assert!(input.display_visit().is_none());
        assert_eq!(track.at(2).unwrap().display_id, 1);
        assert!(track.at(3).is_none());
        map_to_canvas(
            &target,
            &mut events,
            &mut strokes,
            &mut ActivityLog::default(),
            None,
        );
        let clicks = crate::sketch::settled_events(&events);
        assert_eq!(
            clicks
                .iter()
                .filter(|e| matches!(e, InteractionEvent::Click { .. }))
                .count(),
            2
        );
        // No candidate during the portrait visit. Its movie seek must still use
        // the press time and never borrow either of the landscape pictures.
        let frames =
            [50, 210].map(|t| RgbaFrame::new(t, 64, 36, [80, 80, 80, 255].repeat(64 * 36)));
        let keys = crate::keyframes::select_keyframes(
            &frames,
            &[],
            &mut [],
            &events,
            &TranscriptData::default(),
            6,
        );
        assert_eq!(keys.len(), 2);
        assert_eq!((keys[0].0.t, keys[0].1.rgba[0]), (100, 0));
        assert_eq!((keys[1].0.t, keys[1].1.rgba[0]), (210, 80));
        assert!(keys.iter().all(|(k, _)| k.cursor == Some([0.5, 0.5])));
    }

    #[test]
    fn repeated_screen_intervals_preserve_prior_marks_and_drop_a_cancelled_addition() {
        let (target, input, track) = setup();
        let mut session = crate::pause::Session::default();
        assert!(input.start_press(100, 100., 45., true));
        assert!(input.end_press(120, 100., 45., true));
        input.pause_input();
        session.toggle(200);
        let checkpoint = session.clone();
        track.set_suspended(true);
        input.pointer_down(250, -180., 220.);
        assert!(track.at(1).is_none());
        session.resume(500);
        input.resume_target(&target, 500);
        track.set_suspended(false);
        input.resume_input();
        assert!(input.start_press(520, 200., 45., true));
        assert!(input.end_press(550, 200., 45., true));
        input.pause_input();
        input.discard_since(500);
        session = checkpoint;
        session.resume(900);
        input.resume_target(&target, 900);
        input.resume_input();
        assert!(input.start_press(950, 225., 90., true));
        assert!(input.end_press(980, 225., 90., true));
        let (mut events, mut strokes) = input.finish_session();
        let cuts = session.finish().unwrap();
        cuts.cut_events(&mut events);
        cuts.cut_strokes(&mut strokes);
        assert_eq!(boundaries(&events), [200]);
        assert_eq!(strokes.len(), 2);
        assert_eq!((strokes[0].t0, strokes[1].t0), (100, 250));
    }

    fn action_sequence(input: &SharedCaptureTelemetry) {
        input.pointer_down(900, 240., 45.);
        input.pointer_up(935, 240., 45., false);
        assert!(input.start_press(1000, -270., 60., true));
        assert!(input.end_press(1040, -270., 60., true));
        assert!(input.start_press(2200, 80., 45., true));
        assert!(input.end_press(2250, 240., 135., true));
    }

    fn cuts() -> Cuts {
        Cuts::new(vec![Span {
            start_ms: 1400,
            end_ms: 1600,
        }])
    }

    #[test]
    fn rapid_return_preserves_local_pins_clicks_and_boxes_on_their_own_images() {
        let (target, input, _) = setup();
        action_sequence(&input);
        let (mut events, mut strokes) = input.finish_session();
        let cuts = cuts();
        cuts.cut_strokes(&mut strokes);
        cuts.cut_events(&mut events);
        let mut log = ActivityLog {
            cursor: vec![CursorSample(1100, 0.25, 0.25)],
            ..Default::default()
        };
        map_to_canvas(&target, &mut events, &mut strokes, &mut log, None);
        let CursorSample(_, x, y) = log.cursor[0];
        assert!((x - 0.42089844).abs() < 0.0001);
        assert_eq!(y, 0.25);
        assert_eq!(strokes[0].pts, [4209, 2500, 0]);
        assert_eq!(strokes[1].pts, [2500, 2500, 0, 7500, 7500, 50]);
        assert_eq!(boundaries(&events), [1000, 2000]);
        let mut marks = crate::sketch::marks_for_capture(&strokes, &events);
        let frames: Vec<_> = [(920, 10), (1220, 80), (2020, 40)]
            .into_iter()
            .map(|(t, v)| RgbaFrame::new(t, 64, 36, [v, 0, 0, 255].repeat(64 * 36)))
            .collect();
        let selected = crate::keyframes::select_keyframes(
            &frames,
            &strokes,
            &mut marks,
            &events,
            &TranscriptData::default(),
            6,
        );
        assert_eq!(selected.len(), 3);
        assert_eq!(selected[0].0.reason, KeyframeReason::Click);
        assert_eq!(selected[0].0.cursor, Some([0.75, 0.25]));
        assert_eq!(
            selected[0].1.rgba[0], 10,
            "click result stayed on its display"
        );
        assert_eq!(
            selected[1].1.rgba[0], 80,
            "pin did not use nearer initial frame"
        );
        assert_eq!(selected[2].1.rgba[0], 40);
        assert_eq!(selected[2].0.t, 2050, "box release after pause cut");
    }

    #[test]
    fn identical_pixels_do_not_merge_ink_across_a_display_change_even_under_budget_pressure() {
        let (target, input, _) = setup();
        action_sequence(&input);
        let (events, mut strokes) = input.finish_session();
        for stroke in &mut strokes {
            stroke.pin = None;
            stroke.boxed = false;
            stroke.pts = vec![2500, 2500, 0, 7500, 7500, 20];
        }
        let mut marks = crate::sketch::marks_for_capture(&strokes, &events);
        assert_eq!(marks.len(), 2);
        let frames =
            [100, 1200, 2400].map(|t| RgbaFrame::new(t, 64, 36, [90, 90, 90, 255].repeat(64 * 36)));
        let selected = crate::keyframes::select_keyframes(
            &frames,
            &strokes,
            &mut marks,
            &events,
            &TranscriptData::default(),
            1,
        );
        assert_eq!(selected.len(), 2);
        assert_ne!(marks[0].frame, marks[1].frame);
        let mut plain = frames[2].clone();
        let mut key = selected[1].0.clone();
        key.mark_id = None;
        key.file.clear();
        key.t = 2200;
        crate::render::annotate_keyframe_marks_in_place(
            &mut plain,
            &key,
            &strokes[..1],
            &[],
            &events,
        );
        assert_eq!(plain.rgba, frames[2].rgba, "ink from another visit leaked");
        let fit = Fit::new(
            target.frame,
            crate::screens::with_scale([-360., -100., 360., 640.], 1.),
        );
        let mut bounds = [0, 0, 360, 640];
        fit.bounds(&mut bounds);
        assert_eq!(bounds, [109, 0, 101, 180]);
    }

    #[test]
    fn stream_setup_never_shifts_later_actions_or_reuses_paused_frames() {
        let (target, input, track) = setup();
        action_sequence(&input);
        let clips: Vec<_> = [100, 1120, 2350]
            .into_iter()
            .enumerate()
            .map(|(i, offset)| {
                let visit = track.at(i).unwrap();
                Clip {
                    start: visit.t,
                    offset,
                    path: Some(format!("{i}.mp4").into()),
                    frame: visit.frame,
                }
            })
            .collect();
        let kept = parts(&target, &clips, 3200, &cuts());
        assert_eq!(
            kept.iter()
                .map(|p| (p.at, p.duration, p.from, p.delay))
                .collect::<Vec<_>>(),
            [
                (0, 1000, 0, 100),
                (1000, 400, 0, 120),
                (1400, 600, 480, 0),
                (2000, 1000, 0, 150)
            ]
        );
        let paused = Cuts::new(vec![Span {
            start_ms: 1050,
            end_ms: Span::OPEN,
        }]);
        let kept = parts(&target, &clips, 3200, &paused);
        assert_eq!(kept.len(), 2);
        assert!(
            kept[1].path.is_none(),
            "the new stream opened only after Pause"
        );
    }

    /// Annotate, Dictate, Annotate on one display: the clips are copied, not encoded again, and
    /// the second clip's first picture is held from the switch until its stream opened.
    #[test]
    #[ignore = "requires ffmpeg and PARLEY_HELPER pointing at target/debug/parley-helper"]
    fn clips_of_one_display_join_without_encoding() -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(crate::make_bundle_id());
        std::fs::create_dir(&dir)?;
        let clip = |name: &str, color: &str, size: &str| -> anyhow::Result<std::path::PathBuf> {
            let path = dir.join(name);
            let status = std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-f", "lavfi", "-i"])
                // Lime from 1 s on, and x264's default reordered frames, as Parley's own movies
                // have: they once put the whole picture 67 ms behind the sound.
                .arg(format!(
                    "color=c={color}:s={size}:d=2:r=30,drawbox=c=lime:t=fill:enable='gte(t,1)'"
                ))
                .args(["-c:v", "libx264"])
                .arg(&path)
                .status()?;
            assert!(status.success());
            Ok(path)
        };
        let (red, blue) = (clip("a.mp4", "red", "640x360")?, clip("b.mp4", "blue", "640x360")?);
        let portrait = clip("c.mp4", "lime", "360x640")?;
        let part = |path, at, duration, delay, rect| Part {
            path: Some(path),
            fallback: None,
            at,
            duration,
            from: 0,
            delay,
            rect,
        };
        let full = [0., 0., 1., 1.];
        let join = |parts: Vec<Part>, name: &str| -> anyhow::Result<(bool, std::path::PathBuf)> {
            let (plan, out) = (dir.join("plan.json"), dir.join(name));
            std::fs::write(
                &plan,
                serde_json::to_vec(
                    &serde_json::json!({ "width": 640, "height": 360, "parts": parts }),
                )?,
            )?;
            Ok((crate::helper::join_displays(&plan, &out)?, out))
        };
        let (copied, movie) = join(
            vec![part(&red, 0, 1_500, 0, full), part(&blue, 1_500, 1_900, 400, full)],
            "same.mp4",
        )?;
        assert!(copied);
        assert_eq!(crate::helper::probe(&movie)?.duration_ms, 3_400);
        // The second clip is 400 ms late: its own first second runs from 1,900 to 2,900.
        let times = [0, 950, 1_005, 1_495, 1_500, 1_700, 1_900, 2_850, 2_905];
        let frames = crate::helper::frames(&movie, crate::helper::FrameTimes::Precise(&times), 0)?;
        assert_eq!(frames.len(), times.len());
        for f in &frames {
            let color = match f.t_ms {
                0..1_000 => 0,
                1_500..2_900 => 2,
                _ => 1,
            };
            assert!(f.rgba[(180 * 640 + 320) * 4 + color] > 200, "at {}", f.t_ms);
        }
        let (copied, _) = join(
            vec![
                part(&red, 0, 1_000, 0, full),
                part(&portrait, 1_000, 1_000, 0, [0.34, 0., 0.32, 1.]),
            ],
            "other.mp4",
        )?;
        assert!(!copied, "another display's picture has to be fitted");
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    // No screen, microphone, transcription, GUI or network. Exercises the real Swift
    // writer, decoder and Rust bundle pipeline with a pause in the portrait visit.
    #[test]
    #[ignore = "requires ffmpeg and PARLEY_HELPER pointing at target/debug/parley-helper"]
    fn synthetic_display_movie_and_bundle() -> anyhow::Result<()> {
        let (target, input, track) = setup();
        action_sequence(&input);
        let (mut events, mut strokes) = input.finish_session();
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("{}.parley", crate::make_bundle_id()));
        std::fs::create_dir(&dir)?;
        let mut clips = Vec::new();
        for (i, (color, size, offset)) in [
            ("red", "640x360", 100),
            ("lime", "360x640", 1120),
            ("blue", "640x360", 2350),
        ]
        .into_iter()
        .enumerate()
        {
            let path = dir.join(if i == 0 {
                "recording.mp4".into()
            } else {
                format!("recording.visit-{i}.mp4")
            });
            let status = std::process::Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    &format!("color=c={color}:s={size}:d=2:r=30"),
                    "-c:v",
                    "libx264",
                    "-preset",
                    "ultrafast",
                ])
                .arg(&path)
                .status()?;
            assert!(status.success());
            let visit = track.at(i).unwrap();
            clips.push(Clip {
                path: Some(path),
                start: visit.t,
                frame: visit.frame,
                offset,
            });
        }
        let cuts = cuts();
        let mut recording = crate::capture::ScreenRecording {
            video: None,
            clips,
            video_offset_ms: 0,
            duration_ms: 3200,
            frames: vec![],
        };
        recording.finish_movie(&target, &cuts);
        let movie = recording
            .video
            .expect("join failed, check PARLEY_HELPER and the capture log");
        assert_eq!(movie, dir.join("recording.mp4"));
        assert_eq!(std::fs::read_dir(&dir)?.count(), 1);
        assert_eq!(crate::helper::probe(&movie)?.duration_ms, 3000);
        let times = [920, 999, 1000, 1200, 1400, 1999, 2000, 2020];
        let frames = crate::helper::frames(&movie, crate::helper::FrameTimes::Precise(&times), 0)?;
        assert_eq!(frames.len(), times.len());
        for f in &frames {
            assert_eq!((f.width, f.height), (640, 360));
            let color = (f.t_ms / 1000) as usize;
            assert!(
                f.rgba[(180 * 640 + 320) * 4 + color] > 200,
                "wrong display at {}",
                f.t_ms
            );
            assert_eq!(f.rgba[(180 * 640 + 10) * 4 + color] < 10, color == 1);
        }
        cuts.cut_events(&mut events);
        cuts.cut_strokes(&mut strokes);
        map_to_canvas(
            &target,
            &mut events,
            &mut strokes,
            &mut ActivityLog::default(),
            None,
        );
        // Start with 89 seconds of Dictate speech. Only the three seconds of active
        // Screen audio belong in this bundle, including both sides of the visual pause.
        use crate::shared::speech::{
            Stream,
            mic::{Finish, Route, Take},
        };
        let start = std::time::Instant::now();
        let at = |ms| start + std::time::Duration::from_millis(ms);
        let mut samples = Stream::default();
        for (ms, value) in [(89_000, -0.5), (1_400, 0.125), (200, -0.75), (1_600, 0.25)] {
            samples.push(&vec![value; ms * 16]);
        }
        let mut take = Take::fixture(start, samples);
        take.add_screen(at(89_000));
        take.change(at(90_400), Route::Paused);
        take.change(at(90_600), Route::Screen);
        take.change(at(92_200), Route::Paused);
        let parts = take.finish(Finish::Annotation)?;
        assert_eq!(parts.speech.len(), 89_000 * 16);
        let audio = parts.narration()?;
        assert_eq!(audio.offset_ms, 0);
        let pcm = crate::audio::decode_wav_pcm16(&audio.wav_bytes)?;
        assert!(
            pcm[..1_400 * 16]
                .iter()
                .all(|&s| s == crate::audio::pcm16(0.125))
        );
        assert!(
            pcm[1_400 * 16..]
                .iter()
                .all(|&s| s == crate::audio::pcm16(0.25))
        );
        assert_eq!(audio.duration_ms, recording.duration_ms);
        std::fs::write(dir.join("audio.wav"), audio.wav_bytes)?;
        let (_, bundle, _) = crate::build_bundle_from_parts(
            &dir,
            target,
            recording.duration_ms,
            frames,
            strokes,
            events,
            TranscriptData::default(),
            Some(movie.clone()),
            None,
            crate::SourceExtras {
                autocrop: Some(Some(Default::default())),
                full_frames: Some(crate::movie_keyframes_with_cache(
                    movie,
                    0,
                    Vec::new(),
                    true,
                )),
                ..Default::default()
            },
        )?;
        assert_eq!(bundle.keyframes.len(), 3);
        assert_eq!(bundle.marks.len(), 2);
        assert_eq!(bundle.audio.as_deref(), Some("audio.wav"));
        assert_eq!(bundle.video.as_deref(), Some("recording.mp4"));
        let saved: crate::model::ParleyBundle =
            serde_json::from_slice(&std::fs::read(dir.join("parley.json"))?)?;
        assert_eq!(saved.events, bundle.events);
        for k in &bundle.keyframes {
            assert!(dir.join(&k.file).is_file());
        }
        eprintln!("Synthetic display proof: {}", dir.display());
        Ok(())
    }
}
