use super::*;

pub(super) struct Output {
    pub(super) view: TextureView,
    pub(super) display: [BindGroup; 2],
    pub(super) capacity: u32,
    pub(super) pipeline: u64,
    pub(super) drawn: u32,
    pub(super) shading_drawn: u32,
    pub(super) drawn_effect: post::Effect,
    pub(super) post: Option<post::Target>,
}

impl Output {
    pub(super) fn final_view(&self) -> &TextureView {
        match (&self.post, self.drawn_effect) {
            (Some(post), effect) if effect != post::Effect::Native => &post.view,
            _ => &self.view,
        }
    }

    pub(super) fn final_display(&self) -> &[BindGroup; 2] {
        match (&self.post, self.drawn_effect) {
            (Some(post), effect) if effect != post::Effect::Native => &post.display,
            _ => &self.display,
        }
    }
}

impl Renderer {
    pub(super) fn set_output(&mut self, device: &Device, native_side: u32, scalar: usize) {
        const PARAMETERS: usize = 16;
        let desktop = &mut self.desktop;
        let Some(engine) = desktop.controller.active() else {
            return;
        };
        let Some(plan) = &mut desktop.volume_plan else {
            return;
        };
        let requested = desktop.render_quality.resolution.pixels(native_side);
        let limit = device.limits().max_texture_dimension_2d;
        let old = desktop.output.as_ref().map_or(0, |output| output.capacity);
        let old_bytes = resolution::bytes(old).unwrap_or_default();
        let old_total = old_bytes.saturating_add(desktop.post_accounted);
        let without_output = plan.bytes.fixed.saturating_sub(desktop.output_accounted);
        let bytes = memory::Allocation {
            fixed: without_output,
            ..plan.bytes
        };
        let room = bytes
            .peak(scalar)
            .map_or(0, |peak| bytes.budget.effective.saturating_sub(peak))
            .saturating_sub(PARAMETERS);
        let capacity = resolution::maximum_side(requested, limit, room);
        // Keep the old image if a larger allocation cannot coexist with
        // the texture already referenced by queued paint work.
        let replacement =
            resolution::maximum_side(requested, limit, room.saturating_sub(old_total));
        let effective = if capacity <= old {
            capacity
        } else {
            old.max(replacement)
        };
        desktop.output_limit = if effective < requested {
            Some(if requested > limit {
                "device_texture_limit"
            } else {
                "render_target_budget"
            })
        } else {
            None
        };
        desktop.output_base = desktop.adaptive.base_side(effective, requested);
        desktop.output_current = desktop
            .adaptive
            .interactive_side(desktop.output_base, desktop.boost.tier);
        if effective == 0 {
            desktop.controller.fail_active(Failure::Budget);
            self.rendered = None;
            return;
        }
        let serial = desktop.controller.counters().initializations;
        if effective > old
            || desktop
                .output
                .as_ref()
                .is_some_and(|o| o.pipeline != serial)
        {
            let allocation = checked(device, || {
                let capacity = if effective > old {
                    let growth = effective.checked_next_power_of_two().unwrap_or(effective);
                    resolution::maximum_side(growth, limit, room.saturating_sub(old_total))
                } else {
                    old
                };
                let view = if capacity == old {
                    desktop
                        .output
                        .as_ref()
                        .expect("existing output")
                        .view
                        .clone()
                } else {
                    texture(
                        device,
                        "Voxel RE2 offscreen",
                        [capacity as usize, capacity as usize, 1],
                        TextureDimension::D2,
                        TARGET_FORMAT,
                        TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
                    )
                    .create_view(&Default::default())
                };
                let display = engine.display_bindings(
                    device,
                    &self.sampler,
                    &view,
                    &self.display_params,
                    &desktop.output_params,
                );
                Output {
                    view,
                    display,
                    capacity,
                    pipeline: serial,
                    drawn: 0,
                    shading_drawn: 0,
                    drawn_effect: Default::default(),
                    post: None,
                }
            });
            match allocation {
                Ok(output) => {
                    desktop.post_accounted = 0;
                    desktop.post_failure = None;
                    if effective > old {
                        desktop.output_allocations += 1;
                        desktop.last_target_transition_peak = bytes
                            .peak(scalar)
                            .and_then(|peak| peak.checked_add(old_total))
                            .and_then(|peak| peak.checked_add(resolution::bytes(output.capacity)?))
                            .and_then(|peak| peak.checked_add(PARAMETERS));
                    }
                    desktop.output_accounted = resolution::bytes(output.capacity)
                        .unwrap_or_default()
                        .saturating_add(PARAMETERS);
                    plan.bytes.fixed = without_output.saturating_add(desktop.output_accounted);
                    desktop.output = Some(output);
                    self.rendered = None;
                }
                Err(_) => {
                    desktop.output_limit = Some("render_target_allocation_failed");
                    desktop.controller.fail_active(Failure::Resource);
                    self.rendered = None;
                }
            }
        }
    }
}
