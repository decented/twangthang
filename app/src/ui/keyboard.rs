//! Keep the focused text field above the soft keyboard.
//!
//! NativeActivity does not resize for the IME (the game draws fullscreen,
//! immersive), so the keyboard simply covered the field (Settings → Relays).
//! The platform measures the keyboard (Android: the IME window inset, over
//! JNI, polled while a field has focus) and the engine pans the whole egui UI
//! up just far enough, like Android's `adjustPan`: every egui layer gets a
//! translation, which egui also applies to hit testing. Screens need nothing
//! of their own, any `TextEdit` is covered. The canvas (backdrop, game) does
//! not move.
//!
//! Also: Back closes the keyboard but leaves egui's focus on the field, and a
//! tap on a focused field does not open the keyboard again (egui-winit asks
//! for it only when a field gains focus). So when the keyboard closes under a
//! focused field, the focus is dropped, and the next tap opens it again.

/// Space kept between the field's bottom edge and the keyboard (points).
pub const MARGIN: f32 = 14.0;

/// How fast the pan follows (1/s): the keyboard slides in over ~0.25 s.
const RATE: f32 = 18.0;

/// How far (points) to lift the UI so a field whose bottom edge is at
/// `field_bottom` (unlifted) sits [`MARGIN`] above a keyboard `keyboard_h`
/// tall, on a screen `screen_h` tall. Never down, never more than the
/// keyboard is tall.
pub fn lift_for(field_bottom: f32, screen_h: f32, keyboard_h: f32) -> f32 {
    if keyboard_h <= 0.0 {
        return 0.0;
    }
    (field_bottom + MARGIN - (screen_h - keyboard_h)).clamp(0.0, keyboard_h)
}

/// The pan, frame to frame.
#[derive(Default)]
pub struct KeyboardLift {
    /// Applied this frame (points, upwards).
    lift: f32,
    /// The focused field's bottom edge without any lift, from the last
    /// frame's IME output; `None` when no text field has focus.
    field_bottom: Option<f32>,
    /// The keyboard was measured open under the focused field.
    shown: bool,
    /// Layers that carry a transform from us.
    lifted: Vec<egui::LayerId>,
}

impl KeyboardLift {
    /// A text field had focus last frame (the platform measures the keyboard
    /// only then).
    pub fn field_focused(&self) -> bool {
        self.field_bottom.is_some()
    }

    /// The pan applied this frame (points).
    pub fn lift(&self) -> f32 {
        self.lift
    }

    /// Start of a frame: this frame's pan from last frame's field and the
    /// measured keyboard (`keyboard_h` points). True when the keyboard was
    /// closed under a focused field (Back): drop the focus.
    pub fn begin(&mut self, keyboard_h: f32, screen_h: f32, dt: f32) -> bool {
        let open = keyboard_h > 0.0;
        let closed = self.field_bottom.is_some() && self.shown && !open;
        self.shown = self.field_bottom.is_some() && open;
        let target = self.field_bottom.map_or(0.0, |b| lift_for(b, screen_h, keyboard_h));
        self.lift += (target - self.lift) * crate::util::smooth(RATE, dt.max(0.0));
        if (target - self.lift).abs() < 0.5 {
            self.lift = target;
        }
        closed
    }

    /// Pan every layer drawn now (and `extra` layers that are only painted,
    /// never shown as an Area) up by the current lift; undo it once the lift
    /// is back to zero. Call after `begin_pass`, before the screens' UI.
    pub fn apply(&mut self, ctx: &egui::Context, extra: &[egui::LayerId]) {
        if self.lift == 0.0 {
            for layer in self.lifted.drain(..) {
                ctx.set_transform_layer(layer, egui::emath::TSTransform::IDENTITY);
            }
            return;
        }
        let mut layers: Vec<egui::LayerId> = ctx.memory(|m| m.areas().visible_layer_ids()).into_iter().collect();
        layers.extend_from_slice(extra);
        layers.extend(self.lifted.iter().copied());
        layers.sort_by_key(|l| (l.order, l.id.value()));
        layers.dedup();
        let t = egui::emath::TSTransform::from_translation(egui::vec2(0.0, -self.lift));
        for &layer in &layers {
            ctx.set_transform_layer(layer, t);
        }
        self.lifted = layers;
    }

    /// End of a frame: where the focused field is (`ime`, egui's output, in
    /// screen coordinates, i.e. lifted).
    pub fn end(&mut self, ime: Option<&egui::output::IMEOutput>) {
        self.field_bottom = ime.map(|i| i.rect.max.y + self.lift);
        if self.field_bottom.is_none() {
            self.shown = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lift_clears_the_keyboard_and_never_overshoots() {
        // 900 pt screen, keyboard 300 pt: the visible area ends at 600.
        assert_eq!(lift_for(500.0, 900.0, 300.0), 0.0, "a field well above the keyboard stays put");
        assert_eq!(lift_for(600.0 - MARGIN, 900.0, 300.0), 0.0);
        assert_eq!(lift_for(700.0, 900.0, 300.0), 100.0 + MARGIN, "lifted just clear, with the margin");
        assert_eq!(lift_for(899.0, 900.0, 300.0), 300.0, "never more than the keyboard is tall");
        assert_eq!(lift_for(700.0, 900.0, 0.0), 0.0, "no keyboard, no lift");
        assert_eq!(lift_for(700.0, 900.0, -5.0), 0.0);
    }

    fn ime_at(bottom: f32) -> egui::output::IMEOutput {
        let rect = egui::Rect::from_min_max(egui::pos2(20.0, bottom - 40.0), egui::pos2(300.0, bottom));
        egui::output::IMEOutput { rect, cursor_rect: rect }
    }

    #[test]
    fn follows_the_field_and_reports_a_closed_keyboard() {
        let mut k = KeyboardLift::default();
        assert!(!k.begin(0.0, 900.0, 0.016));
        k.end(Some(&ime_at(700.0)));
        assert!(k.field_focused());
        // The keyboard is not measured yet: nothing moves, nothing "closed".
        assert!(!k.begin(0.0, 900.0, 0.016));
        assert_eq!(k.lift(), 0.0);
        k.end(Some(&ime_at(700.0)));
        // It opens: the pan converges on the target.
        for _ in 0..120 {
            assert!(!k.begin(300.0, 900.0, 0.016));
            let lifted = 700.0 - k.lift();
            k.end(Some(&ime_at(lifted)));
        }
        assert_eq!(k.lift(), 100.0 + MARGIN);
        // Back closes it under the focused field: drop the focus.
        assert!(k.begin(0.0, 900.0, 0.016));
        k.end(None);
        assert!(!k.field_focused());
        for _ in 0..120 {
            assert!(!k.begin(0.0, 900.0, 0.016));
            k.end(None);
        }
        assert_eq!(k.lift(), 0.0, "back down once no field has focus");
    }

    /// The real thing: a focused TextEdit near the bottom of a 900 pt screen,
    /// a 300 pt keyboard. egui reports the field (and hit-tests it) above it.
    #[test]
    fn a_focused_text_edit_ends_up_above_the_keyboard() {
        let ctx = egui::Context::default();
        let mut k = KeyboardLift::default();
        let mut text = String::new();
        let id = egui::Id::new("field");
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(450.0, 900.0));
        let mut last_ime = None;
        for frame in 0..90 {
            let raw = egui::RawInput { screen_rect: Some(screen), time: Some(frame as f64 / 60.0), ..Default::default() };
            ctx.begin_pass(raw);
            let keyboard = if frame < 2 { 0.0 } else { 300.0 };
            k.begin(keyboard, 900.0, 1.0 / 60.0);
            k.apply(&ctx, &[egui::LayerId::background()]);
            egui::Area::new(egui::Id::new("screen")).fixed_pos(egui::Pos2::ZERO).show(&ctx, |ui| {
                ui.add_space(820.0);
                let r = ui.add(egui::TextEdit::singleline(&mut text).id(id).desired_width(300.0));
                if frame == 0 {
                    r.request_focus();
                }
            });
            let out = ctx.end_pass();
            last_ime = out.platform_output.ime;
            k.end(last_ime.as_ref());
        }
        let ime = last_ime.expect("the field keeps focus");
        assert!(ime.rect.max.y <= 600.0 - MARGIN + 0.5, "field bottom {} is above the keyboard top 600", ime.rect.max.y);
        assert!(ime.rect.max.y >= 600.0 - MARGIN - 1.0, "and only just: {}", ime.rect.max.y);
        // Touches follow the pan: the field's lifted position is the field's layer.
        let layer = egui::LayerId::new(egui::Order::Middle, egui::Id::new("screen"));
        assert_eq!(ctx.layer_id_at(ime.rect.center()), Some(layer));
    }
}
