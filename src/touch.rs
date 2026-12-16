use crate::i18n::tr;
use eframe::egui::{
    self, Context, Event, Id, Key, LayerId, Modifiers, PointerButton, Pos2, RawInput, Rect,
    TouchDeviceId, TouchId, TouchPhase, Vec2,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

const SLOP: f32 = 6.0;
const HOLD: f64 = 0.52;
const DOUBLE_TAP: f64 = 0.36;

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiMode {
    #[default]
    Auto,
    Large,
    Compact,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub enabled: bool,
    pub ui: UiMode,
    pub keyboard: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            ui: if cfg!(target_os = "android") {
                UiMode::Compact
            } else {
                UiMode::Auto
            },
            keyboard: true,
        }
    }
}

impl Settings {
    pub fn load() -> Self {
        crate::i18n::config_directory()
            .and_then(|dir| std::fs::read(dir.join("touch.json")).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(self) -> anyhow::Result<()> {
        if let Some(dir) = crate::i18n::config_directory() {
            std::fs::create_dir_all(&dir)?;
            std::fs::write(dir.join("touch.json"), serde_json::to_vec(&self)?)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    Source(usize),
    Mpr(usize),
    Volume,
}

#[derive(Clone, Copy)]
pub struct Zone {
    pub pane: Pane,
    pub bounds: Rect,
    pub layer: LayerId,
    pub measure: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gesture {
    Drag {
        origin: Pos2,
        from: Pos2,
        to: Pos2,
        started: bool,
    },
    Pinch {
        center: Pos2,
        offset: Vec2,
        factor: f32,
    },
    Scroll(i32),
    Tap(Pos2),
    Reset,
    Menu(Pos2),
    End {
        pos: Pos2,
        cancelled: bool,
    },
}

type ContactId = (TouchDeviceId, TouchId);

struct Contact {
    id: ContactId,
    pos: Pos2,
}

#[derive(Clone, Copy)]
enum Motion {
    Tap,
    Drag,
    Held,
    Pair,
    Finished,
}

#[derive(Clone, Copy)]
enum PairMode {
    Pending,
    View,
    Scroll,
}

struct Sequence {
    zone: Option<Zone>,
    primary: ContactId,
    contacts: Vec<Contact>,
    origin: Pos2,
    last: Pos2,
    began: f64,
    motion: Motion,
    pair_mode: PairMode,
    pair_span: f32,
    scroll_remaining: f32,
    swipe: bool,
}

impl Sequence {
    fn pair(&self) -> Option<(Pos2, f32)> {
        let [a, b, ..] = self.contacts.as_slice() else {
            return None;
        };
        Some((a.pos.lerp(b.pos, 0.5), a.pos.distance(b.pos).max(1.0)))
    }

    fn flush(&mut self, actions: &mut Vec<Gesture>) {
        let Some(zone) = self.zone else { return };
        match self.motion {
            Motion::Tap | Motion::Drag => {
                let pos = self.contacts[0].pos;
                let started = matches!(self.motion, Motion::Tap);
                let slop = if zone.measure { 2.0 } else { SLOP };
                if pos != self.last && (!started || pos.distance(self.origin) >= slop) {
                    actions.push(Gesture::Drag {
                        origin: self.origin,
                        from: self.last,
                        to: pos,
                        started,
                    });
                    self.motion = Motion::Drag;
                    self.last = pos;
                }
            }
            Motion::Pair => {
                let Some((center, span)) = self.pair() else {
                    return;
                };
                let offset = center - self.last;
                if matches!(self.pair_mode, PairMode::Pending) {
                    let growth = (span - self.pair_span).abs();
                    if offset.length() < SLOP && growth < SLOP {
                        return;
                    }
                    self.pair_mode = if self.swipe
                        && zone.pane != Pane::Volume
                        && offset.y.abs() > 1.5 * offset.x.abs()
                        && offset.y.abs() > 1.6 * growth
                    {
                        PairMode::Scroll
                    } else {
                        PairMode::View
                    };
                }
                match self.pair_mode {
                    PairMode::View if offset != Vec2::ZERO || span != self.pair_span => {
                        actions.push(Gesture::Pinch {
                            center,
                            offset,
                            factor: (span / self.pair_span).clamp(0.5, 2.0),
                        });
                    }
                    PairMode::Scroll => {
                        self.scroll_remaining += offset.y;
                        let steps = (self.scroll_remaining / 15.0).trunc() as i32;
                        if steps != 0 {
                            self.scroll_remaining -= steps as f32 * 15.0;
                            actions.push(Gesture::Scroll(steps));
                        }
                    }
                    _ => {}
                }
                self.last = center;
                self.pair_span = span;
            }
            Motion::Held | Motion::Finished => {}
        }
    }
}

#[derive(Default)]
pub struct Input {
    pub settings: Settings,
    pub detected: bool,
    pub swipe: bool,
    pub zones: Vec<Zone>,
    sequence: Option<Sequence>,
    tap: Option<(Pane, Pos2, f64)>,
    frame_pane: Option<Pane>,
    actions: Vec<Gesture>,
    completed: Vec<(Pane, Vec<Gesture>)>,
    promoted: Option<(Pos2, f64)>,
    pub keyboard: Keyboard,
}

impl Input {
    pub fn load() -> Self {
        Self {
            settings: Settings::load(),
            ..Default::default()
        }
    }

    pub fn large(&self) -> bool {
        self.settings.ui == UiMode::Large || (self.settings.ui == UiMode::Auto && self.detected)
    }

    pub fn in_contact(&self) -> bool {
        self.sequence.is_some()
    }

    pub fn owns(&self, pane: Pane) -> bool {
        self.frame_pane == Some(pane)
            || self.completed.iter().any(|(owner, _)| *owner == pane)
            || self
                .sequence
                .as_ref()
                .is_some_and(|seq| seq.zone.is_some_and(|zone| zone.pane == pane))
    }

    pub fn take(&mut self, zone: Zone) -> Vec<Gesture> {
        self.zones.retain(|last| last.pane != zone.pane);
        self.zones.push(zone);
        let mut events = Vec::new();
        self.completed.retain_mut(|(pane, gestures)| {
            if *pane == zone.pane {
                events.append(gestures);
                false
            } else {
                true
            }
        });
        if self.frame_pane == Some(zone.pane) {
            events.append(&mut self.actions);
        }
        events
    }

    fn switch_frame_pane(&mut self, pane: Option<Pane>) {
        if self.frame_pane != pane
            && let Some(previous) = self.frame_pane
            && !self.actions.is_empty()
        {
            self.completed
                .push((previous, std::mem::take(&mut self.actions)));
        }
        self.frame_pane = pane;
    }

    pub fn ingest(
        &mut self,
        raw: &mut RawInput,
        now: f64,
        hit: impl Fn(&[Zone], Pos2) -> Option<Zone>,
    ) -> Option<Duration> {
        self.actions.clear();
        self.completed.clear();
        self.frame_pane = self
            .sequence
            .as_ref()
            .and_then(|seq| seq.zone)
            .map(|zone| zone.pane);
        let mut suppress = Vec::new();
        if !self.settings.enabled
            && raw.events.iter().any(|event| {
                matches!(
                    event,
                    Event::Touch {
                        phase: TouchPhase::End,
                        ..
                    }
                )
            })
        {
            self.detected = true;
        }
        if !raw.focused || !self.settings.enabled {
            if let Some(seq) = self.sequence.take().filter(|seq| seq.zone.is_some()) {
                self.actions.push(Gesture::End {
                    pos: seq.last,
                    cancelled: true,
                });
            }
            self.tap = None;
            self.promoted = None;
        }
        if raw.focused && self.settings.enabled {
            for event in &raw.events {
                let Event::Touch {
                    device_id,
                    id,
                    phase,
                    pos,
                    ..
                } = *event
                else {
                    continue;
                };
                if !pos.is_finite() {
                    continue;
                }
                self.detected = true;
                let id = (device_id, id);
                match phase {
                    TouchPhase::Start => {
                        if let Some(seq) = self.sequence.as_mut() {
                            if seq.contacts.iter().any(|contact| contact.id == id) {
                                continue;
                            }
                            seq.flush(&mut self.actions);
                            if seq.zone.is_some() {
                                suppress.push(pos);
                            }
                            let join = seq.zone.is_some_and(|zone| {
                                hit(&self.zones, pos).is_some_and(|target| target.pane == zone.pane)
                            });
                            seq.contacts.push(Contact { id, pos });
                            if join
                                && seq.contacts.len() == 2
                                && matches!(seq.motion, Motion::Tap | Motion::Drag)
                            {
                                // The second finger supersedes a one-finger drag or measurement.
                                if matches!(seq.motion, Motion::Drag) {
                                    self.actions.push(Gesture::End {
                                        pos: seq.last,
                                        cancelled: true,
                                    });
                                }
                                let (center, span) = seq.pair().unwrap();
                                seq.last = center;
                                seq.pair_span = span;
                                seq.motion = Motion::Pair;
                                self.tap = None;
                            }
                        } else {
                            let zone = hit(&self.zones, pos);
                            self.switch_frame_pane(zone.map(|zone| zone.pane));
                            if zone.is_some() {
                                suppress.push(pos);
                            } else {
                                self.tap = None;
                            }
                            // A native UI control that owns the first touch keeps the entire sequence.
                            self.sequence = Some(Sequence {
                                zone,
                                primary: id,
                                contacts: vec![Contact { id, pos }],
                                origin: pos,
                                last: pos,
                                began: now,
                                motion: Motion::Tap,
                                pair_mode: PairMode::Pending,
                                pair_span: 1.0,
                                scroll_remaining: 0.0,
                                swipe: self.swipe,
                            });
                        }
                    }
                    TouchPhase::Move | TouchPhase::End | TouchPhase::Cancel => {
                        let Some(seq) = &mut self.sequence else {
                            continue;
                        };
                        let Some(index) = seq.contacts.iter().position(|contact| contact.id == id)
                        else {
                            continue;
                        };
                        if seq.zone.is_some() {
                            suppress.extend([seq.contacts[index].pos, pos]);
                        }
                        seq.contacts[index].pos = pos;
                        if phase == TouchPhase::Move {
                            continue;
                        }
                        if phase == TouchPhase::End {
                            seq.flush(&mut self.actions);
                        }
                        if id == seq.primary || (index < 2 && matches!(seq.motion, Motion::Pair)) {
                            if let Some(zone) = seq.zone {
                                if phase == TouchPhase::End
                                    && matches!(seq.motion, Motion::Tap)
                                    && seq.contacts.len() == 1
                                {
                                    if now - seq.began >= HOLD {
                                        self.actions.push(Gesture::Menu(pos));
                                        self.tap = None;
                                    } else if !zone.measure
                                        && self.tap.is_some_and(|(pane, previous, time)| {
                                            pane == zone.pane
                                                && now - time <= DOUBLE_TAP
                                                && previous.distance(pos) <= 30.0
                                        })
                                    {
                                        self.actions.push(Gesture::Reset);
                                        self.tap = None;
                                    } else {
                                        self.actions.push(Gesture::Tap(pos));
                                        self.tap = Some((zone.pane, pos, now));
                                    }
                                } else {
                                    self.tap = None;
                                    self.actions.push(Gesture::End {
                                        pos,
                                        cancelled: phase == TouchPhase::Cancel,
                                    });
                                }
                                self.promoted = Some((pos, now));
                            }
                            seq.motion = Motion::Finished;
                        }
                        seq.contacts.remove(index);
                        if seq.contacts.is_empty() {
                            self.sequence = None;
                        }
                    }
                }
            }
        }
        let mut repaint = None;
        if let Some(seq) = self.sequence.as_mut().filter(|seq| seq.zone.is_some()) {
            seq.flush(&mut self.actions);
            if matches!(seq.motion, Motion::Tap) && seq.contacts.len() == 1 {
                let remaining = HOLD - (now - seq.began);
                if remaining <= 0.0 {
                    seq.motion = Motion::Held;
                    self.tap = None;
                    self.actions.push(Gesture::Menu(seq.origin));
                } else {
                    repaint = Some(Duration::from_secs_f64(remaining));
                }
            }
        }
        let owner_active = self.sequence.as_ref().is_some_and(|seq| seq.zone.is_some());
        if let Some((pos, _)) = self.promoted.filter(|(_, time)| now - time < 0.10) {
            if self.sequence.as_ref().is_none_or(|seq| seq.zone.is_some()) {
                suppress.push(pos);
            }
        }
        let is_promoted = |pos: Pos2| suppress.iter().any(|p| p.distance_sq(pos) <= 9.0);
        raw.events.retain(|event| match event {
            Event::PointerMoved(pos)
            | Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                ..
            } => !is_promoted(*pos),
            Event::PointerGone => !owner_active && suppress.is_empty() || !raw.focused,
            _ => true,
        });
        self.zones.clear();
        repaint
    }
}

#[derive(Default)]
pub struct Keyboard {
    target: Option<Id>,
    area: Option<Rect>,
    text_area: Option<Rect>,
    hovered_keyboard: bool,
    hidden_for: Option<Id>,
    russian: Option<bool>,
    shift: bool,
    pending: Vec<Event>,
}

impl Keyboard {
    pub fn input(&mut self, ctx: &Context, raw: &mut RawInput) {
        self.hovered_keyboard = raw.events.iter().any(|event| match event {
            Event::Touch { pos, .. } | Event::PointerButton { pos, .. } => {
                self.area.is_some_and(|area| area.contains(*pos))
            }
            _ => false,
        });
        if self.hidden_for.is_some()
            && raw.events.iter().any(|event| {
                matches!(event, Event::Touch { phase: TouchPhase::Start, pos, .. }
                if self.text_area.is_some_and(|area| area.contains(*pos)))
            })
        {
            self.hidden_for = None;
        }
        if self.hovered_keyboard || !self.pending.is_empty() {
            if let Some(target) = self.target {
                ctx.memory_mut(|mem| mem.request_focus(target));
            }
        }
        raw.events.append(&mut self.pending);
    }

    pub fn show(&mut self, ctx: &Context, enabled: bool, russian: bool) {
        let ime = ctx.output(|out| out.ime);
        if let Some(ime) = ime {
            self.text_area = Some(ime.rect);
        }
        let focus = ime.and_then(|_| ctx.memory(|mem| mem.focused()));
        if !self.hovered_keyboard || focus.is_some() {
            self.target = focus;
        }
        let Some(target) = self.target.filter(|_| enabled) else {
            self.area = None;
            self.hidden_for = None;
            return;
        };
        if self.hidden_for == Some(target) {
            self.area = None;
            return;
        }
        let language = *self.russian.get_or_insert(russian);
        let rows = if language {
            [
                "1234567890-=/",
                "йцукенгшщзхъ",
                "фывапролджэё",
                "ячсмитьбю.,:",
            ]
        } else {
            [
                "1234567890-=/",
                "qwertyuiop[]",
                "asdfghjkl;'\\",
                "zxcvbnm,.@_:",
            ]
        };
        let area = egui::Area::new(Id::new("touch-keyboard"))
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -18.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    let button_size = [34.0, 34.0];
                    let button = |label| egui::Button::new(label).sense(egui::Sense::CLICK);
                    for row in rows {
                        ui.horizontal(|ui| {
                            for ch in row.chars() {
                                let ch = if self.shift {
                                    ch.to_uppercase().next().unwrap()
                                } else {
                                    ch
                                };
                                if ui.add_sized(button_size, button(ch.to_string())).clicked() {
                                    self.pending.push(Event::Text(ch.to_string()));
                                    self.shift = false;
                                }
                            }
                        });
                    }
                    ui.horizontal(|ui| {
                        if ui
                            .add_sized(
                                button_size,
                                egui::Button::new("⇧")
                                    .selected(self.shift)
                                    .sense(egui::Sense::CLICK),
                            )
                            .clicked()
                        {
                            self.shift = !self.shift;
                        }
                        if ui
                            .add_sized(
                                [48.0, 34.0],
                                button(if language {
                                    "EN".to_owned()
                                } else {
                                    "РУ".to_owned()
                                }),
                            )
                            .clicked()
                        {
                            self.russian = Some(!language);
                        }
                        if ui
                            .add_sized([155.0, 34.0], button(tr("Пробел", "Space").to_owned()))
                            .clicked()
                        {
                            self.pending.push(Event::Text(" ".into()));
                        }
                        for (label, key) in [("⌫", Key::Backspace), ("↵", Key::Enter)] {
                            if ui
                                .add_sized(button_size, button(label.to_owned()))
                                .clicked()
                            {
                                for pressed in [true, false] {
                                    self.pending.push(Event::Key {
                                        key,
                                        physical_key: None,
                                        pressed,
                                        repeat: false,
                                        modifiers: Modifiers::NONE,
                                    });
                                }
                            }
                        }
                        if ui.add_sized(button_size, button("⌄".to_owned())).clicked() {
                            self.hidden_for = Some(target);
                        }
                    });
                });
            });
        self.area = Some(area.response.rect);
        if !self.pending.is_empty() {
            ctx.memory_mut(|mem| mem.request_focus(target));
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, vec2};

    const SOURCE: Pane = Pane::Source(0);
    const MPR: Pane = Pane::Mpr(1);

    fn zone(pane: Pane) -> Zone {
        let left = if pane == SOURCE { 0.0 } else { 200.0 };
        Zone {
            pane,
            bounds: Rect::from_min_size(pos2(left, 0.0), vec2(200.0, 200.0)),
            layer: LayerId::background(),
            measure: false,
        }
    }

    fn contact(id: u64, phase: TouchPhase, x: f32, y: f32) -> Event {
        Event::Touch {
            device_id: TouchDeviceId(1),
            id: TouchId(id),
            phase,
            pos: pos2(x, y),
            force: None,
        }
    }

    fn mouse(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    fn frame(input: &mut Input, time: f64, events: Vec<Event>) -> (Vec<Gesture>, Vec<Event>) {
        input.zones = vec![zone(SOURCE), zone(MPR)];
        let mut raw = RawInput {
            events,
            ..Default::default()
        };
        input.ingest(&mut raw, time, |zones, pos| {
            zones.iter().copied().find(|zone| zone.bounds.contains(pos))
        });
        let pane = input.frame_pane.unwrap_or(SOURCE);
        (input.take(zone(pane)), raw.events)
    }

    #[test]
    fn screen_keyboard_types_into_the_focused_modal_field() {
        let ctx = Context::default();
        let mut keyboard = Keyboard::default();
        let id = Id::new("edit-test");
        let mut value = String::new();
        let mut render = |frame, events: Vec<Event>, focus: bool| {
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(960.0, 640.0))),
                events,
                time: Some(frame),
                ..Default::default()
            };
            keyboard.input(&ctx, &mut input);
            ctx.run(input, |ctx| {
                egui::Modal::new(Id::new("edit-dialog")).show(ctx, |ui| {
                    let edit = ui.add(egui::TextEdit::singleline(&mut value).id(id));
                    if focus {
                        edit.request_focus();
                    }
                });
                keyboard.show(ctx, true, false);
            })
        };
        let _ = render(0.0, vec![], true);
        let _ = render(0.1, vec![], false);
        let output = render(0.2, vec![], false);
        let key = output
            .shapes
            .iter()
            .find_map(|item| {
                if let egui::Shape::Text(text) = &item.shape
                    && text.galley.text() == "1"
                {
                    Some(text.visual_bounding_rect().center())
                } else {
                    None
                }
            })
            .expect("keyboard rendered a digit key");
        let _ = render(0.3, vec![Event::PointerMoved(key), mouse(key, true)], false);
        let _ = render(0.4, vec![mouse(key, false)], false);
        let _ = render(0.5, vec![], false);
        assert_eq!(value, "1");
    }

    #[test]
    fn batched_taps_in_different_panes_keep_their_owners() {
        let mut input = Input::default();
        let points = [(1, 40.0), (2, 240.0)];
        let events = points
            .into_iter()
            .flat_map(|(id, x)| {
                [
                    contact(id, TouchPhase::Start, x, 80.0),
                    contact(id, TouchPhase::End, x, 80.0),
                ]
            })
            .collect();
        let (events, _) = frame(&mut input, 0.1, events);
        assert_eq!(events, [Gesture::Tap(pos2(240.0, 80.0))]);
        assert_eq!(input.take(zone(SOURCE)), [Gesture::Tap(pos2(40.0, 80.0))]);
    }

    #[test]
    fn pointer_emulation_is_removed_only_for_view_contacts() {
        let mut input = Input::default();
        let pos = pos2(30.0, 40.0);
        let (_, kept) = frame(
            &mut input,
            0.0,
            vec![
                mouse(pos, true),
                contact(0, TouchPhase::Start, pos.x, pos.y),
                Event::PointerMoved(pos),
                mouse(pos2(320.0, 50.0), true),
            ],
        );
        assert_eq!(kept.len(), 2);
        assert!(input.detected);
        assert!(matches!(kept[1], Event::PointerButton { pos, .. } if pos.x == 320.0));
        let (events, kept) = frame(
            &mut input,
            0.1,
            vec![
                contact(0, TouchPhase::End, pos.x, pos.y),
                mouse(pos, false),
                Event::PointerGone,
            ],
        );
        assert_eq!(events, [Gesture::Tap(pos)]);
        assert_eq!(kept.len(), 1);
        let (_, kept) = frame(&mut input, 0.15, vec![mouse(pos, false)]);
        assert!(kept.is_empty());
        let (_, kept) = frame(
            &mut input,
            0.20,
            vec![
                contact(1, TouchPhase::Start, -20.0, 10.0),
                mouse(pos2(-20.0, 10.0), true),
            ],
        );
        assert_eq!(kept.len(), 2);
    }

    #[test]
    fn pinch_is_anchored_at_the_centroid_and_ends_without_a_jump() {
        let mut input = Input::default();
        let (events, _) = frame(
            &mut input,
            0.0,
            vec![
                contact(1, TouchPhase::Start, 40.0, 50.0),
                contact(2, TouchPhase::Start, 80.0, 50.0),
            ],
        );
        assert!(events.is_empty());
        let (events, _) = frame(
            &mut input,
            0.10,
            vec![
                contact(1, TouchPhase::Move, 35.0, 62.0),
                contact(2, TouchPhase::Move, 95.0, 62.0),
            ],
        );
        assert_eq!(
            events,
            [Gesture::Pinch {
                center: pos2(65.0, 62.0),
                offset: vec2(5.0, 12.0),
                factor: 1.5
            }]
        );
        let (events, _) = frame(
            &mut input,
            0.20,
            vec![
                contact(1, TouchPhase::End, 35.0, 62.0),
                contact(2, TouchPhase::Move, 135.0, 140.0),
            ],
        );
        assert_eq!(
            events,
            [Gesture::End {
                pos: pos2(35.0, 62.0),
                cancelled: false
            }]
        );
        assert!(
            frame(
                &mut input,
                0.30,
                vec![contact(2, TouchPhase::End, 135.0, 140.0)]
            )
            .0
            .is_empty()
        );
    }

    #[test]
    fn explicit_swipe_mode_locks_vertical_motion_but_still_allows_pinch() {
        let mut input = Input {
            swipe: true,
            ..Default::default()
        };
        frame(
            &mut input,
            0.0,
            vec![
                contact(1, TouchPhase::Start, 40.0, 50.0),
                contact(2, TouchPhase::Start, 80.0, 50.0),
            ],
        );
        assert_eq!(
            frame(
                &mut input,
                0.1,
                vec![
                    contact(1, TouchPhase::Move, 40.0, 85.0),
                    contact(2, TouchPhase::Move, 80.0, 85.0),
                ]
            )
            .0,
            [Gesture::Scroll(2)]
        );
        assert_eq!(
            frame(
                &mut input,
                0.2,
                vec![
                    contact(1, TouchPhase::Move, 35.0, 95.0),
                    contact(2, TouchPhase::Move, 86.0, 95.0),
                ]
            )
            .0,
            [Gesture::Scroll(1)]
        );
        frame(
            &mut input,
            0.3,
            vec![
                contact(1, TouchPhase::End, 35.0, 95.0),
                contact(2, TouchPhase::End, 86.0, 95.0),
            ],
        );
        frame(
            &mut input,
            0.4,
            vec![
                contact(1, TouchPhase::Start, 40.0, 50.0),
                contact(2, TouchPhase::Start, 80.0, 50.0),
            ],
        );
        assert!(matches!(
            frame(
                &mut input,
                0.5,
                vec![
                    contact(1, TouchPhase::Move, 20.0, 50.0),
                    contact(2, TouchPhase::Move, 100.0, 50.0),
                ]
            )
            .0
            .as_slice(),
            [Gesture::Pinch { factor: 2.0, .. }]
        ));
    }

    #[test]
    fn drag_stays_in_the_original_pane_across_boundaries() {
        let mut input = Input::default();
        frame(
            &mut input,
            0.0,
            vec![contact(1, TouchPhase::Start, 180.0, 80.0)],
        );
        let (events, _) = frame(
            &mut input,
            0.1,
            vec![
                contact(2, TouchPhase::Start, 250.0, 80.0),
                contact(2, TouchPhase::Move, 270.0, 90.0),
                contact(1, TouchPhase::Move, 220.0, 120.0),
            ],
        );
        assert_eq!(input.frame_pane, Some(SOURCE));
        assert_eq!(
            events,
            [Gesture::Drag {
                origin: pos2(180.0, 80.0),
                from: pos2(180.0, 80.0),
                to: pos2(220.0, 120.0),
                started: true
            }]
        );
        let (events, _) = frame(
            &mut input,
            0.2,
            vec![
                contact(1, TouchPhase::Cancel, 220.0, 120.0),
                contact(2, TouchPhase::End, 270.0, 90.0),
            ],
        );
        assert_eq!(
            events,
            [Gesture::End {
                pos: pos2(220.0, 120.0),
                cancelled: true
            }]
        );
        assert!(!input.in_contact());
    }

    #[test]
    fn hold_fires_once_and_two_taps_on_the_same_pane_reset() {
        let mut input = Input::default();
        frame(
            &mut input,
            0.0,
            vec![contact(1, TouchPhase::Start, 60.0, 50.0)],
        );
        assert!(frame(&mut input, 0.3, vec![]).0.is_empty());
        assert_eq!(
            frame(&mut input, 0.54, vec![]).0,
            [Gesture::Menu(pos2(60.0, 50.0))]
        );
        assert!(frame(&mut input, 0.60, vec![]).0.is_empty());
        assert!(
            !frame(
                &mut input,
                0.64,
                vec![contact(1, TouchPhase::End, 60.0, 50.0)]
            )
            .0
            .iter()
            .any(|event| matches!(event, Gesture::Tap(_) | Gesture::Reset | Gesture::Menu(_)))
        );
        for (time, x, expected) in [
            (1.0, 40.0, Gesture::Tap(pos2(40.0, 50.0))),
            (1.2, 240.0, Gesture::Tap(pos2(240.0, 50.0))),
            (1.4, 241.0, Gesture::Reset),
        ] {
            frame(
                &mut input,
                time,
                vec![contact(1, TouchPhase::Start, x, 50.0)],
            );
            assert_eq!(
                frame(
                    &mut input,
                    time + 0.04,
                    vec![contact(1, TouchPhase::End, x, 50.0)]
                )
                .0,
                [expected]
            );
        }
    }

    #[test]
    fn second_finger_cancels_any_in_progress_measurement() {
        let mut input = Input::default();
        frame(
            &mut input,
            0.0,
            vec![contact(1, TouchPhase::Start, 40.0, 50.0)],
        );
        let (events, _) = frame(
            &mut input,
            0.08,
            vec![contact(1, TouchPhase::Move, 52.0, 50.0)],
        );
        assert!(matches!(
            events.as_slice(),
            [Gesture::Drag { started: true, .. }]
        ));
        let (events, _) = frame(
            &mut input,
            0.16,
            vec![contact(2, TouchPhase::Start, 96.0, 50.0)],
        );
        assert_eq!(
            events,
            [Gesture::End {
                pos: pos2(52.0, 50.0),
                cancelled: true
            }]
        );
    }
}
