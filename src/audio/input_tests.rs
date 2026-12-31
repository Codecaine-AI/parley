//! Drive the production CPAL callback without opening a device.
use super::*;
use std::cell::Cell;

impl AudioRecorder {
    pub(crate) fn synthetic(clock_started: Instant) -> Self {
        Self {
            worker: None,
            stop_sender: None,
            samples: Default::default(),
            clock_started,
            heard_at: Default::default(),
            error: Default::default(),
            preview: None,
            shown: None,
        }
    }

    pub(crate) fn play(&self, ready: &Receiver<Instant>, stop: &Receiver<()>) -> bool {
        self.heard_at.can_start(Some(ready), stop)
    }

    pub(crate) fn input(
        &self,
        sample_rate: u32,
        channels: u16,
        latency_ms: u64,
    ) -> impl FnMut(Instant, &[f32]) {
        let config = cpal::StreamConfig {
            sample_rate,
            channels,
            buffer_size: cpal::BufferSize::Default,
        };
        let now = std::rc::Rc::new(Cell::new(self.clock_started));
        let time = now.clone();
        let mut callback = input_callback(
            config,
            self.samples.clone(),
            self.heard_at.clone(),
            move || time.get(),
        );
        let info =
            cpal::InputCallbackInfo::new(super::tests::stamp(Duration::from_millis(latency_ms)));
        move |delivered, data| {
            now.set(delivered);
            callback(data, &info);
        }
    }

    pub(crate) fn assert_preview(&self, expected: &[f32]) {
        assert!(self.samples.lock().unwrap().as_slice() == expected);
    }
}

#[test]
fn privacy_fractional_native_prefix_survives_device_retry_and_wholly_early_callbacks() {
    let start = Instant::now();
    let device = AudioRecorder::synthetic(start);
    let (ready, wait) = flume::unbounded();
    let (_cancel, stop) = flume::unbounded();
    // One ns after frame 441. Both channels of that frame must still be excluded.
    ready
        .send(start + Duration::from_nanos(10_000_001))
        .unwrap();
    drop(ready);
    assert!(device.play(&wait, &stop));
    assert!(device.play(&wait, &stop)); // Chosen device failed to play. Retry on the default.
    let mut input = device.input(44_100, 2, 20);
    let delivered = start + Duration::from_millis(20);
    input(delivered, &[]);
    input(delivered, &[-1.; 400]);
    input(delivered + Duration::from_millis(5), &[-1.; 400]);
    assert!(!device.heard_samples());
    device.assert_preview(&[]);
    let mut crossing = vec![-1.; 42 * 2];
    crossing.extend([0.5, 0.0]);
    input(delivered + Duration::from_millis(10), &crossing);
    for chunk in [127, 313] {
        input(
            delivered + Duration::from_millis(30),
            &vec![0.25; chunk * 2],
        );
    }
    drop(input);
    let (samples, first) = device.stop_samples().unwrap();
    assert_eq!(
        first,
        start + Duration::from_nanos(442 * 1_000_000_000 / 44_100)
    );
    assert_eq!(samples, [0.25; 160]); // All 441 retained frames, including the partial first window.
}
