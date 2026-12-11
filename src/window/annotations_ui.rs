use super::*;

impl Lector {
    pub(crate) fn drag_begin(&self, x: f64, y: f64) {
        match self.tool.get() {
            Tool::Draw => return self.begin_ink_stroke(x, y),
            Tool::Text => return self.place_text_caret(x, y),
            Tool::Sign => return self.sign_hover(x, y),
            Tool::None => {}
        }
        let hit = self.hit_at(x, y);
        {
            let st = &mut *self.inner.borrow_mut();
            begin_selection_state(
                &mut st.view.selection,
                &mut st.pane.targeted_annotation,
                hit,
            );
        }
        self.queue_pages_draw();
        self.update_annotation_actions();
    }

    /// The primary button was released, at `at` when the gesture knows where.
    pub(crate) fn drag_end(&self, at: Option<(f64, f64)>) {
        if let Some((x, y)) = at {
            self.drag_update(x, y);
        }
        match self.tool.get() {
            Tool::Draw => self.finish_ink_stroke(),
            Tool::Text => self.release_text(),
            Tool::Sign => self.place_signature(),
            Tool::None => {}
        }
    }

    pub(crate) fn drag_update(&self, x: f64, y: f64) {
        match self.tool.get() {
            Tool::Draw => return self.extend_ink_stroke(x, y),
            Tool::Text => return self.drag_text(x, y),
            Tool::Sign => return self.sign_hover(x, y),
            Tool::None => {}
        }
        let page = {
            let hit = self.hit_at(x, y);
            let mut st = self.inner.borrow_mut();
            let Some(sel) = st.view.selection.as_mut() else {
                return;
            };
            match hit {
                Some((page, px, py)) if page == sel.page => {
                    sel.x2 = px;
                    sel.y2 = py;
                    page
                }
                _ => return,
            }
        };
        // The annotation menu rows refresh when the menu opens; reading the
        // page's text for them on every pointer motion makes selection lag.
        self.queue_page_draw(page);
    }

    pub(crate) fn copy_selection(&self) {
        let st = self.inner.borrow();
        let (Some(doc), Some(sel)) = (st.view.doc.as_ref(), st.view.selection) else {
            return;
        };
        if let Some(text) = selected_text(doc, st.view.rotation, sel) {
            if let Some(display) = gdk::Display::default() {
                display.clipboard().set_text(&text);
            }
        }
    }

    /// Page and bounds of the selected text.
    pub(crate) fn selected_annotation_region(&self) -> Option<(i32, DocumentRect)> {
        let (page, rects) = self.selected_annotation_rects()?;
        Some((page, union_rects(&rects)?))
    }

    /// Page and one rectangle per line of the selected text.
    pub(crate) fn selected_annotation_rects(&self) -> Option<(i32, Vec<DocumentRect>)> {
        let st = self.inner.borrow();
        let doc = st.view.doc.as_ref()?;
        let selection = st.view.selection?;
        selected_text(doc, st.view.rotation, selection)?;
        let rects = selection_highlight_rects(doc, st.view.rotation, selection);
        if rects.is_empty() {
            return None;
        }
        Some((selection.page, rects))
    }

    pub(crate) fn update_annotation_actions(&self) {
        let selected = self.selected_annotation_region();
        let can_create = selected.is_some() && self.inner.borrow().annotations.is_some();
        self.highlight_item.set_sensitive(can_create);
        self.note_item.set_sensitive(can_create);
        self.delete_annotation_item
            .set_sensitive(self.annotation_to_delete_in(selected).is_some());
    }

    pub(crate) fn annotation_to_delete(&self) -> Option<String> {
        self.annotation_to_delete_in(self.selected_annotation_region())
    }

    /// The annotation Delete acts on, given the selected region.
    fn annotation_to_delete_in(&self, selected: Option<(i32, DocumentRect)>) -> Option<String> {
        let st = self.inner.borrow();
        let doc = st.view.doc.as_ref()?;
        let annotations = st.annotations.as_ref()?.for_document(&doc.path);
        if let Some(id) = st.pane.targeted_annotation.as_ref() {
            if annotations.iter().any(|annotation| &annotation.id == id) {
                return Some(id.clone());
            }
        }
        let (page, rect) = selected?;
        annotations
            .iter()
            .rev()
            .find(|annotation| {
                annotation.page == page
                    && annotation
                        .fragments()
                        .any(|fragment| document_rects_intersect(fragment, rect))
            })
            .map(|annotation| annotation.id.clone())
    }

    pub(crate) fn annotation_store_error(&self) -> String {
        self.inner
            .borrow()
            .annotation_error
            .clone()
            .unwrap_or_else(|| "The annotation store is unavailable.".into())
    }

    pub(crate) fn create_annotation(&self, kind: AnnotationKind) {
        let Some((page, rects)) = self.selected_annotation_rects() else {
            return;
        };
        let annotation = match &kind {
            AnnotationKind::Note { .. } => {
                union_rects(&rects).map(|rect| new_annotation(page, rect, kind))
            }
            AnnotationKind::Highlight => new_annotation_from_rects(page, rects, kind),
        };
        if let Some(annotation) = annotation {
            self.upsert_annotation(annotation);
        }
    }

    /// Saves the store after `change` and adopts it, so the store in memory
    /// only changes when the file did. `change` returns false when it left
    /// nothing to save. False when the change could not be saved.
    fn commit_annotations(
        &self,
        failure: &str,
        change: impl FnOnce(&mut AnnotationStore, &Path) -> bool,
    ) -> bool {
        let result = {
            let st = self.inner.borrow();
            let Some(doc) = st.view.doc.as_ref() else {
                return false;
            };
            st.annotations
                .as_ref()
                .map(|store| -> Result<AnnotationStore, String> {
                    let mut candidate = store.clone();
                    if change(&mut candidate, &doc.path) {
                        candidate.save(&doc.path)?;
                    }
                    Ok(candidate)
                })
        };
        match result {
            Some(Ok(candidate)) => {
                self.inner.borrow_mut().annotations = Some(candidate);
                true
            }
            Some(Err(error)) => {
                self.alert(failure, &error);
                false
            }
            None => {
                self.alert("Annotations unavailable", &self.annotation_store_error());
                false
            }
        }
    }

    /// Repaints and relists the marks after the store or the target changed.
    fn annotations_changed(&self) {
        self.queue_pages_draw();
        self.update_annotation_actions();
        self.rebuild_marks();
    }

    /// Adds `annotation`, or replaces the one with its id, and targets it.
    pub(crate) fn upsert_annotation(&self, annotation: Annotation) {
        let id = annotation.id.clone();
        let saved = self.commit_annotations("Could not save annotation", |store, path| {
            store.add(path, annotation);
            true
        });
        if saved {
            self.inner.borrow_mut().pane.targeted_annotation = Some(id);
            self.annotations_changed();
        }
    }

    pub(crate) fn add_highlight(&self) {
        self.create_annotation(AnnotationKind::Highlight);
    }

    pub(crate) fn add_note(&self) {
        if self.selected_annotation_region().is_none() {
            return;
        }
        if self.inner.borrow().annotations.is_none() {
            self.alert("Annotations unavailable", &self.annotation_store_error());
            return;
        }
        self.note_dialog("Add Note", "Add Note", "", |ui, text| {
            ui.create_annotation(AnnotationKind::Note { text });
        });
    }

    pub(crate) fn edit_note(&self, annotation: &Annotation) {
        let AnnotationKind::Note { text } = &annotation.kind else {
            return;
        };
        let annotation = annotation.clone();
        self.note_dialog("Edit Note", "Save", text, move |ui, text| {
            let mut updated = annotation.clone();
            updated.kind = AnnotationKind::Note { text };
            ui.upsert_annotation(updated);
        });
    }

    /// Asks for a note's text; `save` receives it trimmed and never empty.
    fn note_dialog(
        &self,
        title: &str,
        accept: &str,
        initial: &str,
        save: impl Fn(&Lector, String) + 'static,
    ) {
        let text = gtk::TextView::new();
        text.set_wrap_mode(gtk::WrapMode::WordChar);
        text.set_size_request(420, 130);
        text.set_tooltip_text(Some("Text attached to the selected PDF region"));
        text.buffer().set_text(initial);
        let accept = Button::with_label(accept);
        accept.add_css_class("suggested-action");
        accept.set_sensitive(!initial.trim().is_empty());
        let cancel = Button::with_label("Cancel");
        let actions = GtkBox::new(Orientation::Horizontal, 8);
        actions.set_halign(gtk::Align::End);
        actions.append(&cancel);
        actions.append(&accept);
        let body = GtkBox::new(Orientation::Vertical, 10);
        body.append(&text);
        body.append(&actions);
        let dialog = self.themed_dialog(title, &body);
        let note = |buffer: &gtk::TextBuffer| {
            buffer
                .text(&buffer.start_iter(), &buffer.end_iter(), true)
                .trim()
                .to_string()
        };
        text.buffer().connect_changed({
            let accept = accept.clone();
            move |buffer| accept.set_sensitive(!note(buffer).is_empty())
        });
        cancel.connect_clicked({
            let dialog = dialog.clone();
            move |_| dialog.close()
        });
        accept.connect_clicked({
            let dialog = dialog.clone();
            let text = text.clone();
            let h = Handle(self.me.borrow().clone());
            move |_| {
                let value = note(&text.buffer());
                if value.is_empty() {
                    return;
                }
                dialog.close();
                if let Some(ui) = h.get() {
                    save(&ui, value);
                }
            }
        });
        dialog.present();
        text.grab_focus();
    }

    pub(crate) fn delete_targeted_annotation(&self) {
        let Some(id) = self.annotation_to_delete() else {
            return;
        };
        let saved = self.commit_annotations("Could not delete annotation", |store, path| {
            store.remove(path, &id)
        });
        if saved {
            let mut st = self.inner.borrow_mut();
            if st.pane.targeted_annotation.as_deref() == Some(id.as_str()) {
                st.pane.targeted_annotation = None;
            }
            drop(st);
            self.annotations_changed();
        }
    }

    pub(crate) fn annotation_at_view(
        &self,
        x: f64,
        y: f64,
        marker_only: bool,
    ) -> Option<Annotation> {
        let (page, display_x, display_y) = self.hit_at(x, y)?;
        let st = self.inner.borrow();
        let doc = st.view.doc.as_ref()?;
        let (page_width, page_height) = doc.size(page, 0);
        let marker_radius = 11.0 / st.view.layout.scale.max(0.01);
        st.annotations
            .as_ref()?
            .for_document(&doc.path)
            .iter()
            .rev()
            .filter(|annotation| annotation.page == page)
            .find(|annotation| {
                annotation.fragments().any(|fragment| {
                    let bounds = document_rect_to_display(
                        fragment,
                        page_width,
                        page_height,
                        st.view.rotation,
                    );
                    if matches!(annotation.kind, AnnotationKind::Note { .. }) {
                        let dx = display_x - (bounds.x + bounds.width);
                        let dy = display_y - bounds.y;
                        if dx * dx + dy * dy <= marker_radius * marker_radius {
                            return true;
                        }
                    }
                    !marker_only && document_rect_contains(bounds, display_x, display_y)
                })
            })
            .cloned()
    }

    /// Primary-button release on the pages. `first_was_link` remembers whether
    /// the first click of a double-click followed a link.
    pub(crate) fn click_released(&self, n: i32, x: f64, y: f64, first_was_link: &Cell<bool>) {
        // Edit tools own every click, double-clicks included.
        if self.tool.get() != Tool::None {
            first_was_link.set(false);
            return;
        }
        if n == 1 {
            let selecting = self
                .inner
                .borrow()
                .view
                .selection
                .is_some_and(|s| (s.x2 - s.x1).abs() > 3.0 || (s.y2 - s.y1).abs() > 3.0);
            if selecting {
                first_was_link.set(false);
                return;
            }
            if self.activate_note_at(x, y) {
                first_was_link.set(false);
            } else {
                let link = self.activate_link_at(x, y);
                if !link {
                    self.target_annotation_at(x, y);
                }
                first_was_link.set(link);
            }
        } else {
            let has_link = self.link_at_view(x, y).is_some();
            if should_toggle_fit(n, has_link, first_was_link.get()) {
                self.toggle_fit();
            }
            first_was_link.set(false);
        }
    }

    pub(crate) fn activate_note_at(&self, x: f64, y: f64) -> bool {
        let Some(annotation) = self.annotation_at_view(x, y, true) else {
            return false;
        };
        if !matches!(annotation.kind, AnnotationKind::Note { .. }) {
            return false;
        }
        self.inner.borrow_mut().pane.targeted_annotation = Some(annotation.id.clone());
        self.queue_pages_draw();
        self.update_annotation_actions();
        self.edit_note(&annotation);
        true
    }

    pub(crate) fn target_annotation_at(&self, x: f64, y: f64) -> bool {
        let replacement = self
            .annotation_at_view(x, y, false)
            .map(|annotation| annotation.id);
        let found = replacement.is_some();
        if replace_annotation_target(
            &mut self.inner.borrow_mut().pane.targeted_annotation,
            replacement,
        ) {
            self.queue_pages_draw();
        }
        self.update_annotation_actions();
        found
    }
}
