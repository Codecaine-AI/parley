//! The microphone is moved, never copied or closed, when the bar changes hands.
//! Moves are synchronous with ordered key input. Only Finish can enter a delivery path.

use super::*;

impl ParleyCoordinator {
    /// A late worker failure belongs to its own interval, never a subsequent retry.
    pub(super) fn recover_failed_screen(&mut self, cx: &mut Context<Self>) -> bool {
        let failed = matches!(&self.active_recording,
            Some(ActiveRecording { source: CaptureSource::Screen {
                session, audio: Some(take), ..
            }, .. }) if take.has_dictation() && session.start_failed());
        if failed {
            self.leave_screen(true, true, cx);
            flash_status("Screen unavailable. Dictate paused");
        }
        failed
    }

    pub(super) fn transfer_speech(&mut self, at: Instant) -> Option<SpeechRecording> {
        self.switch_press = Default::default();
        let mut take = self.dictation.take()?;
        self.dictate.leave_bar();
        take.mic.add_screen(at);
        Some(take)
    }

    /// A picker, failed start or cancelled visual addition returns safely paused.
    pub(super) fn show_dictate(&mut self, paused: bool, cx: &mut Context<Self>) {
        let Some(take) = self.dictation.as_mut() else {
            return;
        };
        take.set_paused(paused);
        self.dictate.return_to_bar(paused, take.now_ms());
        self.set_island_phase(IslandPhase::Dictating);
        self.sync_native_pill();
        cx.notify();
    }

    /// Discard the latest visual addition on Cancel, but never the speech in it.
    /// A clean switch preserves the visual timeline too, ready for another interval.
    pub(super) fn leave_screen(
        &mut self,
        cancel: bool,
        paused: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(rec) = self.active_recording.as_mut() else {
            return false;
        };
        let CaptureSource::Screen { audio, .. } = &mut rec.source else {
            return false;
        };
        if cancel && !audio.as_ref().is_some_and(SpeechRecording::has_dictation) {
            return false;
        }
        let Some(mut take) = audio.take() else {
            return false;
        };
        let t = self.telemetry.elapsed_ms();
        take.change_route(
            self.telemetry.instant_at(t),
            if paused {
                Route::Paused
            } else {
                Route::Dictate
            },
        );
        if cancel {
            take.mic.undo_screen();
        }
        rec.set_paused(&self.telemetry, true);
        let CaptureSource::Screen {
            session,
            checkpoint,
            ..
        } = &mut rec.source
        else {
            unreachable!()
        };
        self.playback.take();
        if cancel && checkpoint.is_none() {
            self.discard_recording();
        } else {
            session.suspend();
            if let Some(overlay) = rec._metal_overlay.take() {
                for ids in [
                    &*self.telemetry.excluded_window_ids,
                    &self.telemetry.passthrough_window_ids,
                ] {
                    ids.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .retain(|&id| id != overlay.window_number());
                }
            }
            if cancel {
                let (from, previous) = checkpoint.take().expect("previous paused interval");
                self.telemetry.discard_since(from);
                rec.pause = previous;
            } else if !rec.pause.is_paused() {
                rec.pause.toggle(t);
            }
            self.parked = self.active_recording.take();
        }
        take.enter_dictate();
        self.dictation = Some(take);
        self.show_dictate(paused, cx);
        true
    }

    pub(super) fn resume_screen(&mut self, target: TargetInfo, cx: &mut Context<Self>) {
        let mut rec = self.parked.take().expect("parked screen recording");
        // A fixed target stays fixed. Screen can restart on a different display.
        let target =
            if rec.target.mode == CaptureMode::Display && target.mode == CaptureMode::Display {
                target
            } else {
                rec.target.clone()
            };
        let t = self.telemetry.elapsed_ms();
        let at = self.telemetry.instant_at(t);
        if let Some(take) = &mut self.dictation {
            take.prepare_screen(at);
        }
        let overlay = self.recording_overlay(&target, cx);
        let CaptureSource::Screen {
            session,
            audio,
            checkpoint,
            ..
        } = &mut rec.source
        else {
            unreachable!()
        };
        if !session.restart(&target, t) {
            self.parked = Some(rec);
            self.playback.take();
            self.show_dictate(true, cx);
            return;
        }
        *checkpoint = Some((t, rec.pause.clone()));
        rec.pause.resume(t);
        *audio = self.transfer_speech(at);
        self.telemetry.resume_target(&target, t);
        rec._metal_overlay = overlay;
        rec.started = Instant::now();
        rec.set_paused(&self.telemetry, false);
        self.active_recording = Some(rec);
        self.present_recording_island(cx);
    }

    /// Only an explicit Dictate finish or discard ends a parked visual take. Dictate
    /// must never finalize, transcribe or send a second copy as an annotation.
    pub(super) fn discard_parked(&mut self) {
        if let Some(parked) = self.parked.take() {
            debug_assert!(self.active_recording.is_none());
            self.active_recording = Some(parked);
            self.discard_recording();
        }
    }
}
