struct SliderHarness {
    ctx: Context,
    viewer: Viewer,
    bounds: Rect,
    workspace: Id,
    time: f64,
}

impl SliderHarness {
    fn new(grid: Grid, linked: bool, mixed: bool, asynchronous: bool) -> Self {
        let ctx = Context::default();
        let mut viewer = Viewer::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Vec::new(),
        );
        viewer.touch_ui = false;
        let stack = |name, count| {
            let mut series = test_series("Synthetic slider study", name);
            let series_mut = Arc::get_mut(&mut series).unwrap();
            series_mut.frame_of_reference = Some("1.2.3.4.5".into());
            let mut prototype = series_mut.frames[0].clone();
            if asynchronous {
                prototype.dimensions = [192, 192];
                prototype.pixels = Pixels::Gray(vec![50.0; 192 * 192].into());
            }
            series_mut.frames = (0..count)
                .map(|index| {
                    let mut frame = prototype.clone();
                    frame.geometry = Some(crate::volume::Geometry {
                        origin: Vec3::Z * (index as f32 * 100.0 / (count - 1) as f32),
                        column: Vec3::X,
                        row: Vec3::Y,
                        spacing: [1.0; 2],
                    });
                    frame
                })
                .collect();
            series
        };
        let primary = stack("Primary", 101);
        let other = if mixed {
            stack("Other", 601)
        } else {
            primary.clone()
        };
        viewer.present_primary(&ctx, primary, false, false);
        viewer.set_grid(grid);
        for slot in 1..grid.len() {
            viewer.comparison[slot - 1] = Some(ComparisonPane::new(other.clone()));
        }
        if linked {
            viewer.toggle_link();
            assert!(viewer.link.is_some());
        }
        let mut harness = Self {
            ctx,
            viewer,
            bounds: Rect::from_min_size(pos2(8.0, 8.0), vec2(1160.0, 780.0)),
            workspace: Id::NULL,
            time: 0.0,
        };
        harness.draw(vec![], true);
        harness
    }

    fn draw(&mut self, events: Vec<Event>, focused: bool) -> usize {
        self.time += 0.025;
        let mut driver = 0;
        let _ = self.ctx.run(
            RawInput {
                time: Some(self.time),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1180.0, 800.0))),
                events,
                focused,
                ..Default::default()
            },
            |ctx| {
                CentralPanel::default().show(ctx, |ui| {
                    self.workspace = ui.id();
                    driver = self.viewer.source_grid_driver(ui, self.bounds);
                    self.viewer.source_grid(ui, self.bounds);
                });
            },
        );
        driver
    }

    fn slider(&self, slot: usize) -> Response {
        self.ctx
            .read_response(self.ctx.data(|data| {
                data.get_temp::<Id>(self.workspace.with(("source_slider", slot)))
                    .unwrap()
            }))
            .unwrap()
    }

    fn indices(&self, slot: usize) -> (usize, Option<usize>) {
        let view = self.viewer.slot_view(slot).unwrap();
        (view.frame, view.displayed.as_ref().map(|frame| frame.index))
    }
}

fn slider_button(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

#[test]
fn slider_capture_uses_production_grid_order_and_spatial_link() {
    use serde_json::json;

    let mut trace = Vec::new();
    for grid in [Grid::Single, Grid::Stacked, Grid::Quad, Grid::Nine] {
        for (linked, mixed) in [(false, false), (false, true), (true, false), (true, true)] {
            if grid == Grid::Single && (linked || mixed) {
                continue;
            }

            // Test the leftmost driver and, in multi-column grids, the rightmost
            // driver moving in the opposite direction into a neighbor.
            let drivers: &[usize] = match grid {
                Grid::Nine => &[0, 2],
                Grid::Quad => &[0, 1],
                _ => &[0],
            };
            for &slot in drivers {
                let mut reference = Vec::new();
                for deviation in ["straight", "canvas", "neighbor", "outside_window"] {
                    if deviation == "neighbor" && drivers.len() == 1 && grid != Grid::Stacked {
                        continue;
                    }
                    let mut test = SliderHarness::new(grid, linked, mixed, false);
                    let all_ids = (0..grid.len())
                        .map(|slot| test.slider(slot).id)
                        .collect::<std::collections::HashSet<_>>();
                    assert_eq!(all_ids.len(), grid.len());
                    let slider = test.slider(slot);
                    let viewport = grid.rect(test.bounds, slot);
                    let start = slider.rect.center_top() + vec2(0.0, 12.0);
                    let x = match deviation {
                        "canvas" => viewport.center().x,
                        "neighbor" if drivers.len() > 1 => {
                            let neighbor = if slot == 0 { 1 } else { slot - 1 };
                            grid.rect(test.bounds, neighbor).center().x
                        }
                        "outside_window" => test.bounds.right() + 90.0,
                        _ => start.x,
                    };
                    let fractions = [0.0, 0.18, 0.34, 0.63, 0.28, 0.56, 0.88, 0.44, 0.76, 0.96];
                    let track = if grid == Grid::Stacked {
                        viewport.height() + 56.0
                    } else {
                        slider.rect.height() - 24.0
                    };
                    let mut actual = Vec::new();
                    for (step, fraction) in fractions.into_iter().enumerate() {
                        let moved_sideways = matches!(step, 1..=4 | 7..=8);
                        let y = start.y + fraction * track;
                        let pos = pos2(if moved_sideways { x } else { start.x }, y);
                        let mut events = vec![Event::PointerMoved(pos)];
                        if step == 0 {
                            events.push(slider_button(pos, true));
                        }
                        let driver = test.draw(events, true);
                        let (requested, shown) = test.indices(slot);
                        let id = test.slider(slot).id;
                        assert_eq!(id, slider.id, "{} {deviation} step {step}", grid.label());
                        assert_eq!(test.ctx.dragged_id(), Some(id));
                        assert_eq!(driver, slot, "Link driver changed during {deviation}");
                        assert_eq!(shown, Some(requested));
                        if linked {
                            let targets =
                                test.viewer.link.as_ref().unwrap().frames(slot, requested);
                            for (target, index) in targets.into_iter().enumerate() {
                                if let Some(index) = index {
                                    assert_eq!(
                                        test.indices(target),
                                        (index, Some(index)),
                                        "follower committed a pass late at step {step}, {deviation}",
                                    );
                                }
                            }
                        } else {
                            for target in (0..grid.len()).filter(|&target| target != slot) {
                                let frame_count =
                                    test.viewer.slot_series(target).unwrap().frames.len();
                                assert_eq!(test.indices(target).0, frame_count / 2);
                            }
                        }
                        actual.push(requested);
                        trace.push(json!({
                            "grid":grid.label(), "driver":driver, "linked":linked,
                            "mixed":mixed, "trajectory":deviation, "step":step,
                            "position":[pos.x,pos.y], "widget":format!("{id:?}"),
                            "dragged":test.ctx.dragged_id()==Some(id),
                            "requested":requested, "presented":shown,
                        }));
                    }
                    assert!(actual.windows(2).any(|n| n[0] < n[1]));
                    assert!(actual.windows(2).any(|n| n[0] > n[1]));
                    let release = pos2(viewport.center().x, slider.rect.bottom() - 16.0);
                    test.draw(
                        vec![Event::PointerMoved(release), slider_button(release, false)],
                        true,
                    );
                    assert_eq!(test.ctx.dragged_id(), None);
                    assert_eq!(test.ctx.drag_stopped_id(), Some(slider.id));
                    let final_request = test.indices(slot).0;
                    test.draw(vec![Event::PointerMoved(viewport.center())], true);
                    assert_eq!(test.indices(slot), (final_request, Some(final_request)));

                    if grid == Grid::Stacked {
                        assert_eq!(actual.last(), Some(&0));
                    }
                    if deviation == "straight" {
                        reference = actual;
                    } else {
                        assert_eq!(actual, reference, "{} {deviation}", grid.label());
                    }
                }
            }
        }
    }
    if let Some(output) = std::env::var_os("VOXEL_SLIDER_TRACE") {
        std::fs::write(output, serde_json::to_vec_pretty(&trace).unwrap()).unwrap();
    }
}

#[test]
fn slider_capture_single_view_releases_on_focus_loss_and_presents_final_slice() {
    let mut test = SliderHarness::new(Grid::Single, false, false, true);
    let slider = test.slider(0);
    let start = slider.rect.center_top() + vec2(0.0, 20.0);
    test.draw(
        vec![Event::PointerMoved(start), slider_button(start, true)],
        true,
    );
    let index = test.indices(0).0;
    test.draw(vec![Event::PointerGone], true);
    assert_eq!(test.indices(0).0, index);
    assert_eq!(test.ctx.dragged_id(), Some(slider.id));
    let outside = pos2(1230., slider.rect.center().y);
    test.draw(vec![Event::PointerMoved(outside)], true);
    assert_eq!(test.ctx.dragged_id(), Some(slider.id));
    let after_move = test.indices(0).0;
    assert!(after_move < index);
    let later = pos2(outside.x, slider.rect.bottom() - 20.0);
    test.draw(
        vec![Event::PointerMoved(later), Event::WindowFocused(false)],
        false,
    );
    assert_eq!(test.ctx.dragged_id(), None);
    assert_eq!(test.indices(0).0, after_move);
    test.draw(
        vec![Event::WindowFocused(true), Event::PointerMoved(later)],
        true,
    );
    assert_eq!(test.indices(0).0, after_move);
    test.draw(vec![slider_button(later, false)], true);

    // Wheel events can drive the viewport again after an interrupted drag.
    test.draw(
        vec![
            Event::PointerMoved(test.bounds.center()),
            Event::MouseWheel {
                unit: MouseWheelUnit::Point,
                delta: vec2(0.0, -60.0),
                modifiers: Modifiers::NONE,
            },
        ],
        true,
    );
    assert!(test.indices(0).0 > after_move);
    let deadline = Instant::now() + Duration::from_secs(3);
    while test.indices(0).1 != Some(test.indices(0).0) {
        assert!(
            Instant::now() < deadline,
            "last requested frame was not presented"
        );
        std::thread::sleep(Duration::from_millis(1));
        test.draw(Vec::new(), true);
    }
}

#[test]
fn slider_identity_is_scoped_to_workspace_and_view_kind() {
    let ctx = Context::default();
    let mut ids = Vec::new();
    let _ = ctx.run(RawInput::default(), |ctx| {
        CentralPanel::default().show(ctx, |ui| {
            for workspace in ["first", "second"] {
                ui.scope_builder(UiBuilder::new().id(workspace), |ui| {
                    let rect = Rect::from_min_size(pos2(12., 12.), vec2(180., 240.));
                    for kind in ["source_slider", "plane_slider"] {
                        let (_, response) = right_frame_slider(ui, rect, 32., (kind, 0), 0, 50);
                        ids.push(response.id);
                    }
                });
            }
        });
    });
    let unique = ids.into_iter().collect::<std::collections::HashSet<_>>();
    assert_eq!(unique.len(), 4);
}
