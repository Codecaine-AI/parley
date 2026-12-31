//! Synthetic focus reads on the same monotonic clock as a single microphone take.
use super::*;
use crate::audio::{AudioRecorder, decode_wav_16k};
use crate::features::dictate::{Finish, Route, Stream, Take, queue, save_unmatched};

fn replay(start: Instant, reads: &[(u64, Option<i32>)]) -> Coverage {
    let (request, rx) = flume::unbounded();
    let (ready, _) = flume::unbounded();
    // The worker reads once on entry and again at disconnect.
    for _ in 2..reads.len() {
        request.send(false).unwrap();
    }
    drop(request);
    let mut reads = reads.iter();
    let coverage = track(rx, ready, || {
        let &(ms, pid) = reads.next().unwrap();
        let at = start + Duration::from_millis(ms);
        (at..at, pid)
    })
    .unwrap();
    assert!(reads.next().is_none());
    coverage
}

#[test]
fn privacy_a_failed_screen_read_keeps_only_already_verified_dictation() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let mut samples = Stream::default();
    samples.push(&vec![-0.5; 89 * 16_000]);
    samples.push(&vec![0.25; 4 * 16_000]);
    let mut take = Take::fixture(at(10), samples);
    take.add_screen(at(89_010));
    let parts = take.finish(Finish::Annotation).unwrap();
    let narration = decode_wav_16k(&parts.narration().unwrap().wav_bytes).unwrap();
    assert_eq!(narration.len(), 64_000);
    assert!(narration.iter().all(|&x| x > 0.24));
    assert_eq!(parts.speech_spans, [at(10)..at(89_010)]);
    assert_eq!(parts.speech.len(), 1_424_000);

    // After registration and initial verification, only read 3 can confirm the handoff.
    for failed in [0, 3, 4] {
        let pid = |n| (n != failed).then_some(1);
        let coverage = replay(
            start,
            &[
                (0, pid(2)),
                (89_500, pid(3)),
                (91_000, pid(4)),
                (94_000, pid(5)),
            ],
        );
        let guard = Guard {
            request: flume::unbounded().0,
            worker: Some(std::thread::spawn(move || Some(coverage))),
        };
        let dir = queue::tests::temp("verified-before-screen");
        let copy = save_unmatched(&parts.speech, &dir, guard, &parts.speech_spans).unwrap();
        eprintln!(
            "Failed read {failed} (0 control), speech {}, narration {}, saved {}",
            parts.speech.len(),
            narration.len(),
            copy.is_some()
        );
        if failed == 3 {
            assert!(copy.is_none());
            assert!(!dir.exists());
        } else {
            let words = decode_wav_16k(&std::fs::read(copy.unwrap()).unwrap()).unwrap();
            assert_eq!(words.len(), 1_424_000);
            assert!(words.iter().all(|&x| x < -0.49));
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

#[test]
fn privacy_gaps_can_split_a_pause_but_never_a_cancelled_addition() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    for gap in [None, Some(2)] {
        let coverage = replay(
            start,
            &[
                (0, Some(1)),
                (10, Some(1)),
                (15, gap),
                (20, Some(1)),
                (40, Some(1)),
                (50, None),
            ],
        );
        for cancelled in [false, true] {
            let mut samples = Stream::default();
            samples.push(&[0.25; 640]);
            let mut take = Take::fixture(start, samples);
            if cancelled {
                take.add_screen(at(10));
                take.undo_screen();
            } else {
                take.change(at(10), Route::Paused);
            }
            take.change(at(20), Route::Dictate);
            take.add_screen(at(30));
            let parts = take.finish(Finish::Annotation).unwrap();
            assert_eq!(coverage.covers(&parts.speech_spans), !cancelled);
        }
        assert!(!coverage.covers(&[at(19)..at(30)]));
        assert!(!coverage.covers(&[at(9)..at(11)]));
    }
}

#[test]
fn privacy_slow_registration_precedes_first_sample_without_backdating() {
    let start = Instant::now();
    let at = move |ms| start + Duration::from_millis(ms);
    let (ready, wait) = flume::unbounded();
    let (request, rx) = flume::unbounded();
    let (registered, registration) = flume::bounded(0);
    let observer = std::thread::spawn(move || {
        let mut first = true;
        track(rx, ready, || {
            if std::mem::take(&mut first) {
                registration.recv().unwrap();
                (start..at(600), Some(1))
            } else {
                (at(89_000)..at(89_001), Some(1))
            }
        })
        .unwrap()
    });
    let (_stop, stop) = flume::unbounded();
    let (started, first_sample) = flume::unbounded();
    let device = std::thread::spawn(move || {
        assert!(AudioRecorder::synthetic(start).play(&wait, &stop));
        started.send(()).unwrap();
    });
    // The stream is prepared at 500 ms. It cannot play while registration is outstanding.
    assert_eq!(
        first_sample.recv_timeout(Duration::from_millis(25)),
        Err(RecvTimeoutError::Timeout)
    );
    registered.send(()).unwrap();
    first_sample.recv_timeout(Duration::from_secs(2)).unwrap();
    drop(request);
    device.join().unwrap();
    let coverage = observer.join().unwrap();
    assert!(!coverage.covers(&[at(500)..at(89_000)]));
    assert!(coverage.covers(&[at(600)..at(89_000)]));
    eprintln!(
        "Device prepared at 500 ms, verified at 600 ms, play released only after verification."
    );
}

#[test]
fn privacy_unavailable_focus_releases_recording_and_cancel_does_not_wait_for_ax() {
    let (ready, wait) = flume::unbounded();
    let (request, rx) = flume::unbounded();
    let now = Instant::now();
    let observer = std::thread::spawn(move || track(rx, ready, || (now..now, None)).unwrap());
    let (cancel, stop) = flume::unbounded();
    let device = AudioRecorder::synthetic(now);
    assert!(device.play(&wait, &stop));
    device.input(16_000, 1, 20)(now + Duration::from_millis(10), &[0.25; 320]);
    let (samples, first) = device.stop_samples().unwrap();
    assert_eq!(first, now - Duration::from_millis(10));
    assert_eq!(samples, [0.25; 320]);
    drop(request);
    assert!(
        !observer
            .join()
            .unwrap()
            .covers(&[now..now + Duration::from_secs(1)])
    );
    let (_pending, wait) = flume::unbounded();
    drop(cancel);
    assert!(!AudioRecorder::synthetic(now).play(&wait, &stop));
}

#[test]
fn privacy_secure_boundary_revokes_an_otherwise_covered_copy() {
    let start = Instant::now();
    let spans = [start..start + Duration::from_millis(1)];
    assert!(Guard::fixture(start, []).allows(&spans));
    let guard = Guard::fixture(start, []);
    guard.request.send(true).unwrap();
    assert!(!guard.allows(&spans));
}

#[test]
fn privacy_first_hardware_stamp_keeps_only_verified_speech_for_private_recovery() {
    use std::os::unix::fs::PermissionsExt;
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    // The original 89 s includes 10 ms of pre-roll. Also cover 89 full verified seconds,
    // a stamp exactly on the boundary, and an interrupted focus interval.
    for (stamp, handoff, gap) in [
        (590, 89_590, false),
        (590, 89_600, false),
        (600, 89_600, false),
        (605, 89_605, false),
        (590, 89_590, true),
    ] {
        let (ready, wait) = flume::unbounded();
        let (request, rx) = flume::unbounded();
        request.send(false).unwrap();
        request.send(false).unwrap();
        drop(request);
        let mut reads = [
            (start..at(600), Some(7)),
            (at(900)..at(901), (!gap).then_some(7)),
            (at(950)..at(951), Some(7)),
            (at(94_000)..at(94_001), Some(7)),
        ]
        .into_iter();
        let coverage = track(rx, ready, || reads.next().unwrap()).unwrap();
        assert!(!coverage.covers(&[at(590)..at(601)]));

        let device = AudioRecorder::synthetic(start);
        let (_cancel, stop) = flume::unbounded();
        assert!(device.play(&wait, &stop));
        let first = stamp.max(600);
        let prefix = (first - stamp) as usize * 16;
        let verified = (handoff - first) as usize * 16;
        let mut data = vec![-1.; prefix];
        data.extend((0..verified).map(|i| (i % 1024 + 1) as f32 / 2048.0));
        data.resize(data.len() + 64_000, -0.25);
        let mut input = device.input(16_000, 1, 20);
        for (n, buffer) in data.chunks(320).enumerate() {
            input(at(stamp + 20 + n as u64 * 20), buffer);
        }
        drop(input);
        device.assert_preview(&data[prefix..]);
        let mut take = Take::from_device(start, Route::Dictate, device);
        take.add_screen(at(handoff));
        let parts = take.finish(Finish::Annotation).unwrap();
        assert_eq!(parts.speech_spans, [at(first)..at(handoff)]);
        assert_eq!(parts.speech.len(), verified);
        let narration = parts.narration().unwrap();
        assert_eq!(narration.offset_ms, 0);
        assert_eq!(
            decode_wav_16k(&narration.wav_bytes).unwrap(),
            vec![-0.25; 64_000]
        );

        let guard = Guard {
            request: flume::unbounded().0,
            worker: Some(std::thread::spawn(move || Some(coverage))),
        };
        let dir = queue::tests::temp("hardware-prefix");
        let copy = save_unmatched(&parts.speech, &dir, guard, &parts.speech_spans).unwrap();
        eprintln!(
            "verified 600 ms, stamp {stamp} ms, callback {} ms, excluded {prefix}, speech {verified}, narration {}, gap {gap}, saved {}",
            stamp + 20,
            narration.sample_count,
            copy.is_some()
        );
        if gap {
            assert!(copy.is_none());
            assert!(!dir.exists());
        } else {
            let wav = copy.unwrap();
            assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(wav.metadata().unwrap().permissions().mode() & 0o777, 0o600);
            let speech = decode_wav_16k(&std::fs::read(wav).unwrap()).unwrap();
            assert!(speech == data[prefix..prefix + verified]);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}
