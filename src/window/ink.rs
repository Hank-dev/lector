use super::*;

pub(crate) struct PendingInkStroke {
    /// Raw top-origin document points committed to Poppler when flushed.
    pub(crate) doc_points: Vec<(f64, f64)>,
    /// Smoothed/clamped top-origin document points for immediate live drawing.
    pub(crate) preview_doc_points: Vec<(f64, f64)>,
}

/// Completed pen strokes buffered in memory until the pen pauses, the tool
/// exits, or the document is saved/printed. Avoids O(N^2) Poppler rewrites.
pub(crate) struct PendingInkGroup {
    pub(crate) page: i32,
    pub(crate) style: crate::doc::InkStyle,
    pub(crate) strokes: Vec<PendingInkStroke>,
}

pub(crate) struct ActiveInk {
    pub(crate) page: i32,
    pub(crate) points: Vec<(f64, f64)>,
    /// The smoothed curve up to the last segment that new points no longer
    /// change, so long strokes are not re-smoothed on every motion event.
    settled: Vec<(f64, f64)>,
}

impl ActiveInk {
    pub(crate) fn new(page: i32, point: (f64, f64)) -> Self {
        Self {
            page,
            points: vec![point],
            settled: Vec::new(),
        }
    }

    pub(crate) fn push(&mut self, point: (f64, f64)) {
        self.points.push(point);
        let n = self.points.len();
        if n >= 3 {
            if self.settled.is_empty() {
                self.settled.push(self.points[0]);
            }
            crate::doc::smooth_segments(&self.points, n - 3..n - 2, &mut self.settled);
        }
    }

    /// The same curve as `smooth_polyline(&self.points)`.
    pub(crate) fn preview(&self) -> Vec<(f64, f64)> {
        let n = self.points.len();
        if n < 3 {
            return self.points.clone();
        }
        let mut curve = self.settled.clone();
        crate::doc::smooth_segments(&self.points, n - 2..n - 1, &mut curve);
        curve
    }
}

/// The pointer samples GTK coalesced into the motion `event`, oldest first,
/// in the coordinates of `(x, y)`, its newest position. Without them fast
/// strokes turn into straight segments.
pub(crate) fn coalesced_motion(event: Option<gdk::Event>, x: f64, y: f64) -> Vec<(f64, f64)> {
    use glib::translate::IntoGlib;
    let Some(event) = event.filter(|e| e.event_type() == gdk::EventType::MotionNotify) else {
        return Vec::new();
    };
    let Some((ex, ey)) = event.position() else {
        return Vec::new();
    };
    let (dx, dy) = (x - ex, y - ey);
    let (ix, iy) = (
        gdk::AxisUse::X.into_glib() as usize,
        gdk::AxisUse::Y.into_glib() as usize,
    );
    event
        .history()
        .iter()
        .map(|coord| {
            let axes = coord.axes();
            (axes[ix] + dx, axes[iy] + dy)
        })
        .collect()
}

impl Lector {
    pub(crate) fn toggle_draw(&self) {
        self.toggle_tool(Tool::Draw);
    }

    pub(crate) fn begin_ink_stroke(&self, x: f64, y: f64) {
        *self.ink_stroke.borrow_mut() = self
            .hit_at(x, y)
            .map(|(page, px, py)| ActiveInk::new(page, (px, py)));
    }

    pub(crate) fn extend_ink_stroke(&self, x: f64, y: f64) {
        if self.push_ink_point(x, y) {
            self.queue_ink_draw();
        }
    }

    fn queue_ink_draw(&self) {
        let page = self.ink_stroke.borrow().as_ref().map(|stroke| stroke.page);
        if let Some(page) = page {
            self.queue_page_draw(page);
        }
    }

    /// Extends the stroke with a motion event and the samples coalesced in it.
    pub(crate) fn extend_ink_stroke_from_event(&self, event: Option<gdk::Event>, x: f64, y: f64) {
        let mut added = false;
        for (hx, hy) in coalesced_motion(event, x, y) {
            added |= self.push_ink_point(hx, hy);
        }
        added |= self.push_ink_point(x, y);
        if added {
            self.queue_ink_draw();
        }
    }

    fn push_ink_point(&self, x: f64, y: f64) -> bool {
        let Some((page, px, py)) = self.hit_at(x, y) else {
            return false;
        };
        let scale = {
            let st = self.inner.borrow();
            st.view
                .layout
                .page_geom(page)
                .map(|geom| geom.scale)
                .unwrap_or(1.0)
                .max(0.01)
        };
        let mut stroke = self.ink_stroke.borrow_mut();
        let Some(active) = stroke.as_mut() else {
            return false;
        };
        if active.page != page {
            return false;
        }
        // Ignore sub-pixel jitter; it only adds wobble to the smoothed curve.
        let min = 1.2 / scale;
        if let Some(&(lx, ly)) = active.points.last() {
            if (px - lx).powi(2) + (py - ly).powi(2) < min * min {
                return false;
            }
        }
        active.push((px, py));
        true
    }

    pub(crate) fn finish_ink_stroke(&self) {
        let Some(stroke) = self.ink_stroke.borrow_mut().take() else {
            return;
        };
        let style = self.pen.get().ink_style();
        let prepared = {
            let st = self.inner.borrow();
            let Some(doc) = st.view.doc.as_ref() else {
                return;
            };
            let doc_points = stroke
                .points
                .iter()
                .map(|(x, y)| display_point_to_document(doc, stroke.page, st.view.rotation, *x, *y))
                .collect::<Vec<_>>();
            doc.smooth_ink_document_stroke(stroke.page, &doc_points)
                .map(|preview_doc_points| PendingInkStroke {
                    doc_points,
                    preview_doc_points,
                })
        };
        let pending_stroke = match prepared {
            Ok(pending_stroke) => pending_stroke,
            Err(error) => {
                self.queue_page_draw(stroke.page);
                self.alert("Could not add drawing", &error);
                return;
            }
        };
        let needs_flush = self
            .pending_ink
            .borrow()
            .as_ref()
            .is_some_and(|group| group.page != stroke.page || group.style != style);
        if needs_flush {
            self.flush_pending_ink();
        }
        {
            let mut pending = self.pending_ink.borrow_mut();
            match pending.as_mut() {
                Some(group) => group.strokes.push(pending_stroke),
                None => {
                    *pending = Some(PendingInkGroup {
                        page: stroke.page,
                        style,
                        strokes: vec![pending_stroke],
                    });
                }
            }
        }
        self.push_undo(EditUndo::PendingStroke { page: stroke.page });
        self.pdf_changed_soon(stroke.page);
    }

    /// Commits any buffered pen strokes to Poppler in a single update and
    /// upgrades their undo entries to reference the Poppler annotation.
    pub(crate) fn flush_pending_ink(&self) {
        let Some(group) = self.pending_ink.borrow_mut().take() else {
            return;
        };
        if group.strokes.is_empty() {
            return;
        }
        let existing = self
            .ink_groups
            .borrow()
            .get(&group.page)
            .filter(|(group_style, _)| *group_style == group.style)
            .map(|(_, annot)| annot.clone());
        let raw_strokes = group
            .strokes
            .iter()
            .map(|s| s.doc_points.clone())
            .collect::<Vec<_>>();
        let result = {
            let st = self.inner.borrow();
            let Some(doc) = st.view.doc.as_ref() else {
                return;
            };
            match existing {
                Some(annot) => doc
                    .append_ink_strokes(group.page, &annot, &raw_strokes)
                    .map(|_| annot),
                None => doc.add_ink_drawing(group.page, &raw_strokes, group.style),
            }
        };
        match result {
            Ok(annot) => {
                self.ink_groups
                    .borrow_mut()
                    .insert(group.page, (group.style, annot.clone()));
                for step in self.edit_undo.borrow_mut().iter_mut() {
                    if matches!(step, EditUndo::PendingStroke { page } if *page == group.page) {
                        *step = EditUndo::Stroke {
                            page: group.page,
                            annot: annot.clone(),
                        };
                    }
                }
            }
            Err(error) => {
                *self.pending_ink.borrow_mut() = Some(group);
                self.alert("Could not add drawing", &error);
            }
        }
    }
}
