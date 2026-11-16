use super::*;
use crate::signature::{Signature, Strokes, MAX_SCALE, MIN_SCALE};

/// The Sign tool: the signature being stamped and where it would land.
pub(crate) struct SignTool {
    pub(crate) signature: Signature,
    /// Size of the stamp relative to how the signature was drawn.
    pub(crate) scale: f64,
    /// Page and centre of the stamp, in the displayed page's points.
    pub(crate) hover: Option<(i32, f64, f64)>,
}

const PAD_WIDTH: i32 = 560;
const PAD_HEIGHT: i32 = 200;
const PAD_PEN_WIDTH: f64 = 2.4;
/// Pointer samples closer than this to the last one only add wobble.
const PAD_MIN_SPACING: f64 = 1.2;
const SCALE_STEP: f64 = 1.15;

impl Lector {
    /// ☰ → Sign…: stamps the saved signature, or asks for one first. Pressed
    /// again it leaves the tool, like Draw.
    pub(crate) fn sign(&self) {
        if self.inner.borrow().view.doc.is_none() {
            return;
        }
        if self.tool.get() == Tool::Sign {
            self.finish_edit_mode();
            return;
        }
        match Signature::load() {
            Ok(Some(signature)) => self.start_sign(signature),
            Ok(None) => self.signature_dialog(None).present(),
            // A damaged file is replaced by the next signature saved.
            Err(error) => self.signature_dialog(Some(&error)).present(),
        }
    }

    /// Arms the Sign tool with `signature`.
    pub(crate) fn start_sign(&self, signature: Signature) {
        if !self.start_tool(Tool::Sign) {
            return;
        }
        *self.sign.borrow_mut() = Some(SignTool {
            signature,
            scale: 1.0,
            hover: None,
        });
        self.sync_edit_bar();
    }

    /// Centre that keeps the stamp on `page` when the pointer asks for
    /// `wanted`, both in the displayed page's points.
    fn sign_center(&self, sign: &SignTool, page: i32, wanted: (f64, f64)) -> Option<(f64, f64)> {
        let st = self.inner.borrow();
        let size = st.view.doc.as_ref()?.size(page, st.view.rotation);
        Some(sign.signature.center_on_page(wanted, sign.scale, size))
    }

    /// Moves the stamp preview under the pointer.
    pub(crate) fn sign_hover(&self, x: f64, y: f64) {
        let hover = self.hit_at(x, y).and_then(|(page, px, py)| {
            let sign = self.sign.borrow();
            let (cx, cy) = self.sign_center(sign.as_ref()?, page, (px, py))?;
            Some((page, cx, cy))
        });
        self.set_sign_hover(hover);
    }

    pub(crate) fn set_sign_hover(&self, hover: Option<(i32, f64, f64)>) {
        let old = match self.sign.borrow_mut().as_mut() {
            Some(sign) => std::mem::replace(&mut sign.hover, hover),
            None => return,
        };
        if old == hover {
            return;
        }
        for (page, ..) in [old, hover].into_iter().flatten() {
            self.queue_page_draw(page);
        }
    }

    pub(crate) fn step_sign_scale(&self, larger: bool) {
        let hover = {
            let mut sign = self.sign.borrow_mut();
            let Some(sign) = sign.as_mut() else {
                return;
            };
            let factor = if larger { SCALE_STEP } else { 1.0 / SCALE_STEP };
            sign.scale = (sign.scale * factor).clamp(MIN_SCALE, MAX_SCALE);
            // A larger stamp may no longer fit where it hovers.
            sign.hover = sign.hover.and_then(|(page, x, y)| {
                let (x, y) = self.sign_center(sign, page, (x, y))?;
                Some((page, x, y))
            });
            sign.hover
        };
        if let Some((page, ..)) = hover {
            self.queue_page_draw(page);
        }
        self.sync_edit_bar();
    }

    /// Stamps the signature where its preview is, as one drawing. The tool
    /// stays armed, e.g. to initial further pages.
    pub(crate) fn place_signature(&self) {
        let placed = self.sign.borrow().as_ref().and_then(|sign| {
            let (page, x, y) = sign.hover?;
            Some((page, sign.signature.placed((x, y), sign.scale)))
        });
        let Some((page, strokes)) = placed else {
            return;
        };
        let style = self.pen.get().ink_style();
        let result = {
            let st = self.inner.borrow();
            let Some(doc) = st.view.doc.as_ref() else {
                return;
            };
            let strokes = strokes
                .iter()
                .map(|stroke| {
                    stroke
                        .iter()
                        .map(|(x, y)| {
                            display_point_to_document(doc, page, st.view.rotation, *x, *y)
                        })
                        .collect()
                })
                .collect::<Vec<Vec<_>>>();
            doc.add_ink_drawing(page, &strokes, style)
        };
        match result {
            Ok(annot) => {
                // The preview returns with the next pointer motion; until
                // then the placed signature shows as it will be saved.
                self.set_sign_hover(None);
                self.push_undo(EditUndo::Drawing { page, annot });
                self.pdf_changed(page);
            }
            Err(error) => self.alert("Could not place the signature", &error),
        }
    }

    /// The pad a signature is drawn on. `note` says why it opened when that
    /// is not the user's doing, e.g. the saved signature could not be read.
    pub(crate) fn signature_dialog(&self, note: Option<&str>) -> gtk::Window {
        let strokes: Rc<RefCell<Strokes>> = Rc::default();
        let pad = DrawingArea::new();
        pad.set_content_width(PAD_WIDTH);
        pad.set_content_height(PAD_HEIGHT);
        pad.set_cursor_from_name(Some("crosshair"));
        pad.set_draw_func({
            let strokes = strokes.clone();
            move |_, cr, width, height| {
                cr.set_source_rgb(1.0, 1.0, 1.0);
                cr.paint().ok();
                // The line to sign on.
                let y = (height as f64 * 0.72).round() + 0.5;
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.2);
                cr.set_line_width(1.0);
                cr.move_to(24.0, y);
                cr.line_to(width as f64 - 24.0, y);
                cr.stroke().ok();
                for stroke in strokes.borrow().iter() {
                    paint_ink_polyline(
                        cr,
                        &crate::doc::smooth_polyline(stroke),
                        1.0,
                        crate::doc::INK_BLACK,
                        PAD_PEN_WIDTH,
                    );
                }
            }
        });

        let clear = Button::with_label("Clear");
        let forget = Button::with_label("Delete Saved");
        forget.set_tooltip_text(Some("Remove the signature Lector keeps for next time"));
        forget.set_visible(!matches!(Signature::load(), Ok(None)));
        let remember = CheckButton::with_label("Save for next time");
        remember.set_active(true);
        remember.set_tooltip_text(Some(
            "Kept in a private file in Lector's settings, not in any PDF",
        ));
        remember.set_hexpand(true);
        remember.set_halign(gtk::Align::End);
        let cancel = Button::with_label("Cancel");
        let accept = Button::with_label("Use Signature");
        accept.add_css_class("suggested-action");
        accept.set_sensitive(false);

        let drag = GestureDrag::new();
        drag.set_button(1);
        drag.connect_drag_begin({
            let (strokes, pad, accept) = (strokes.clone(), pad.clone(), accept.clone());
            move |_, x, y| {
                strokes.borrow_mut().push(vec![(x, y)]);
                accept.set_sensitive(true);
                pad.queue_draw();
            }
        });
        drag.connect_drag_update({
            let (strokes, pad) = (strokes.clone(), pad.clone());
            move |gesture, dx, dy| {
                let Some((ox, oy)) = gesture.start_point() else {
                    return;
                };
                let (x, y) = (ox + dx, oy + dy);
                let mut strokes = strokes.borrow_mut();
                let Some(stroke) = strokes.last_mut() else {
                    return;
                };
                let mut samples = ink::coalesced_motion(gesture.current_event(), x, y);
                samples.push((x, y));
                for (x, y) in samples {
                    let far = stroke
                        .last()
                        .is_none_or(|(lx, ly)| (x - lx).hypot(y - ly) >= PAD_MIN_SPACING);
                    if far && x.is_finite() && y.is_finite() {
                        stroke.push((x, y));
                    }
                }
                pad.queue_draw();
            }
        });
        pad.add_controller(drag);

        let actions = GtkBox::new(Orientation::Horizontal, 8);
        actions.append(&clear);
        actions.append(&forget);
        actions.append(&remember);
        actions.append(&cancel);
        actions.append(&accept);
        let body = GtkBox::new(Orientation::Vertical, 10);
        if let Some(note) = note {
            let note = Label::new(Some(&format!(
                "The saved signature could not be used: {note}"
            )));
            note.set_wrap(true);
            note.set_xalign(0.0);
            body.append(&note);
        }
        body.append(&pad);
        let guidance = Label::new(Some(
            "Sign with the mouse, touchpad or pen, then click the page where it goes.",
        ));
        guidance.add_css_class("dim-label");
        guidance.set_xalign(0.0);
        body.append(&guidance);
        body.append(&actions);
        let dialog = self.themed_dialog("Signature", &body);

        clear.connect_clicked({
            let (strokes, pad, accept) = (strokes.clone(), pad.clone(), accept.clone());
            move |_| {
                strokes.borrow_mut().clear();
                accept.set_sensitive(false);
                pad.queue_draw();
            }
        });
        forget.connect_clicked({
            let h = Handle(self.me.borrow().clone());
            move |forget| match Signature::forget() {
                Ok(()) => forget.set_visible(false),
                Err(error) => {
                    if let Some(ui) = h.get() {
                        ui.alert("Could not delete the saved signature", &error);
                    }
                }
            }
        });
        cancel.connect_clicked({
            let dialog = dialog.clone();
            move |_| dialog.close()
        });
        accept.connect_clicked({
            let dialog = dialog.clone();
            let h = Handle(self.me.borrow().clone());
            move |_| {
                let signature = Signature::from_pad(&strokes.borrow(), pad.width().max(1) as f64);
                let (Some(signature), Some(ui)) = (signature, h.get()) else {
                    return;
                };
                dialog.close();
                if remember.is_active() {
                    if let Err(error) = signature.save() {
                        ui.alert("Could not save the signature", &error);
                    }
                }
                ui.start_sign(signature);
            }
        });
        dialog
    }
}
