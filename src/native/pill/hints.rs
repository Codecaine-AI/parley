//! AppKit owns tooltips and accessibility focus. Pointer actions still go through
//! the panel's down/up test against the animated Metal frame.
use super::*;
use objc2_app_kit::NSTextField;

fn hint(pres: &Pres, id: ElemId) -> Option<String> {
    let Pres::Recording {
        chips: false,
        mode,
        paused,
        keys,
        ..
    } = pres
    else {
        return None;
    };
    let (label, key) = match id {
        ElemId::Lead => return Some(mode.label().to_owned()),
        ElemId::Cancel => ("Discard", &keys.cancel),
        ElemId::Pause => (if *paused { "Resume" } else { "Pause" }, &keys.pause),
        ElemId::Finish => ("Finish", &keys.finish),
        _ => return None,
    };
    Some(if key.is_empty() {
        label.to_owned()
    } else {
        format!("{label}  ·  {key}")
    })
}

pub(super) struct HintState {
    id: ElemId,
    action: flume::Sender<PillAction>,
    focus_label: Retained<NSTextField>,
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = HintState]
    pub(super) struct ParleyControlHint;

    unsafe impl NSObjectProtocol for ParleyControlHint {}

    impl ParleyControlHint {
        #[unsafe(method(isAccessibilityElement))]
        fn accessible(&self) -> bool { !self.isHidden() }

        #[unsafe(method_id(accessibilityRole))]
        fn role(&self) -> Retained<NSString> {
            NSString::from_str(if self.ivars().id == ElemId::Lead { "AXImage" } else { "AXButton" })
        }

        #[unsafe(method_id(accessibilityLabel))]
        fn label(&self) -> Option<Retained<NSString>> { self.toolTip() }

        #[unsafe(method(accessibilityPerformPress))]
        fn press(&self) -> bool { self.activate() }

        // Full Keyboard Access can focus the AX controls directly. Never order the
        // panel key or activate Parley over the app receiving the dictation.
        #[unsafe(method(setAccessibilityFocused:))]
        fn focus_from_accessibility(&self, focused: bool) {
            if focused && !self.isHidden() {
                if let Some(window) = self.window() {
                    window.makeFirstResponder(Some(self));
                }
                self.show_hint();
            } else {
                self.ivars().focus_label.setHidden(true);
            }
        }

        #[unsafe(method(isAccessibilityFocused))]
        fn has_focus(&self) -> bool {
            !self.isHidden() && !self.ivars().focus_label.isHidden()
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_focus(&self) -> bool { !self.isHidden() }

        #[unsafe(method(becomeFirstResponder))]
        fn focus(&self) -> bool {
            self.show_hint();
            true
        }

        #[unsafe(method(resignFirstResponder))]
        fn blur(&self) -> bool {
            self.ivars().focus_label.setHidden(true);
            true
        }

        #[unsafe(method(keyDown:))]
        fn key(&self, event: &NSEvent) {
            if event.keyCode() == 48 {
                if let Some(window) = self.window() {
                    if event.modifierFlags().contains(objc2_app_kit::NSEventModifierFlags::Shift) {
                        window.selectPreviousKeyView(Some(self));
                    } else {
                        window.selectNextKeyView(Some(self));
                    }
                }
            } else if matches!(event.keyCode(), 36 | 49) {
                if !event.isARepeat() { self.activate(); }
            } else {
                unsafe { let _: () = msg_send![super(self), keyDown: event]; }
            }
        }
    }
);

impl ParleyControlHint {
    fn activate(&self) -> bool {
        if self.isHidden() {
            return false;
        }
        let action = match self.ivars().id {
            ElemId::Cancel => PillAction::Cancel,
            ElemId::Pause => PillAction::TogglePause,
            ElemId::Finish => PillAction::Finish,
            _ => return false,
        };
        self.ivars().action.try_send(action).is_ok()
    }

    pub(super) fn install(
        mtm: MainThreadMarker,
        parent: &NSView,
        action: &flume::Sender<PillAction>,
    ) -> [Retained<Self>; 4] {
        let controls = [ElemId::Lead, ElemId::Cancel, ElemId::Pause, ElemId::Finish].map(|id| {
            let focus_label = NSTextField::labelWithString(&NSString::from_str(""), mtm);
            focus_label.setBackgroundColor(Some(&NSColor::blackColor()));
            focus_label.setTextColor(Some(&NSColor::whiteColor()));
            focus_label.setDrawsBackground(true);
            focus_label.setHidden(true);
            parent.addSubview(&focus_label);
            let this = mtm.alloc::<Self>().set_ivars(HintState {
                id,
                action: action.clone(),
                focus_label,
            });
            let view: Retained<Self> =
                unsafe { msg_send![super(this), initWithFrame: NSRect::default()] };
            view.setHidden(true);
            parent.addSubview(&view);
            view
        });
        for (i, view) in controls.iter().enumerate() {
            // The panel retains all four sibling views for the same lifetime.
            unsafe {
                view.setNextKeyView(Some(&controls[(i + 1) % controls.len()]));
            }
        }
        controls
    }

    fn show_hint(&self) {
        let Some(text) = self.toolTip() else { return };
        let label = &self.ivars().focus_label;
        label.setStringValue(&text);
        label.sizeToFit();
        label.setFrameOrigin(NSPoint::new(
            f64::from(model::CX) - label.frame().size.width / 2.0,
            f64::from(PANEL_H - model::TOP - 30.0),
        ));
        label.setHidden(false);
    }

    pub(super) fn set_hint(&self, pres: &Pres) {
        let text = hint(pres, self.ivars().id).map(|s| NSString::from_str(&s));
        self.setToolTip(text.as_deref());
        if text.is_none() {
            self.setHidden(true);
            self.ivars().focus_label.setHidden(true);
        } else if !self.ivars().focus_label.isHidden() {
            self.show_hint();
        }
    }

    pub(super) fn follow(&self, frame: &FrameState) {
        if self.toolTip().is_none() {
            return;
        }
        let Some(e) = frame
            .elems
            .iter()
            .find(|e| e.id == self.ivars().id && e.enabled && e.alpha >= 0.95)
        else {
            self.setHidden(true);
            self.ivars().focus_label.setHidden(true);
            return;
        };
        let [x, y, w, h] = e.rect;
        let rect = NSRect::new(
            NSPoint::new(x.into(), (PANEL_H - y - h).into()),
            NSSize::new(w.into(), h.into()),
        );
        if self.frame() != rect {
            self.setFrame(rect);
        }
        if self.isHidden() {
            self.setHidden(false);
        }
    }
}
