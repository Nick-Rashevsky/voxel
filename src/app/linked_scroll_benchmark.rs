#[cfg(not(target_os = "android"))]
#[test]
#[ignore = "controlled synthetic egui linked scroll benchmark"]
fn linked_scroll_benchmark() {
    use serde_json::json;
    use std::time::Instant;

    let output = std::env::var_os("VOXEL_SCROLL_OUTPUT").expect("VOXEL_SCROLL_OUTPUT");
    let baseline = std::env::var_os("VOXEL_SCROLL_BASELINE").is_some();
    let mut reports = Vec::new();
    let pixels = Pixels::Gray(
        (0..640 * 640).map(|i| (i % 512) as f32 - 200.0).collect::<Vec<_>>().into(),
    );
    let stack = |name, count| {
        let mut series = test_series("Synthetic", name);
        let s = Arc::get_mut(&mut series).unwrap();
        s.frame_of_reference = Some("1.2.3.4.5".into());
        let mut frame = s.frames[0].clone();
        frame.dimensions = [640, 640];
        frame.pixels = pixels.clone();
        s.frames = (0..count).map(|i| {
            let mut f = frame.clone();
            f.geometry = Some(crate::volume::Geometry {
                origin: Vec3::Z * (i as f32 * 299.0 / (count - 1) as f32),
                column: Vec3::X, row: Vec3::Y, spacing: [0.7; 2],
            });
            f
        }).collect();
        series
    };
    let sparse = stack("Sparse", 100);
    let dense = stack("Dense", 600);
    let bounds = Rect::from_min_size(pos2(0., 0.), vec2(1080., 750.));
    for grid in Grid::ALL {
        let count = grid.len();

        for (case, primary, other, link, style) in [
            ("wheel", &dense, &sparse, false, 0),
            ("slider", &dense, &sparse, false, 1),
            ("reverse-link", &dense, &sparse, true, 2),
            ("equal-linked", &dense, &dense, true, 1),
            ("forward-link", &sparse, &dense, true, 1),
            ("window-and-focus", &sparse, &dense, true, 3),
        ] {
            if link && count == 1 { continue; }
            for speed in [5, 15, 30, 60, 120] {
                if baseline && speed != 120 { continue; }
                let ctx = Context::default();
                let mut viewer = Viewer::new(&eframe::CreationContext::_new_kittest(ctx.clone()), Vec::new());
                viewer.present_primary(&ctx, primary.clone(), false, true);
                viewer.set_grid(grid);
                for slot in 1..count {
                    viewer.comparison[slot - 1] = Some(ComparisonPane::new(other.clone()));
                }
                if link {
                    viewer.toggle_link();
                    assert!(viewer.link.is_some());
                }
                let draw = |viewer: &mut Viewer, time: f64, events: Vec<Event>| {
                    ctx.run(RawInput { time: Some(time), events, screen_rect: Some(bounds), ..Default::default() }, |ctx| {
                        CentralPanel::default().show(ctx, |ui| {
                            for slot in 0..count {
                                viewer.paint_source_view(ui, grid.rect(bounds, slot), slot);
                            }
                        });
                    })
                };
                draw(&mut viewer, 0., vec![]);
                let shown = |v: &Viewer, slot| v.slot_view(slot).unwrap().displayed.as_ref().map(|f| f.index);
                let mut ui_ms = Vec::new();
                let mut upload_deltas = 0;
                let mut updates = vec![0; count];
                let mut old = vec![None; count];
                let now = Instant::now();
                let mut queue_peak = 0;
                let viewport = grid.rect(bounds, 0);
                let slider_pos = |fraction: f32| pos2(viewport.right()-8., viewport.top()+22.0 + fraction*(viewport.height()-70.0));
                let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
                for i in 1..=24 {
                    let seconds = i as f64 / speed as f64;
                    let fraction = if style == 2 && i > 12 { (24-i) as f32/12.0 } else { (i % 12) as f32 / 12.0 };
                    let pos = slider_pos(fraction);
                    let events = if style == 0 {
                        vec![Event::PointerMoved(viewport.center()), Event::MouseWheel {
                            unit: MouseWheelUnit::Point, delta: vec2(0., -60.), modifiers: Modifiers::NONE,
                        }]
                    } else if style == 3 {
                        viewer.source_focus = i % count;
                        let n = viewer.slot_series(viewer.source_focus).unwrap().frames.len();
                        let frame = (fraction * (n - 1) as f32) as usize;
                        let slot = viewer.source_focus;
                        if slot == 0 {
                            viewer.source.set_frame(frame);
                        } else {
                            viewer.comparison[slot - 1].as_mut().unwrap().view.set_frame(frame);
                        }
                        viewer.propagate_link(slot, frame);
                        viewer.source.window = Window::linear(i as f32, 500.0);
                        vec![]
                    } else {
                        let mut events = vec![Event::PointerMoved(pos)];
                        if i==1 { events.push(button(pos, true)); }
                        if i==24 { events.push(button(pos, false)); }
                        events
                    };
                    let start = Instant::now();
                    let out = draw(&mut viewer, seconds, events);
                    ui_ms.push(start.elapsed().as_secs_f64()*1000.);
                    upload_deltas += out.textures_delta.set.len();
                    for slot in 0..count {
                        queue_peak = queue_peak.max(viewer.slot_view(slot).unwrap().source_stats().1);
                        let curr = shown(&viewer, slot);
                        if old[slot] != curr && curr.is_some() {
                            updates[slot] += 1;
                            old[slot] = curr;
                        }
                    }
                    let due = now + Duration::from_secs_f64(seconds);
                    while Instant::now() < due {
                        let time = now.elapsed().as_secs_f64();
                        let repaint = draw(&mut viewer, time, vec![]);
                        upload_deltas += repaint.textures_delta.set.len();
                        for slot in 0..count {
                            let curr = shown(&viewer, slot);
                            if old[slot] != curr && curr.is_some() {
                                updates[slot] += 1;
                                old[slot] = curr;
                            }
                        }
                        std::thread::sleep(due.saturating_duration_since(Instant::now()).min(Duration::from_millis(4)));
                    }
                }
                let stopped = Instant::now();
                let mut attempts=0;
                while (0..count).any(|s| shown(&viewer,s)!=Some(viewer.slot_view(s).unwrap().frame)) {
                    attempts+=1;
                    draw(&mut viewer, 24.0/speed as f64+attempts as f64*0.016, vec![]);
                    assert!(stopped.elapsed() < Duration::from_secs(3), "{case} {} {speed}",grid.label());
                    std::thread::sleep(Duration::from_millis(2));
                }
                let settle = stopped.elapsed().as_secs_f64()*1000.;
                ui_ms.sort_by(f64::total_cmp);
                let percentile = |p:usize| ui_ms[(p*ui_ms.len()).div_ceil(100)-1];
                let stats = (0..count).map(|slot| viewer.slot_view(slot).unwrap().source_stats().0).collect::<Vec<_>>();
                let reference = viewer.source_focus;
                let origin_z = |slot: usize| {
                    let series = viewer.slot_series(slot).unwrap();
                    let frame = shown(&viewer, slot).unwrap();
                    series.frames[frame].geometry.unwrap().origin.z
                };
                let spatial_error = link.then(|| {
                    (0..count).filter(|&slot| slot != reference)
                        .map(|slot| (origin_z(reference) - origin_z(slot)).abs()).fold(0., f32::max)
                });
                reports.push(json!({"grid":grid.label(),"case":case,"link":link,"input_rate_slices_s":speed,
                    "primary_frames":primary.frames.len(),"other_frames":other.frames.len(),
                    "ui_ms_median":percentile(50),"ui_ms_p95":percentile(95),"ui_ms_p99":percentile(99),
                    "elapsed_wall_ms":now.elapsed().as_secs_f64()*1000.,"unique_texture_updates":updates,
                    "texture_delta_count":upload_deltas,"last_requested_slice_ms":settle,
                    "max_spatial_error_mm":spatial_error,"queue_peak_per_view":queue_peak,"per_view":stats}));
            }
        }
    }
    std::fs::write(output, serde_json::to_vec_pretty(&json!({
        "fixture":"shared synthetic eager 640x640 planes, nearest physical stack positions",
        "timing_domain":"egui UI pass and texture submission; no swapchain or disk decode",
        "baseline":baseline,"cases":reports,
    })).unwrap()).unwrap();
}
