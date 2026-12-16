// Exercise the normal ZIP import twice. Adding a second study can cross
// the production paging threshold without modifying the decoder or its budget.
#[test]
#[ignore = "set VOXEL_REVIEW_ZIP and optionally VOXEL_REVIEW_EXTRA"]
fn review_zip_navigation() {
    use serde_json::json;
    let input = PathBuf::from(std::env::var_os("VOXEL_REVIEW_ZIP").unwrap());
    let extra = std::env::var_os("VOXEL_REVIEW_EXTRA").map(PathBuf::from);
    let mut cases = vec![];
    let mut identity = None;
    for add in [false, true] {
        let mut paths = vec![input.clone()];
        if add {
            let Some(extra) = &extra else { break };
            paths.push(extra.clone());
        }
        let library = dicom::import_paths(&paths, None).unwrap();
        let series = library
            .series
            .iter()
            .filter(|s| identity.as_ref().is_none_or(|key| *key == s.key))
            .max_by_key(|s| s.frames.len())
            .unwrap();
        identity = Some(series.key.clone());
        let other = library
            .series
            .iter()
            .filter(|s| {
                s.key.study == series.key.study && s.key != series.key && s.frames.len() > 5
            })
            .max_by_key(|s| s.frames.len())
            .unwrap();
        let count = series.frames.len();
        assert!(count >= 160);
        for hz in [60u64, 120, 400] {
            for link in [false, true] {
                let ctx = Context::default();
                let mut v =
                    Viewer::new(&eframe::CreationContext::_new_kittest(ctx.clone()), vec![]);
                v.present_primary(&ctx, series.clone(), false, false);
                v.set_grid(Grid::SideBySide);
                v.comparison[0] = Some(ComparisonPane::new(other.clone()));
                if link {
                    v.toggle_link();
                    assert!(v.link.is_some());
                }
                let rect = Rect::from_min_size(Pos2::ZERO, vec2(1160., 770.));
                let clock = Instant::now();
                let pass = |v: &mut Viewer| {
                    let _ = ctx.run(
                        RawInput {
                            time: Some(clock.elapsed().as_secs_f64()),
                            screen_rect: Some(rect),
                            ..Default::default()
                        },
                        |ctx| {
                            CentralPanel::default()
                                .show(ctx, |ui| v.source_grid(ui, rect.shrink(8.)));
                        },
                    );
                };
                let shown = |v: &Viewer, slot| {
                    v.slot_view(slot)
                        .unwrap()
                        .displayed
                        .as_ref()
                        .map(|d| d.index)
                };
                let settled =
                    |v: &Viewer| (0..2).all(|s| shown(v, s) == Some(v.slot_view(s).unwrap().frame));
                while !settled(&v) {
                    assert!(clock.elapsed().as_secs() < 10);
                    pass(&mut v);
                    std::thread::sleep(Duration::from_millis(1));
                }
                let faults = || {
                    std::fs::read_to_string("/proc/self/stat")
                        .ok()
                        .and_then(|s| {
                            s.rsplit_once(") ")?
                                .1
                                .split_whitespace()
                                .nth(7)?
                                .parse::<u64>()
                                .ok()
                        })
                };
                let before = faults();
                let start = Instant::now();
                let mut last = start;
                let mut last_index = shown(&v, 0).unwrap();
                let mut max_gap = 0.;
                let mut updates = 0;
                let mut in_motion = 0;
                let mut ui = vec![];
                let mut ticks = 0;
                let mut stop = None;
                let interval = Duration::from_secs_f64(1. / hz as f64);
                // Monotonic travel across 70% of the stack, then a short reverse leg.
                while ticks < 120 || !settled(&v) {
                    assert!(start.elapsed().as_secs() < 12, "failed to settle");
                    if ticks < 120 && start.elapsed() >= interval * ticks {
                        ticks += 1;
                        let p = if ticks <= 90 { ticks } else { 180 - ticks };
                        let target = count / 8 + (count * 7 * p as usize) / (10 * 90);
                        v.source.set_frame(target);
                        v.propagate_link(0, target);
                        if ticks == 120 {
                            stop = Some(Instant::now())
                        }
                    }
                    let at = Instant::now();
                    pass(&mut v);
                    ui.push(at.elapsed().as_secs_f64() * 1000.);
                    let index = shown(&v, 0).unwrap();
                    if index != last_index {
                        updates += 1;
                        in_motion += usize::from(ticks < 120);
                        max_gap = f64::max(max_gap, last.elapsed().as_secs_f64() * 1000.);
                        last = Instant::now();
                        last_index = index;
                    }
                    std::thread::sleep(Duration::from_micros(450));
                }
                let end = Instant::now();
                let delta = before.zip(faults()).map(|(a, b)| b.saturating_sub(a));
                ui.sort_by(f64::total_cmp);
                let mut indices = vec![];
                for slot in 0..2 {
                    let view = v.slot_view(slot).unwrap();
                    let d = view.displayed.as_ref().unwrap();
                    let frame = &v.slot_series(slot).unwrap().frames[d.index];
                    let actual = d.frame_data.as_ref().unwrap();
                    let expected = frame.materialize().unwrap();
                    assert_eq!(
                        actual.geometry.map(|g| g.origin),
                        frame.geometry.map(|g| g.origin)
                    );
                    assert_eq!(d.window, view.window);
                    match (&actual.pixels, &expected.pixels) {
                        (Pixels::Gray(a), Pixels::Gray(b)) => assert_eq!(a.as_ref(), b.as_ref()),
                        _ => panic!("expected CT"),
                    }
                    indices.push(d.index);
                }
                if link {
                    assert_eq!(
                        Some(indices[1]),
                        v.link.as_ref().unwrap().frames(0, indices[0])[1]
                    );
                }
                cases.push(json!({"paged":series.frames[0].deferred(),"link":link,"hz":hz,
                    "counts":[count,other.frames.len()],"final":indices,"updates":updates,
                    "during_motion":in_motion,"max_gap_ms":max_gap,"minor_faults":delta,
                    "ui_p95_ms":ui[ui.len()*95/100],"settle_ms":(end-stop.unwrap()).as_secs_f64()*1000.,
                    "elapsed_ms":(end-start).as_secs_f64()*1000.,"stats":v.source.source_stats().0}));
            }
        }
    }
    std::fs::write(
        std::env::var_os("VOXEL_REVIEW_OUTPUT").unwrap(),
        serde_json::to_vec_pretty(&cases).unwrap(),
    )
    .unwrap();
}

#[test]
fn review_ninth_pane_keeps_current_position() {
    let ctx = Context::default();
    let mut v = Viewer::new(&eframe::CreationContext::_new_kittest(ctx.clone()), vec![]);
    v.present_primary(&ctx, test_series("primary", "one"), false, false);
    v.set_grid(Grid::Nine);
    let s = test_series("other", "nine");
    v.set_comparison(8, s.clone());
    v.comparison[7].as_mut().unwrap().view.set_frame(1);
    v.recent.decoded.clear();
    let mut restored = SliceView::new(&s);
    restored.restore(v.series_position(&s.key).unwrap(), s.frames.len());
    assert_eq!(restored.frame, 1);
    assert!(Arc::ptr_eq(&v.loaded_series(&s.key).unwrap(), &s));
}

#[test]
fn review_lock_drops_source_cache_and_vault_pane_focus() {
    let ctx = Context::default();
    let mut v = Viewer::new(&eframe::CreationContext::_new_kittest(ctx.clone()), vec![]);
    v.present_primary(&ctx, test_series("non-vault", "one"), false, false);
    let s = test_series("vault", "two");
    v.vault_opened.insert(
        s.key.clone(),
        Source::Vault {
            session: Default::default(),
            study: "vault".into(),
            progress: None,
        },
    );
    v.set_grid(Grid::SideBySide);
    v.set_comparison(1, s);
    v.enlarged = Some(1);
    let old = Arc::downgrade(&v.source_pixels);
    v.lock_vault(&ctx);
    assert!(old.upgrade().is_none());
    assert_eq!(v.source_focus, 0);
    assert_eq!(v.enlarged, None);
    assert!(v.comparison[0].is_none());
    assert!(v.primary.is_some());
}

#[test]
fn review_cancel_comparison_allows_primary_mpr_to_resume() {
    let ctx = Context::default();
    let mut v = Viewer::new(&eframe::CreationContext::_new_kittest(ctx.clone()), vec![]);
    let primary = spatial_test_series();
    v.present_primary(&ctx, primary.clone(), false, false);
    v.volume = Some(Arc::new(primary.volume().unwrap()));
    v.set_grid(Grid::SideBySide);
    v.set_comparison(1, test_series("other", "second"));
    v.source_focus = 0;
    v.request_layout(&ctx, Layout::Plane(Plane::Axial));
    let rect = Rect::from_min_size(Pos2::ZERO, vec2(900., 620.));
    let draw = |v: &mut Viewer| {
        let _ = ctx.run(
            RawInput {
                screen_rect: Some(rect),
                ..Default::default()
            },
            |ctx| {
                CentralPanel::default().show(ctx, |ui| {
                    v.plane_view(ui, rect.shrink(8.), Plane::Axial.index(), Plane::Axial)
                });
            },
        );
    };
    draw(&mut v);
    assert!(v.mpr[Plane::Axial.index()].pending);
    // Let no message reach pump until we have switched twice.
    v.request_layout(&ctx, Layout::Source);
    v.source_focus = 1;
    v.request_layout(&ctx, Layout::Mpr);
    v.request_layout(&ctx, Layout::Source);
    v.source_focus = 0;
    v.request_layout(&ctx, Layout::Plane(Plane::Axial));
    let start = Instant::now();
    loop {
        v.pump(&ctx);
        draw(&mut v);
        let pane = &v.mpr[Plane::Axial.index()];
        if pane.requested.is_some_and(|key| pane.ready(key)) {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "primary MPR blocked after generation change"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}
