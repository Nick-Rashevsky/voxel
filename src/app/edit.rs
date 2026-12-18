use super::*;

// Geometry stays in the source image's normalized coordinates. Image::extent
// and Image::hu are the same calibration paths as for a new annotation.
#[derive(Default)]
pub(super) struct Editor {
    pub(super) sources: BTreeMap<SeriesKey, std::sync::Weak<Series>>,
    selected: Option<(SeriesKey, Slice, usize)>,
    drag: Option<Edit>,
    history: Vec<(SeriesKey, Slice, Slice, Vec<Annotation>)>,
    views: Vec<(Id, SeriesKey, Slice, ImageView)>,
    pub(super) dirty: BTreeSet<SeriesKey>,
    pub(super) bindings: BTreeMap<SeriesKey, [u8; 32]>,
}
struct Edit {
    pane: Id,
    series: SeriesKey,
    index: usize,
    target: Slice,
    before: Annotation,
    start: Pos2,
    handle: Option<usize>,
}

fn moved(mark: &Mark, handle: Option<usize>, delta: Vec2) -> Option<Mark> {
    let mut points = mark.points();
    let unit = Rect::from_min_max(Pos2::ZERO, pos2(1., 1.));
    if let Some(i) = handle {
        points[i] = unit.clamp(points[i] + delta);
    } else {
        let bounds = Rect::from_points(&points);
        let shift = delta.clamp(-bounds.min.to_vec2(), unit.max - bounds.max);
        for p in &mut points {
            *p += shift;
        }
    }
    let ret = mark.with_points(&points)?;
    match &ret {
        Mark::Length(a, b) | Mark::Arrow(a, b) if a.distance(*b) < 0.001 => None,
        Mark::Ellipse(a, b) if (*a - *b).abs().min_elem() < 0.002 => None,
        _ => Some(ret),
    }
}

impl Editor {
    pub(super) fn visible(&self, key: &SeriesKey, n: &Annotation, slice: Slice) -> bool {
        if n.slice == slice {
            return true;
        }
        if !n.caliper || !matches!(n.mark, Mark::Length(..) | Mark::Angle(..) | Mark::Cobb(..)) {
            return false;
        }
        match (n.slice, slice) {
            (Slice::Mpr(a, _), Slice::Mpr(b, _)) => a == b,
            (Slice::Oblique(a, r, _), Slice::Oblique(b, s, _)) => a == b && r == s,
            (Slice::Source(i), Slice::Source(j)) => {
                let Some(series) = self.sources.get(key).and_then(|s| s.upgrade()) else {
                    return false;
                };
                let (Some(a), Some(b)) = (series.frames.get(i), series.frames.get(j)) else {
                    return false;
                };
                let (Some(g), Some(h)) = (a.geometry, b.geometry) else {
                    return false;
                };
                let shift = h.origin - g.origin;
                a.dimensions == b.dimensions
                    && a.spacing == b.spacing
                    && g.spacing == h.spacing
                    && g.column.distance(h.column) < 1e-5
                    && g.row.distance(h.row) < 1e-5
                    && shift.dot(g.column).abs() < 0.001
                    && shift.dot(g.row).abs() < 0.001
            }
            _ => false,
        }
    }
}

impl Measurements {
    pub(super) fn forget_edits(&mut self, key: &SeriesKey) {
        self.editor.history.retain(|(k, _, _, _)| k != key);
        self.editor.views.retain(|(_, k, _, _)| k != key);
        self.editor.sources.remove(key);
        self.editor.bindings.remove(key);
        self.editor.dirty.remove(key);
        if self.editor.selected.as_ref().is_some_and(|s| &s.0 == key) {
            self.editor.selected = None;
            self.editor.drag = None;
        }
    }

    pub(super) fn checkpoint(&mut self, key: &SeriesKey, slice: Slice) {
        self.checkpoint_from(key, slice, slice);
    }

    pub(super) fn checkpoint_from(&mut self, key: &SeriesKey, slice: Slice, displayed: Slice) {
        let old = self
            .annotations
            .get(key)
            .into_iter()
            .flatten()
            .filter(|n| n.slice == slice)
            .cloned()
            .collect();
        if self.editor.history.len() >= 32 {
            self.editor.history.remove(0);
        }
        self.editor
            .history
            .push((key.clone(), slice, displayed, old));
        self.editor.dirty.insert(key.clone());
    }

    pub(super) fn undo_edit(&mut self, key: &SeriesKey, slice: Slice) {
        if self.editor.drag.is_some() {
            self.abort_edit();
            return;
        }
        let Some(i) = self
            .editor
            .history
            .iter()
            .rposition(|(k, anchor, displayed, _)| {
                k == key && (*anchor == slice || *displayed == slice)
            })
        else {
            return;
        };
        // Never replay an older snapshot over a newer edit on the same anchor.
        let anchor = self.editor.history[i].1;
        let i = self
            .editor
            .history
            .iter()
            .rposition(|(k, s, _, _)| k == key && *s == anchor)
            .unwrap();
        let (_, slice, _, previous) = self.editor.history.remove(i);
        let notes = self.annotations.entry(key.clone()).or_default();
        notes.retain(|n| n.slice != slice);
        notes.extend(previous);
        self.editor.selected = None;
        self.editor.dirty.insert(key.clone());
    }

    pub(super) fn delete_mark(&mut self, key: &SeriesKey, slice: Slice, index: usize) {
        self.abort_edit();
        if self
            .annotations
            .get(key)
            .and_then(|v| v.get(index))
            .is_some_and(|n| self.editor.visible(key, n, slice))
        {
            self.checkpoint_from(key, self.annotations[key][index].slice, slice);
            self.annotations.get_mut(key).unwrap().remove(index);
        }
    }

    pub(super) fn selected(&self, key: &SeriesKey, slice: Slice) -> Option<usize> {
        self.editor
            .selected
            .as_ref()
            .and_then(|(k, s, i)| (k == key && *s == slice).then_some(*i))
    }
    pub(super) fn abort_edit(&mut self) -> bool {
        if let Some(e) = self.editor.drag.take()
            && let Some(n) = self
                .annotations
                .get_mut(&e.series)
                .and_then(|v| v.get_mut(e.index))
        {
            *n = e.before;
        }
        self.editor.selected.take().is_some()
    }

    // Route the primary pointer before scroll, pan and MPR crosshair code.
    // The view was recorded only for the last complete frame of this pane.
    pub(super) fn claim(&mut self, r: &Response, key: &SeriesKey, slice: Slice) -> bool {
        if let Some(d) = &self.editor.drag {
            if d.pane != r.id {
                return false;
            }
            if d.series == *key && d.target == slice {
                return true;
            }
            self.abort_edit();
        }
        if self.drawing.is_some()
            || self.angle.is_some()
            || self.arrow.is_some()
            || r.ctx.input(|i| i.any_touches())
        {
            return false;
        }
        let press = r.is_pointer_button_down_on()
            && r.ctx
                .input(|i| i.pointer.button_pressed(PointerButton::Primary));
        if !(press
            || r.drag_started_by(PointerButton::Primary)
            || r.clicked_by(PointerButton::Primary))
        {
            return false;
        }
        let Some(at) = r
            .ctx
            .input(|i| i.pointer.press_origin())
            .or(r.interact_pointer_pos())
        else {
            return false;
        };
        let Some(&(_, _, _, view)) = self
            .editor
            .views
            .iter()
            .find(|(id, k, s, _)| *id == r.id && k == key && *s == slice)
        else {
            return false;
        };
        if !r.rect.contains(at) {
            return false;
        }
        let hit = self
            .annotations
            .get(key)
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, n)| self.editor.visible(key, n, slice))
            .filter_map(|(i, n)| {
                let nearest = n
                    .mark
                    .points()
                    .into_iter()
                    .enumerate()
                    .map(|(h, p)| (h, view.to_screen(p).distance(at)))
                    .filter(|(_, d)| *d <= 7.0)
                    .min_by(|a, b| a.1.total_cmp(&b.1));
                let (handle, d) = nearest.map_or_else(
                    || (None, measure::distance(&n.mark, view, at)),
                    |(h, d)| (Some(h), d),
                );
                (d <= 7.0).then_some((i, n, handle, d))
            })
            .min_by(|a, b| a.2.is_none().cmp(&b.2.is_none()).then(a.3.total_cmp(&b.3)));
        let Some((index, before, handle, _)) = hit else {
            self.editor.selected = None;
            return false;
        };
        self.click = None;
        self.editor.selected = Some((key.clone(), slice, index));
        self.editor.drag = Some(Edit {
            pane: r.id,
            series: key.clone(),
            index,
            target: slice,
            before: before.clone(),
            start: view.uv(at),
            handle,
        });
        true
    }

    pub(super) fn edit(
        &mut self,
        r: &Response,
        key: &SeriesKey,
        slice: Slice,
        image: &measure::Image<'_>,
        view: ImageView,
    ) -> bool {
        self.editor.views.retain(|(id, _, _, _)| *id != r.id);
        self.editor.views.push((r.id, key.clone(), slice, view));
        if self.editor.views.len() > 24 {
            self.editor.views.remove(0);
        }
        let Some(e) = &self.editor.drag else {
            return false;
        };
        if e.pane != r.id {
            return false;
        }
        if e.series != *key
            || e.target != slice
            || r.ctx.input(|i| i.key_pressed(Key::Escape) || !i.focused)
        {
            self.abort_edit();
            return true;
        }
        r.ctx.set_cursor_icon(CursorIcon::Grabbing);
        let n = &mut self.annotations.get_mut(key).unwrap()[e.index];
        if (r.dragged_by(PointerButton::Primary) || r.drag_stopped_by(PointerButton::Primary))
            && let Some(pos) = r
                .interact_pointer_pos()
                .or_else(|| r.ctx.pointer_latest_pos())
            && let Some(mark) = moved(&e.before.mark, e.handle, view.uv(pos) - e.start)
            && let Some(mut updated) = Annotation::new(slice, mark, image)
        {
            updated.slice = e.before.slice;
            updated.caliper = e.before.caliper;
            updated.label_offset = e.before.label_offset;
            *n = updated;
        }
        if !r.ctx.input(|i| i.pointer.primary_down()) {
            let e = self.editor.drag.take().unwrap();
            if e.before.mark != n.mark {
                let updated = std::mem::replace(n, e.before);
                self.checkpoint_from(key, updated.slice, slice);
                self.annotations.get_mut(key).unwrap()[e.index] = updated;
            }
        }
        true
    }
}

// Only for the encrypted Vault index. Oblique revisions identify a transient
// camera basis and are deliberately never reused after reopening a session.
#[derive(serde::Serialize, serde::Deserialize)]
struct Stored {
    #[serde(default)]
    caliper: bool,
    slice: Slice,
    kind: String,
    points: Vec<[f32; 2]>,
    offset: [f32; 2],
    label: String,
    detail: String,
}
impl Stored {
    fn encode(n: &Annotation) -> Self {
        let kind = match n.mark {
            Mark::Length(..) => "length",
            Mark::Arrow(..) => "arrow",
            Mark::Ellipse(..) => "ellipse",
            Mark::Angle(..) => "angle",
            Mark::Cobb(..) => "cobb",
            Mark::Point(..) => "point",
            Mark::Outline(..) => "outline",
            Mark::Text(..) => "text",
        };
        Self {
            caliper: n.caliper,
            slice: n.slice,
            kind: kind.into(),
            points: n.mark.points().into_iter().map(|p| [p.x, p.y]).collect(),
            offset: [n.label_offset.x, n.label_offset.y],
            label: n.label.clone(),
            detail: n.detail.clone(),
        }
    }
    fn decode(self) -> Option<Annotation> {
        let z = Pos2::ZERO;
        let prototype = match self.kind.as_str() {
            "length" => Mark::Length(z, z),
            "arrow" => Mark::Arrow(z, z),
            "ellipse" => Mark::Ellipse(z, z),
            "angle" => Mark::Angle(z, z, z),
            "cobb" => Mark::Cobb([z; 4]),
            "point" => Mark::Point(z),
            "outline" => Mark::Outline(Vec::new()),
            "text" => Mark::Text(z, self.label.clone()),
            _ => return None,
        };
        if self.points.len() > 2048
            || self
                .points
                .iter()
                .flatten()
                .any(|v| !(0.0..=1.0).contains(v))
            || matches!(self.slice, Slice::Oblique(..))
        {
            return None;
        }
        let p: Vec<_> = self.points.into_iter().map(|[x, y]| pos2(x, y)).collect();
        Some(Annotation {
            caliper: self.caliper,
            slice: self.slice,
            mark: prototype.with_points(&p)?,
            label_offset: vec2(self.offset[0], self.offset[1]),
            label: self.label,
            detail: self.detail,
        })
    }
}
impl Measurements {
    pub(super) fn restore_marks(&mut self, session: &crate::vault::Session, key: &SeriesKey) {
        self.abort_edit();
        self.forget_edits(key);
        self.annotations.remove(key);
        let Ok(v) = session.lock() else { return };
        let Some((id, data)) = v.measures(&key.series) else {
            return;
        };
        let Ok(records) = serde_json::from_slice::<Vec<Stored>>(data) else {
            return;
        };
        let Some(notes) = records
            .into_iter()
            .map(Stored::decode)
            .collect::<Option<Vec<_>>>()
        else {
            return;
        };
        self.editor.bindings.insert(key.clone(), id);
        self.annotations.insert(key.clone(), notes);
    }
}
impl Viewer {
    pub(super) fn store_marks(&mut self, ctx: &Context) {
        if self.measurements.editor.drag.is_some() || ctx.input(|i| i.pointer.primary_down()) {
            return;
        }
        for key in std::mem::take(&mut self.measurements.editor.dirty) {
            let Some(Source::Vault { session, .. }) = self.vault_opened.get(&key) else {
                continue;
            };
            let notes: Vec<_> = self
                .measurements
                .annotations
                .get(&key)
                .into_iter()
                .flatten()
                .filter(|n| !matches!(n.slice, Slice::Oblique(..)))
                .map(Stored::encode)
                .collect();
            let saved = (|| -> Option<()> {
                let id = *self.measurements.editor.bindings.get(&key)?;
                let payload = serde_json::to_vec(&notes).ok()?;
                session
                    .upgrade()?
                    .lock()
                    .ok()?
                    .save_measures(&key.series, id, payload)
                    .ok()
            })();
            if saved.is_none() {
                self.vault.status = tr(
                    "Измерения не сохранены. Проверьте Vault и состав серии.",
                    "Measurements not saved. Check Vault and series contents.",
                )
                .into();
                self.vault.open = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn control_points_rotation_and_vault_encoding() {
        let a = pos2(0.20, 0.25);
        let b = pos2(0.55, 0.45);
        let c = pos2(0.42, 0.70);
        let view = ImageView::new(Rect::from_min_size(pos2(-97., 41.), vec2(811., 320.)), 1.33);
        let delta = vec2(0.07, -0.05);
        let actual = view.uv(view.to_screen(a + delta)) - view.uv(view.to_screen(a));
        for mark in [
            Mark::Length(a, b),
            Mark::Cobb([a, b, c, a]),
            Mark::Ellipse(a, b),
            Mark::Point(a),
            Mark::Text(a, "note".into()),
            Mark::Arrow(a, b),
            Mark::Angle(a, b, c),
            Mark::Outline(vec![a, b, c]),
        ] {
            let one = moved(&mark, Some(0), actual).unwrap();
            assert!(one.points()[0].distance(a + delta) < 0.00001);
            assert_eq!(one.points()[1..], mark.points()[1..]);
            let all = moved(&mark, None, actual).unwrap();
            for (p, q) in mark.points().iter().zip(all.points()) {
                assert!((*p + delta).distance(q) < 0.00001)
            }
            let note = Annotation {
                caliper: matches!(mark, Mark::Length(..) | Mark::Angle(..)),
                mark: all,
                slice: Slice::Mpr(Plane::Axial, 2),
                label: "note".into(),
                detail: String::new(),
                label_offset: Vec2::ZERO,
            };
            let saved = serde_json::to_vec(&Stored::encode(&note)).unwrap();
            let loaded = serde_json::from_slice::<Stored>(&saved)
                .unwrap()
                .decode()
                .unwrap();
            assert_eq!(loaded.caliper, note.caliper);
            let mut legacy = serde_json::to_value(Stored::encode(&note)).unwrap();
            legacy.as_object_mut().unwrap().remove("caliper");
            assert!(
                !serde_json::from_value::<Stored>(legacy)
                    .unwrap()
                    .decode()
                    .unwrap()
                    .caliper
            );
            assert_eq!(loaded.mark, note.mark);
            assert_eq!(loaded.slice, note.slice);
        }
    }
    #[test]
    fn anisotropic_edit_and_roi() {
        let frame = dicom::Frame {
            dimensions: [4, 4],
            pixels: Pixels::Gray((0..16).map(|i| i as f32).collect::<Vec<_>>().into()),
            geometry: None,
            spacing: Some([2., 3.]),
            thickness: None,
            inverse: false,
            window: None,
            hu: true,
            padding: None,
        };
        let image = measure::Image::Source(&frame, None);
        let slice = Slice::Source(0);
        let a = pos2(0.0, 0.0);
        let b = pos2(0.5, 0.5);
        let changed = moved(&Mark::Length(a, b), Some(1), vec2(0.0, -0.25)).unwrap();
        assert!(
            Annotation::new(slice, changed, &image)
                .unwrap()
                .label
                .starts_with("5.00")
        );
        let ellipse = Mark::Ellipse(a, b);
        let mut m = Measurements::default();
        let k = SeriesKey {
            study: "s".into(),
            series: "v".into(),
        };
        let first = Annotation::new(slice, ellipse.clone(), &image).unwrap();
        let second = Annotation::new(
            slice,
            moved(&ellipse, None, vec2(0.5, 0.5)).unwrap(),
            &image,
        )
        .unwrap();
        assert_ne!(first.detail, second.detail);
        m.annotations.insert(k.clone(), vec![first]);
        m.checkpoint(&k, slice);
        m.annotations.get_mut(&k).unwrap()[0] = second;
        m.delete_mark(&k, slice, 0);
        m.undo_edit(&k, slice);
        assert_ne!(m.annotations[&k][0].mark, ellipse);
        m.undo_edit(&k, slice);
        assert_eq!(m.annotations[&k][0].mark, ellipse);
    }
}

#[cfg(test)]
impl Measurements {
    pub(super) fn screen_handle(&self, uv:Pos2)->Pos2 {
        self.editor.views.last().unwrap().3.to_screen(uv)
    }
}
