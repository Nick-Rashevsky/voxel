use super::*;
use crate::volume_engine::quality::Upscale;

pub(super) const PARAM_BYTES: usize = 32;

#[repr(u32)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Effect {
    #[default]
    Native = 0,
    Fxaa = 1,
    Easu = 2,
}

pub(super) struct Target {
    pub(super) view: TextureView,
    pub(super) display: [BindGroup; 2],
    params: Buffer,
    input: BindGroup,
    pipeline: RenderPipeline,
}

impl Target {
    fn new(
        device: &Device,
        engine: &Experimental,
        output: &output::Output,
        pipeline: RenderPipeline,
        sampler: &Sampler,
        bounds: &[Buffer; 2],
        extent: &Buffer,
    ) -> Self {
        let s = output.capacity as usize;
        let view = texture(
            device,
            "Voxel postprocessed DVR",
            [s, s, 1],
            TextureDimension::D2,
            TARGET_FORMAT,
            TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        )
        .create_view(&Default::default());
        let params = uniform(device, PARAM_BYTES);
        let input = bind(
            device,
            &pipeline.get_bind_group_layout(0),
            &[
                resource(0, params.as_entire_binding()),
                resource(1, BindingResource::TextureView(&output.view)),
                resource(2, BindingResource::Sampler(sampler)),
            ],
        );
        let display = engine.display_bindings(device, sampler, &view, bounds, extent);
        Self {
            view,
            display,
            params,
            input,
            pipeline,
        }
    }

    pub(super) fn draw(
        &self,
        queue: &Queue,
        encoder: &mut CommandEncoder,
        effect: Effect,
        source: u32,
        side: u32,
        query: Option<&QuerySet>,
    ) {
        let f = (source as f32).to_bits();
        let d = (side as f32).to_bits();
        queue.write_buffer(
            &self.params,
            0,
            bytemuck::cast_slice(&[f, f, d, d, effect as u32, 0, 0, 0]),
        );
        let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
            label: Some("Voxel DVR postprocessing"),
            color_attachments: &[Some(RenderPassColorAttachment {
                view: &self.view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(Color::TRANSPARENT),
                    store: StoreOp::Store,
                },
            })],
            timestamp_writes: query.map(|query_set| RenderPassTimestampWrites {
                query_set,
                beginning_of_pass_write_index: None,
                end_of_pass_write_index: Some(1),
            }),
            ..Default::default()
        });
        pass.set_viewport(0.0, 0.0, side as f32, side as f32, 0.0, 1.0);
        pass.set_scissor_rect(0, 0, side, side);
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.input, &[]);
        pass.draw(0..3, 0..1);
    }
}

impl Renderer {
    pub(super) fn set_post(&mut self, device: &Device, view: Projection, scalar: usize) {
        let desktop = &mut self.desktop;
        let options = desktop.render_quality.post;
        let active = view.style == RenderStyle::Vr;
        let motion = desktop.boost.active || view.interactive;
        desktop.output_display = desktop.output_current;
        desktop.effect = Effect::Native;
        let Some(output) = desktop.output.as_ref() else {
            return;
        };
        let request = active && options.requested();
        let has_post = output.post.is_some();
        let capacity = output.capacity;
        if !request {
            if has_post {
                desktop.output.as_mut().expect("existing output").post = None;
                desktop.output_accounted -= std::mem::take(&mut desktop.post_accounted);
                if let Some(plan) = &mut desktop.volume_plan {
                    plan.bytes.fixed = plan.bytes.fixed.saturating_sub(
                        resolution::bytes(capacity).unwrap_or_default() + PARAM_BYTES,
                    );
                }
            }
            desktop.post_failure = None;
            self.invalidate_composite();
            return;
        }
        let base = desktop.output_base;
        let candidate_scale = if motion || !options.native_when_idle {
            options.upscale
        } else {
            Upscale::Native
        };
        let reading = candidate_scale.side(base);
        let effect = if candidate_scale != Upscale::Native && reading < base {
            Effect::Easu
        } else if options.fxaa {
            Effect::Fxaa
        } else {
            Effect::Native
        };

        if effect != Effect::Native && !has_post && desktop.post_failure.is_none() {
            if let Some(plan) = &desktop.volume_plan
                && let Some(engine) = desktop.controller.active()
                && let Some(bytes) =
                    resolution::bytes(capacity).and_then(|b| b.checked_add(PARAM_BYTES))
            {
                let peak = plan.bytes.peak(scalar).and_then(|b| b.checked_add(bytes));
                if peak.is_some_and(|p| p <= plan.bytes.budget.effective) {
                    let (pipeline, compiled) = engine.post_pipeline(device);
                    let result = pipeline.ok().and_then(|pipeline| {
                        checked(device, || {
                            Target::new(
                                device,
                                engine,
                                output,
                                pipeline,
                                &self.sampler,
                                &self.display_params,
                                &desktop.output_params,
                            )
                        })
                        .ok()
                    });
                    let desktop = &mut self.desktop;
                    desktop.pipeline_compilations += u64::from(compiled);
                    if let Some(post) = result {
                        desktop.output.as_mut().expect("existing output").post = Some(post);
                        desktop
                            .volume_plan
                            .as_mut()
                            .expect("prepared plan")
                            .bytes
                            .fixed += bytes;
                        desktop.post_accounted = bytes;
                        desktop.output_accounted += bytes;
                        desktop.post_allocations += 1;
                    } else {
                        desktop.post_failure = Some("post_allocation_or_pipeline");
                    }
                } else {
                    self.desktop.post_failure = Some("post_memory_budget");
                }
            }
        }
        let desktop = &mut self.desktop;
        if desktop
            .output
            .as_ref()
            .is_some_and(|output| output.post.is_some())
        {
            desktop.effect = effect;
            if effect == Effect::Easu {
                desktop.output_current = desktop.output_current.min(reading);
                desktop.output_display = base;
            }
        }
        self.invalidate_composite();
    }

    fn invalidate_composite(&mut self) {
        let d = &self.desktop;
        if d.output.as_ref().is_some_and(|out| {
            out.drawn != d.output_display
                || out.shading_drawn != d.output_current
                || out.drawn_effect != d.effect
        }) {
            self.rendered = None;
        }
    }
}
