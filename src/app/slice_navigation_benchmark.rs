#[test]
#[ignore = "controlled desktop egui slice navigation comparison"]
fn compare_native_and_mpr_navigation() {
    use serde_json::json;
    use std::{collections::HashMap, time::Instant};

    fn fault_counts() -> Option<[u64; 2]> {
        let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
        let fields: Vec<_> = stat.rsplit_once(") ")?.1.split_whitespace().collect();
        Some([fields.get(7)?.parse().ok()?, fields.get(9)?.parse().ok()?])
    }

    fn resident_kib() -> Option<u64> {
        std::fs::read_to_string("/proc/self/status")
            .ok()?
            .lines()
            .find_map(|line| line.strip_prefix("VmRSS:"))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    }

    fn percentiles(samples: &mut [f64]) -> serde_json::Value {
        if samples.is_empty() {
            return serde_json::Value::Null;
        }
        samples.sort_by(f64::total_cmp);
        let at = |p: usize| samples[(p * samples.len()).div_ceil(100) - 1];
        json!({"p50":at(50),"p95":at(95),"p99":at(99),"max":samples.last()})
    }

    let output = std::env::var_os("VOXEL_SLICE_NAV_OUTPUT").expect("VOXEL_SLICE_NAV_OUTPUT");
    let mut cases = Vec::new();
    for side in [512usize, 1024] {
        let mut series = test_series("Synthetic CT navigation", "Regular axial");
        let s = Arc::get_mut(&mut series).unwrap();
        s.frame_of_reference = Some("1.2.3.4.77".into());
        let mut prototype = s.frames[0].clone();
        prototype.dimensions = [side; 2];
        prototype.pixels = Pixels::Gray(
            (0..side * side)
                .map(|pixel| (pixel % 970) as f32 - 700.0)
                .collect::<Vec<_>>()
                .into(),
        );
        s.frames = (0..160)
            .map(|z| {
                let mut frame = prototype.clone();
                frame.geometry = Some(crate::volume::Geometry {
                    origin: Vec3::Z * z as f32 * 0.8,
                    column: Vec3::X,
                    row: Vec3::Y,
                    spacing: [0.65; 2],
                });
                frame
            })
            .collect();
        let volume = Arc::new(series.volume().expect("synthetic CT volume"));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1160.0, 770.0));
        let bounds = screen.shrink(8.0);
        for (name, plane, link) in [
            ("2d-off", None, false),
            ("2d-on", None, true),
            ("mpr-axial", Some(Plane::Axial), false),
            ("mpr-coronal", Some(Plane::Coronal), false),
            ("mpr-sagittal", Some(Plane::Sagittal), false),
        ] {
            for hz in [24u64, 120, 400] {
                let ctx = Context::default();
                let mut viewer = Viewer::new(
                    &eframe::CreationContext::_new_kittest(ctx.clone()),
                    Vec::new(),
                );
                viewer.touch_ui = false;
                viewer.present_primary(&ctx, series.clone(), false, false);
                if link {
                    viewer.set_grid(Grid::SideBySide);
                    viewer.comparison[0] = Some(ComparisonPane::new(series.clone()));
                    viewer.toggle_link();
                    assert!(viewer.link.is_some());
                }
                if let Some(plane) = plane {
                    viewer.volume = Some(volume.clone());
                    viewer.cross = volume.center();
                    viewer.layout = Layout::Plane(plane);
                }
                let indices = |viewer: &Viewer| {
                    let unpack = |slice| match slice {
                        Slice::Mpr(_, index) => Some(index as usize),
                        _ => None,
                    };
                    if let Some(plane) = plane {
                        let pane = &viewer.mpr[plane.index()];
                        (
                            pane.requested.and_then(|key| unpack(key.slice)),
                            pane.frame
                                .as_ref()
                                .and_then(|frame| unpack(frame.request.key.slice)),
                            usize::from(pane.pending),
                        )
                    } else {
                        let view = &viewer.source;
                        (
                            Some(view.frame),
                            view.displayed.as_ref().map(|frame| frame.index),
                            view.source_stats().1,
                        )
                    }
                };
                let epoch = Instant::now();
                let render = |viewer: &mut Viewer, events| {
                    ctx.run(
                        RawInput {
                            time: Some(epoch.elapsed().as_secs_f64()),
                            screen_rect: Some(screen),
                            events,
                            ..Default::default()
                        },
                        |ctx| {
                            viewer.pump(ctx);
                            CentralPanel::default().show(ctx, |ui| {
                                if let Some(plane) = plane {
                                    viewer.plane_view(ui, bounds, plane.index(), plane);
                                } else {
                                    viewer.source_grid(ui, bounds);
                                }
                            });
                        },
                    )
                };
                let point = if link {
                    Grid::SideBySide.rect(bounds, 0).center()
                } else {
                    bounds.center()
                };
                let _ = render(&mut viewer, vec![Event::PointerMoved(point)]);
                while indices(&viewer).1.is_none() {
                    assert!(epoch.elapsed() < Duration::from_secs(8), "{name}");
                    std::thread::sleep(Duration::from_millis(1));
                    let _ = render(&mut viewer, vec![]);
                }
                let baseline_faults = fault_counts();
                let start_stats = json!(viewer.source.source_stats().0);
                let mut requested_at = HashMap::new();
                let mut last = indices(&viewer);
                let mut pauses = Vec::new();
                let mut ui_ms = Vec::new();
                let mut exact_ms = Vec::new();
                let mut pixel_bytes = 0usize;
                let mut recreations = 0usize;
                let mut updates = 0usize;
                let mut requests = 0usize;
                let mut peak_pending = 0usize;
                let mut peak_resident = resident_kib();
                let mut last_progress = Instant::now();
                let run_start = Instant::now();
                let interval = Duration::from_nanos(1_000_000_000 / hz);
                let mut tick = 0;
                let ticks = (hz / 2).max(16) as usize;
                let mut stop = None;
                while tick < ticks || last.0 != last.1 {
                    assert!(run_start.elapsed() < Duration::from_secs(8), "{name} {hz}");
                    let now = Instant::now();
                    let events = if tick < ticks && now >= run_start + interval * tick as u32 {
                        let delta = if (tick / 36) % 2 == 0 { -48.0 } else { 48.0 };
                        tick += 1;
                        if tick == ticks {
                            stop = Some(now);
                        }
                        vec![Event::MouseWheel {
                            unit: MouseWheelUnit::Point,
                            delta: vec2(0.0, delta),
                            modifiers: Modifiers::NONE,
                        }]
                    } else {
                        vec![]
                    };
                    let at = Instant::now();
                    let pass = render(&mut viewer, events);
                    ui_ms.push(at.elapsed().as_secs_f64() * 1000.0);
                    for (_, delta) in &pass.textures_delta.set {
                        recreations += usize::from(delta.pos.is_none());
                        pixel_bytes += delta.image.size().iter().product::<usize>() * 4;
                    }
                    let current = indices(&viewer);
                    peak_pending = peak_pending.max(current.2);
                    if last.0 != current.0 {
                        requests += 1;
                        requested_at.insert(current.0, now);
                    }
                    if last.1 != current.1 {
                        updates += 1;
                        pauses.push(last_progress.elapsed().as_secs_f64() * 1000.0);
                        last_progress = Instant::now();
                        if let Some(time) = requested_at.get(&current.1) {
                            exact_ms.push(time.elapsed().as_secs_f64() * 1000.0);
                        }
                    }
                    last = current;
                    if tick % 16 == 0 {
                        peak_resident = peak_resident.max(resident_kib());
                    }
                    let delay = (run_start + interval * tick as u32)
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(3));
                    std::thread::sleep(delay.max(Duration::from_micros(450)));
                }
                let elapsed = run_start.elapsed().as_secs_f64();
                assert!(requests >= ticks / 2, "{name} {hz}: {requests} of {ticks}");
                if link {
                    let target = viewer.link.as_ref().unwrap().frames(0, last.0.unwrap())[1];
                    let wait = Instant::now();
                    while viewer
                        .slot_view(1)
                        .unwrap()
                        .displayed
                        .as_ref()
                        .map(|frame| frame.index)
                        != target
                    {
                        assert!(wait.elapsed() < Duration::from_secs(3));
                        std::thread::sleep(Duration::from_millis(1));
                        let _ = render(&mut viewer, vec![]);
                    }
                }
                let faults = baseline_faults.zip(fault_counts()).map(|(before, after)| {
                    [
                        after[0].saturating_sub(before[0]),
                        after[1].saturating_sub(before[1]),
                    ]
                });
                cases.push(json!({
                    "mode": name, "matrix_side": side, "nominal_input_hz":hz,
                    "input_events":tick,"requests":requests,"image_updates":updates,
                    "events_per_sec":tick as f64/elapsed,"requests_per_sec":requests as f64/elapsed,
                    "image_updates_per_sec":updates as f64/elapsed,
                    "longest_display_hold_ms":pauses.iter().copied().fold(last_progress.elapsed().as_secs_f64()*1000.0,f64::max),
                    "latest_settle_ms":stop.unwrap().elapsed().as_secs_f64()*1000.0,
                    "pass_ms": percentiles(&mut ui_ms),"request_to_texture_ms":percentiles(&mut exact_ms),
                    "inter_update_ms":percentiles(&mut pauses), "pending_peak_per_view":peak_pending,
                    "texture_delta_rgba_bytes":pixel_bytes,"texture_full_sets":recreations,
                    "minor_major_faults":faults,"rss_sample_peak_kib":peak_resident,
                    "source_stats_start":start_stats,"source_stats_end":viewer.source.source_stats().0,
                    "last_target_and_image": [last.0,last.1],
                }));
            }
        }
    }
    std::fs::write(
        output,
        serde_json::to_vec_pretty(&json!({
            "domain":"Measured production egui passes and published textures, no GPU submit or OS presentation",
            "fixture":"Resident synthetic DICOM-geometry CT, 160 axial frames, spacing 0.65 / 0.65 / 0.8 mm",
            "cases":cases,
        }))
        .unwrap(),
    )
    .unwrap();
}
