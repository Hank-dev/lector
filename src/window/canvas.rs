use super::*;

impl Lector {
    pub(crate) fn cancel_view_restore(&self) {
        let mut st = self.inner.borrow_mut();
        st.layout_gen = st.layout_gen.wrapping_add(1);
        st.ignore_scroll = false;
    }

    pub(crate) fn canvas_scroll(&self, ctrl: bool, dy: f64) -> glib::Propagation {
        if canvas_scroll_response(ctrl, dy, self.pinch_active.get()) == glib::Propagation::Stop {
            if ctrl && dy != 0.0 && !self.pinch_active.get() {
                self.zoom_by_at(ctrl_scroll_zoom_factor(dy), None);
            }
            glib::Propagation::Stop
        } else {
            // New user panning wins over the bounded post-layout restore.
            self.cancel_view_restore();
            glib::Propagation::Proceed
        }
    }

    pub(crate) fn draw_page(
        &self,
        cr: &gtk::cairo::Context,
        index: i32,
        dpr: f64,
        width: i32,
        height: i32,
    ) {
        let (geom, exact_raster, visible_raster) = {
            let mut st = self.inner.borrow_mut();
            let Some(geom) = st.view.layout.page_geom(index) else {
                return;
            };
            let key = st.raster_key(&geom, dpr.max(1.0));
            let cached = st.raster.get(&key);
            let exact_raster = cached.is_some();
            let visible_raster = cached
                .map(|surf| (surf, 0))
                .or_else(|| st.raster.get_page(&key));
            (geom, exact_raster, visible_raster)
        };
        if let Some((surf, delta)) = visible_raster {
            // Rotate in normalized page coordinates before fitting the new CSS geometry.
            // No new surface or Poppler rendering is needed for immediate feedback.
            let (dest_w, dest_h) = page_paint_size(&geom);
            let dest_w = (width as f64).max(dest_w);
            let dest_h = (height as f64).max(dest_h);
            cr.save().ok();
            cr.scale(dest_w, dest_h);
            match delta {
                90 => cr.translate(1.0, 0.0),
                180 => cr.translate(1.0, 1.0),
                270 => cr.translate(0.0, 1.0),
                _ => {}
            }
            cr.rotate((delta as f64).to_radians());
            paint_raster(cr, &surf, 1.0, 1.0);
            cr.restore().ok();
        }
        if !exact_raster {
            // Pages away from the view are pruned when the queue is served.
            self.queue_raster(index);
        }
        let st = self.inner.borrow();
        let Some(doc) = st.view.doc.as_ref() else {
            return;
        };
        let annotations = st
            .annotations
            .as_ref()
            .map(|store| store.for_document(&doc.path))
            .unwrap_or(&[]);
        let rotation = st.view.rotation;
        let (page_width, page_height) = doc.size(index, 0);
        draw_annotations(
            cr,
            AnnotationDrawing {
                annotations,
                page: index,
                page_width,
                page_height,
                rotation,
                scale: geom.scale,
                targeted: st.pane.targeted_annotation.as_deref(),
            },
        );
        draw_page_overlays(
            cr,
            PageDrawing {
                doc,
                geom: &geom,
                rotation,
                selection: st.view.selection,
                search_hits: &st.search.hits,
                current_hit: st.search.idx,
            },
        );
        let pdf_mode = st.view.pdf_mode;
        let palette = st.theme.pdf_palette();
        let accent = st.theme.accent_rgb();
        let ink = |rgb| preview_rgb(rgb, pdf_mode, palette);
        if !exact_raster {
            // Until Poppler re-renders, keep committed ink visible.
            for (style, stroke) in doc.ink_display_strokes(index, rotation) {
                paint_ink_polyline(cr, &stroke, geom.scale, ink(style.rgb), style.width);
            }
        }
        if let Some(pending) = self.pending_ink.borrow().as_ref() {
            if pending.page == index {
                let color = ink(pending.style.rgb);
                for stroke in &pending.strokes {
                    let display = stroke
                        .preview_doc_points
                        .iter()
                        .map(|(x, y)| {
                            crate::annotations::document_point_to_display(
                                *x,
                                *y,
                                page_width,
                                page_height,
                                rotation,
                            )
                        })
                        .collect::<Vec<_>>();
                    paint_ink_polyline(cr, &display, geom.scale, color, pending.style.width);
                }
            }
        }
        if let Some(stroke) = self.ink_stroke.borrow().as_ref() {
            if stroke.page == index {
                let pen = self.pen.get();
                paint_ink_polyline(
                    cr,
                    &stroke.preview(),
                    geom.scale,
                    ink(pen.color.rgb()),
                    pen.width.points(),
                );
            }
        }
        if let Some(sign) = self.sign.borrow().as_ref() {
            if let Some((_, x, y)) = sign.hover.filter(|(page, ..)| *page == index) {
                let pen = self.pen.get();
                for stroke in sign.signature.placed((x, y), sign.scale) {
                    paint_ink_polyline(
                        cr,
                        &stroke,
                        geom.scale,
                        ink(pen.color.rgb()),
                        pen.width.points(),
                    );
                }
            }
        }
        if self.tool.get() == Tool::Text {
            paint_free_text_frames(
                cr,
                &doc.free_text_rects(index),
                page_width,
                page_height,
                rotation,
                geom.scale,
                accent,
            );
        }
        if let Some(draft) = self.text_draft.borrow().as_ref() {
            if draft.page == index {
                paint_free_text_draft(
                    cr,
                    TextPreview {
                        rect: draft.rect(doc),
                        text: &draft.text,
                        cursor: draft.cursor,
                        size: draft.size,
                        rgb: ink(draft.rgb),
                        accent,
                        page_width,
                        page_height,
                        rotation,
                        scale: geom.scale,
                    },
                );
            }
        }
    }

    /// Reflows for a new viewport size. Returns false when the size was not
    /// taken because a view restore is running; the caller retries later.
    pub(crate) fn on_resize(&self, w: f64, h: f64) -> bool {
        if !viewport_resize_should_reflow(self.inner.borrow().ignore_scroll) {
            return false;
        }
        let changed = {
            let mut st = self.inner.borrow_mut();
            let nw = w.max(1.0);
            let nh = h.max(1.0);
            let changed = (st.view.view_w - nw).abs() > 0.5 || (st.view.view_h - nh).abs() > 0.5;
            st.view.view_w = nw;
            st.view.view_h = nh;
            changed
        };
        if changed {
            self.reflow();
        }
        true
    }

    pub(crate) fn on_scroll(&self) {
        let st = self.inner.borrow();
        if st.ignore_scroll {
            return;
        }
        if st.view.layout_mode == LayoutMode::Continuous && st.view.doc.is_some() {
            drop(st);
            self.sync_page_widgets(false);
            let page = page_in_view(
                &self.inner.borrow().view.layout.pages,
                self.scrolled.vadjustment().value(),
                self.scrolled.height() as f64,
            );
            let chrome = {
                let mut st = self.inner.borrow_mut();
                if let Some(next) = continuous_scroll_page_changed(st.view.page, page) {
                    st.view.page = next;
                    st.remember_view();
                    true
                } else {
                    false
                }
            };
            if chrome {
                self.update_chrome();
            }
            self.ensure_visible_rasters();
        }
    }

    /// Repaints every page widget, e.g. after a change that can show on any.
    pub(crate) fn queue_pages_draw(&self) {
        for (_, da) in self.page_widgets.borrow().iter() {
            da.queue_draw();
        }
    }

    /// Repaints one page. Pointer-driven changes (a pen stroke, a selection,
    /// typed text) touch one page; repainting the others costs a full-page
    /// blit and upload each, on every motion event.
    pub(crate) fn queue_page_draw(&self, page: i32) {
        if let Some((_, da)) = self
            .page_widgets
            .borrow()
            .iter()
            .find(|(index, _)| *index == page)
        {
            da.queue_draw();
        }
    }

    pub(crate) fn queue_raster(&self, index: i32) {
        self.raster_pending.borrow_mut().insert(index);
        self.kick_raster_idle();
    }

    pub(crate) fn ensure_visible_rasters(&self) {
        let view_top = self.scrolled.vadjustment().value();
        let view_h = self.scrolled.height() as f64;
        let needed = {
            let st = self.inner.borrow();
            if st.view.doc.is_none() {
                Vec::new()
            } else {
                pages_intersecting_view(&st.view.layout.pages, view_top, view_h, VIEW_PAGE_PAD)
            }
        };
        {
            let dpr = self.page_dpr();
            let mut st = self.inner.borrow_mut();
            // At small zooms more pages are near the view than the base
            // capacity holds; evicting them would re-render on every scroll.
            st.raster.retain_visible_fallbacks(&needed);
            st.raster
                .set_capacity(RASTER_CACHE_PAGES.max(needed.len() * 2));
            let mut pending = self.raster_pending.borrow_mut();
            pending.retain(|index| needed.contains(index));
            for index in needed {
                let Some(geom) = st.view.layout.page_geom(index) else {
                    continue;
                };
                if !st.raster.contains(&st.raster_key(&geom, dpr)) {
                    pending.insert(index);
                } else {
                    pending.remove(&index);
                }
            }
        }
        self.kick_raster_idle();
    }

    /// True while page rendering waits for a burst of edits to end.
    pub(crate) fn rasters_held(&self) -> bool {
        self.ink_stroke.borrow().is_some() || self.raster_hold.borrow().is_some()
    }

    /// Postpones page rendering while edits arrive in quick succession (pen
    /// strokes, typing in a form). Poppler renders on this thread, so
    /// rendering after each edit would stall the next one. The old pixels
    /// stay on screen, with new ink painted over them, until edits pause.
    pub(crate) fn hold_rasters(&self) {
        let pending = self.raster_hold.borrow_mut().take();
        if let Some(timer) = pending {
            timer.remove();
        }
        let h = Handle(self.me.borrow().clone());
        let timer =
            glib::timeout_add_local_once(Duration::from_millis(RASTER_HOLD_MS), move || {
                if let Some(ui) = h.get() {
                    ui.raster_hold.borrow_mut().take();
                    ui.resume_rasters();
                }
            });
        *self.raster_hold.borrow_mut() = Some(timer);
    }

    /// Ends [`Self::hold_rasters`] now, e.g. when the drawing tool is left.
    pub(crate) fn release_rasters(&self) {
        // Taken in its own statement: resuming reads the hold again.
        let pending = self.raster_hold.borrow_mut().take();
        if let Some(timer) = pending {
            timer.remove();
            self.resume_rasters();
        }
    }

    fn resume_rasters(&self) {
        self.flush_pending_ink();
        self.ensure_visible_rasters();
        if self.inner.borrow().pane.sidebar == Sidebar::Thumbs {
            self.schedule_thumbs();
        }
    }

    pub(crate) fn kick_raster_idle(&self) {
        if self.raster_busy.get() || self.rasters_held() {
            return;
        }
        if self.raster_pending.borrow().is_empty() {
            self.schedule_prefetch();
            return;
        }
        self.raster_busy.set(true);
        let gen = self.inner.borrow().raster_gen;
        let h = Handle(self.me.borrow().clone());
        glib::idle_add_local_once(move || {
            if let Some(ui) = h.get() {
                ui.raster_one(gen);
            }
        });
    }

    pub(crate) fn raster_one(&self, gen: u64) {
        if self.rasters_held() {
            self.raster_busy.set(false);
            return;
        }
        if raster_idle_is_stale(gen, self.inner.borrow().raster_gen) {
            self.raster_busy.set(false);
            self.kick_raster_idle();
            return;
        }
        let Some(index) = self.take_next_raster_index() else {
            self.raster_busy.set(false);
            self.kick_raster_idle();
            return;
        };
        // Reuse compatible pixels during a gesture. Poppler and recoloring run
        // on this thread and would otherwise stall input at every intermediate
        // scale. Newly exposed pages without a fallback still get rendered.
        let preview_available = self.pinch_active.get() && {
            let mut st = self.inner.borrow_mut();
            let key = st
                .view
                .layout
                .page_geom(index)
                .map(|geom| st.raster_key(&geom, self.page_dpr()));
            key.is_some_and(|key| st.raster.get_page(&key).is_some())
        };
        if !preview_available {
            self.render_page_raster(index);
        }
        self.raster_busy.set(false);
        self.kick_raster_idle();
    }

    /// Renders page `index` for the current view unless that raster is cached.
    fn render_page_raster(&self, index: i32) {
        let dpr = self.page_dpr();
        let rendered = {
            let st = self.inner.borrow();
            let (Some(doc), Some(geom)) = (st.view.doc.as_ref(), st.view.layout.page_geom(index))
            else {
                return;
            };
            let key = st.raster_key(&geom, dpr);
            if st.raster.contains(&key) {
                return;
            }
            raster_page(
                doc,
                &geom,
                st.view.rotation,
                st.view.pdf_mode,
                st.theme.pdf_palette(),
                dpr,
            )
            .map(|surf| (key, surf))
        };
        if let Some((key, surf)) = rendered {
            self.inner.borrow_mut().raster.insert(key, surf);
            self.queue_page_draw(index);
        }
    }

    /// Once the pages near the view are rendered and the reader has paused,
    /// renders the next page (then the previous one), so scrolling on finds
    /// it ready instead of stalling on Poppler mid-scroll.
    fn schedule_prefetch(&self) {
        let gen = self.prefetch_gen.get().wrapping_add(1);
        self.prefetch_gen.set(gen);
        let h = Handle(self.me.borrow().clone());
        glib::timeout_add_local_once(Duration::from_millis(PREFETCH_IDLE_MS), move || {
            if let Some(ui) = h.get() {
                if ui.prefetch_gen.get() == gen {
                    ui.prefetch_one();
                }
            }
        });
    }

    fn prefetch_one(&self) {
        if self.raster_busy.get()
            || self.rasters_held()
            || self.pinch_active.get()
            || !self.raster_pending.borrow().is_empty()
        {
            return;
        }
        let dpr = self.page_dpr();
        let near = self.visible_canvas_pages();
        let target = {
            let st = self.inner.borrow();
            // Other layouts hold only the pages on screen.
            if st.view.layout_mode != LayoutMode::Continuous {
                return;
            }
            let (Some(first), Some(last)) = (near.first(), near.last()) else {
                return;
            };
            [last + 1, first - 1]
                .into_iter()
                .filter_map(|index| st.view.layout.page_geom(index))
                .find(|geom| !st.raster.contains(&st.raster_key(geom, dpr)))
                .map(|geom| geom.index)
        };
        if let Some(index) = target {
            self.render_page_raster(index);
            self.schedule_prefetch();
        }
    }

    pub(crate) fn take_next_raster_index(&self) -> Option<i32> {
        let view_top = self.scrolled.vadjustment().value();
        let st = self.inner.borrow();
        let pages = &st.view.layout.pages;
        let needed = pages_intersecting_view(
            pages,
            view_top,
            self.scrolled.height() as f64,
            VIEW_PAGE_PAD,
        );
        let mut pending = self.raster_pending.borrow_mut();
        pending.retain(|index| needed.contains(index));
        let next = pending.iter().copied().min_by_key(|index| {
            let y = pages
                .iter()
                .find(|page| page.index == *index)
                .map(|page| page.y)
                .unwrap_or(0.0);
            ((y - view_top).abs() * 1000.0) as i64
        })?;
        pending.remove(&next);
        Some(next)
    }

    pub(crate) fn finish_pinch(&self) {
        self.pinch_active.set(false);
        self.ensure_visible_rasters();
    }

    pub(crate) fn page_dpr(&self) -> f64 {
        self.window.scale_factor().max(1) as f64
    }

    pub(crate) fn hit_at(&self, x: f64, y: f64) -> Option<(i32, f64, f64)> {
        let st = self.inner.borrow();
        let widgets = self.page_widgets.borrow();
        for (index, da) in widgets.iter() {
            let Some(b) = da.compute_bounds(&self.pages_box) else {
                continue;
            };
            let x0 = b.x() as f64;
            let y0 = b.y() as f64;
            let w = b.width() as f64;
            let h = b.height() as f64;
            if x >= x0 && x <= x0 + w && y >= y0 && y <= y0 + h {
                let geom = st.view.layout.page_geom(*index)?;
                let scale = geom.scale.max(0.01);
                return Some((*index, (x - x0) / scale, (y - y0) / scale));
            }
        }
        None
    }

    pub(crate) fn alert(&self, message: &str, detail: &str) {
        let alert = gtk::AlertDialog::builder()
            .modal(true)
            .message(message)
            .detail(detail)
            .build();
        alert.show(Some(&self.window));
    }

    pub(crate) fn capture_anchor(&self, focus: Option<(f64, f64)>) -> ViewportAnchor {
        let (view_x, view_y) = focus.unwrap_or_else(|| {
            (
                (self.scrolled.width() as f64 * 0.5).max(0.0),
                (self.scrolled.height() as f64 * 0.5).max(0.0),
            )
        });
        let st = self.inner.borrow();
        let (offset_x, offset_y) = self.canvas_center_offset(st.view.layout.content_size);
        let content_x = self.scrolled.hadjustment().value() + view_x - offset_x;
        let content_y = self.scrolled.vadjustment().value() + view_y - offset_y;
        anchor_from_content(&st.view.layout.pages, content_x, content_y, view_x, view_y)
    }

    fn canvas_center_offset(&self, (w, h): (f64, f64)) -> (f64, f64) {
        (
            ((self.scrolled.width() as f64 - w.ceil()) * 0.5)
                .floor()
                .max(0.0),
            ((self.scrolled.height() as f64 - h.ceil()) * 0.5)
                .floor()
                .max(0.0),
        )
    }

    pub(crate) fn apply_anchor(&self, anchor: ViewportAnchor) {
        let (x, y) = {
            let st = self.inner.borrow();
            let (offset_x, offset_y) = self.canvas_center_offset(st.view.layout.content_size);
            let (x, y) = restored_scroll(anchor, &st.view.layout.pages);
            (x + offset_x, y + offset_y)
        };
        let h = self.scrolled.hadjustment();
        let v = self.scrolled.vadjustment();
        h.set_value(clamp_adjustment(x, h.lower(), h.upper(), h.page_size()));
        v.set_value(clamp_adjustment(y, v.lower(), v.upper(), v.page_size()));
    }

    pub(crate) fn apply_view_restore(&self, restore: ViewRestore) {
        match restore {
            ViewRestore::Anchor(anchor) => self.apply_anchor(anchor),
            ViewRestore::CurrentPage => self.scroll_to_current(),
            ViewRestore::Location(location) => {
                let horizontal = self.scrolled.hadjustment();
                horizontal.set_value(clamp_adjustment(
                    location.horizontal,
                    horizontal.lower(),
                    horizontal.upper(),
                    horizontal.page_size(),
                ));
                let vertical = self.scrolled.vadjustment();
                vertical.set_value(clamp_adjustment(
                    location.vertical,
                    vertical.lower(),
                    vertical.upper(),
                    vertical.page_size(),
                ));
            }
            ViewRestore::Region { page, rect } => self.show_region(page, rect),
        }
        // Adjustment callbacks are suppressed during reflow. Reconcile the
        // virtualized pages explicitly against the restored viewport, not the
        // old scroll position at which the new layout was initially installed.
        self.sync_visible_page_widgets();
        self.ensure_visible_rasters();
    }

    fn show_region(&self, page: i32, rect: DocumentRect) {
        let target = {
            let st = self.inner.borrow();
            let Some(doc) = st.view.doc.as_ref() else {
                return;
            };
            let (offset_x, offset_y) = self.canvas_center_offset(st.view.layout.content_size);
            let h = self.scrolled.hadjustment();
            let v = self.scrolled.vadjustment();
            region_scroll(
                &st.view.layout.pages,
                doc,
                st.view.rotation,
                page,
                rect,
                (
                    h.value() - offset_x,
                    v.value() - offset_y,
                    self.scrolled.width() as f64,
                    self.scrolled.height() as f64,
                ),
                SEARCH_HIT_MARGIN,
            )
            .map(|(x, y)| (x + offset_x, y + offset_y))
        };
        let Some((x, y)) = target else {
            return;
        };
        let h = self.scrolled.hadjustment();
        let v = self.scrolled.vadjustment();
        h.set_value(clamp_adjustment(x, h.lower(), h.upper(), h.page_size()));
        v.set_value(clamp_adjustment(y, v.lower(), v.upper(), v.page_size()));
    }

    fn viewport_allocated(&self) -> bool {
        let (content_w, content_h) = self.inner.borrow().view.layout.content_size;
        let req_w = content_w.ceil().max(1.0);
        let req_h = content_h.ceil().max(1.0);
        let h = self.scrolled.hadjustment();
        let v = self.scrolled.vadjustment();
        let page_w = h.page_size();
        let page_h = v.page_size();
        page_w > 1.0
            && page_h > 1.0
            && (h.upper() - req_w.max(page_w)).abs() <= 2.0
            && (v.upper() - req_h.max(page_h)).abs() <= 2.0
    }

    pub(crate) fn schedule_view_restore(&self, restore: ViewRestore) {
        let already_allocated = self.viewport_allocated();
        let gen = {
            let mut st = self.inner.borrow_mut();
            st.layout_gen = st.layout_gen.wrapping_add(1);
            st.ignore_scroll = !already_allocated;
            st.layout_gen
        };
        if already_allocated {
            return;
        }
        let h = Handle(self.me.borrow().clone());
        let mut attempts = 0_u8;
        glib::timeout_add_local(std::time::Duration::from_millis(16), move || {
            let Some(ui) = h.get() else {
                return glib::ControlFlow::Break;
            };
            if ui.inner.borrow().layout_gen != gen {
                return glib::ControlFlow::Break;
            }

            let allocated = ui.viewport_allocated();
            ui.apply_view_restore(restore);
            attempts += 1;
            if allocated || attempts >= 6 {
                ui.inner.borrow_mut().ignore_scroll = false;
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    pub(crate) fn reflow(&self) {
        self.reflow_restore(ViewRestore::Anchor(self.capture_anchor(None)));
    }

    pub(crate) fn reflow_restore(&self, restore: ViewRestore) {
        let reset_rasters = {
            let st = &mut *self.inner.borrow_mut();
            if st.view.doc.is_none() {
                return;
            }
            st.ignore_scroll = true;
            let doc = st.view.doc.as_ref().expect("document checked above");
            let vw = self.scrolled.width() as f64;
            let vh = self.scrolled.height() as f64;
            if vw > 1.0 {
                st.view.view_w = vw;
            }
            if vh > 1.0 {
                st.view.view_h = vh;
            }
            let old_scale = st.view.layout.scale;
            let old_rotation = st.view.rotation;
            let old_mode = st.view.pdf_mode;
            st.view.layout = Layout::compute(
                doc,
                st.view.layout_mode,
                st.view.zoom,
                st.view.rotation,
                st.view.page,
                st.view.view_w.max(200.0),
                st.view.view_h.max(200.0),
                st.view.dual_cover,
            );
            let reset = raster_cache_needs_reset(
                old_scale,
                st.view.layout.scale,
                old_rotation,
                st.view.rotation,
                old_mode,
                st.view.pdf_mode,
            );
            let clear = raster_cache_needs_clear(
                old_scale,
                st.view.layout.scale,
                old_rotation,
                st.view.rotation,
                old_mode,
                st.view.pdf_mode,
            );
            if clear {
                st.raster.clear();
            }
            if reset {
                st.raster_gen = st.raster_gen.wrapping_add(1);
            }
            reset
        };
        if reset_rasters {
            self.raster_pending.borrow_mut().clear();
        }
        let structure = {
            let st = self.inner.borrow();
            PageStructure::from_layout(st.view.layout_mode, &st.view.layout)
        };
        if self.rendered_structure.borrow().as_ref() == Some(&structure) {
            self.sync_visible_page_widgets();
        } else {
            self.rebuild_pages();
        }
        self.update_chrome();
        self.apply_view_restore(restore);
        self.schedule_view_restore(restore);
        self.ensure_visible_rasters();
    }

    pub(crate) fn visible_canvas_pages(&self) -> Vec<i32> {
        let view_top = self.scrolled.vadjustment().value();
        let view_h = self.scrolled.height() as f64;
        let st = self.inner.borrow();
        if st.view.layout_mode != LayoutMode::Continuous {
            return st.view.layout.pages.iter().map(|page| page.index).collect();
        }
        pages_intersecting_view(&st.view.layout.pages, view_top, view_h, VIEW_PAGE_PAD)
    }

    /// Puts page widgets for the pages near the view and repaints them all,
    /// e.g. after a layout change.
    pub(crate) fn sync_visible_page_widgets(&self) {
        self.sync_page_widgets(true);
    }

    /// Like [`Self::sync_visible_page_widgets`] but repaints only widgets that
    /// moved or changed size; scrolling alone does not change a page's pixels.
    pub(crate) fn sync_page_widgets(&self, repaint_all: bool) {
        let ((content_w, content_h), has_pages) = {
            let st = self.inner.borrow();
            (
                st.view.layout.content_size,
                !st.view.layout.pages.is_empty(),
            )
        };
        self.pages_box.set_size_request(
            content_w.ceil().max(1.0) as i32,
            content_h.ceil().max(1.0) as i32,
        );
        let view_w = self.scrolled.width() as f64;
        let view_h = self.scrolled.height() as f64;
        self.pages_box
            .set_valign(if content_h + 0.5 < view_h.max(1.0) {
                gtk::Align::Center
            } else {
                gtk::Align::Start
            });
        if content_w + 0.5 <= view_w.max(1.0) {
            self.scrolled.hadjustment().set_value(0.0);
        }
        if !has_pages {
            return;
        }
        let needed = self.visible_canvas_pages();
        let visible_geoms = {
            let st = self.inner.borrow();
            needed
                .iter()
                .filter_map(|index| st.view.layout.page_geom(*index))
                .collect::<Vec<_>>()
        };
        let current = self
            .page_widgets
            .borrow()
            .iter()
            .map(|(index, _)| *index)
            .collect::<Vec<_>>();
        if current != needed {
            let keep = needed.iter().copied().collect::<HashSet<_>>();
            let h = Handle(self.me.borrow().clone());
            let mut widgets = self.page_widgets.borrow_mut();
            widgets.retain(|(index, da)| {
                if keep.contains(index) {
                    true
                } else {
                    self.pages_box.remove(da);
                    false
                }
            });
            for geom in &visible_geoms {
                if widgets.iter().any(|(existing, _)| *existing == geom.index) {
                    continue;
                }
                let da = self.make_page_da(*geom, &h);
                self.pages_box.put(&da, geom.x, geom.y);
                widgets.push((geom.index, da));
            }
        }
        let widgets = self.page_widgets.borrow();
        for geom in &visible_geoms {
            if let Some((_, da)) = widgets.iter().find(|(i, _)| *i == geom.index) {
                let (pw, ph) = page_alloc_size(geom);
                let resized = da.content_width() != pw || da.content_height() != ph;
                if resized {
                    da.set_content_width(pw);
                    da.set_content_height(ph);
                    da.set_size_request(pw, ph);
                }
                if self.pages_box.child_position(da) != (geom.x, geom.y) {
                    self.pages_box.move_(da, geom.x, geom.y);
                }
                if repaint_all || resized {
                    da.queue_draw();
                }
            }
        }
    }

    pub(crate) fn scroll_to_current(&self) {
        let y = {
            let st = self.inner.borrow();
            page_scroll_y(&st.view.layout.pages, st.view.page)
        };
        let v = self.scrolled.vadjustment();
        let max = (v.upper() - v.page_size()).max(0.0);
        v.set_value(y.min(max));
    }

    pub(crate) fn make_page_da(&self, geom: crate::view::PageGeom, h: &Handle) -> DrawingArea {
        let da = DrawingArea::new();
        let (pw, ph) = page_alloc_size(&geom);
        da.set_content_width(pw);
        da.set_content_height(ph);
        da.set_size_request(pw, ph);
        da.set_halign(gtk::Align::Center);
        da.set_hexpand(false);
        da.add_css_class("lector-page");
        let index = geom.index;
        da.set_draw_func({
            let h = h.clone();
            move |da, cr, width, height| {
                if let Some(ui) = h.get() {
                    ui.draw_page(cr, index, da.scale_factor() as f64, width, height);
                }
            }
        });
        da
    }

    pub(crate) fn rebuild_pages(&self) {
        let pages = self.inner.borrow().view.layout.pages.clone();
        // Remove the empty-document placeholder, but let viewport synchronization
        // reconcile real page widgets instead of tearing down reusable DrawingAreas.
        if pages.is_empty() || self.page_widgets.borrow().is_empty() {
            while let Some(child) = self.pages_box.first_child() {
                self.pages_box.remove(&child);
            }
            self.page_widgets.borrow_mut().clear();
        }
        let mode = self.inner.borrow().view.layout_mode;
        *self.rendered_structure.borrow_mut() = Some(PageStructure::new(
            mode,
            pages.iter().map(|page| page.index).collect(),
        ));
        if pages.is_empty() {
            let lab = Label::new(Some("Open a document — Ctrl+O"));
            self.pages_box.put(&lab, 48.0, 48.0);
            self.pages_box.set_size_request(400, 200);
            return;
        }
        self.sync_visible_page_widgets();
        self.ensure_visible_rasters();
    }
}
