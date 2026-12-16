use eframe::egui::Ui;
use serde_json::{Value, json};

use super::*;
use crate::i18n::tr;

fn local_affine(basis: glam::Mat3) -> Value {
    // Translation would expose DICOM IPP. The local GPU grid shares the
    // centre of source texel (0,0,0), so both exports use a zero origin.
    json!({"basis_columns_mm": basis.to_cols_array_2d(), "origin_mm": [0.0, 0.0, 0.0]})
}

impl Renderer {
    pub(super) fn diagnostic(&self, source_size: Option<[usize; 3]>) -> Value {
        let adapter = self.desktop.adapter.get_info();
        let limits = self.desktop.device.limits();
        let controller = &self.desktop.controller;
        let active = controller.active();
        let counters = controller.counters();
        let scene = self.scene.as_ref();

        let actual = if self.desktop.lost.load(Ordering::Acquire) {
            "unavailable"
        } else if self.desktop.scene_failed {
            "CPU"
        } else if active.is_some() {
            "RE2"
        } else {
            "RE1"
        };
        let frame = self.rendered.filter(|p| p.style != RenderStyle::Surface
            && matches!(actual, "RE1" | "RE2")
            && self.desktop.pass_engine == Some(actual == "RE2"));
        let state = match self.desktop.lost.load(Ordering::Acquire) {
            true => Status::DeviceLost,
            false => controller.status(),
        };
        let plan = self.desktop.volume_plan.as_ref();
        let allocation = plan.map(|plan| plan.bytes);
        let ram = allocation.map_or_else(crate::dicom::memory::system_memory, |a| {
            (a.budget.ram_total, a.budget.ram_available)
        });
        let driver = allocation.map_or(self.desktop.initial_driver_memory, |a| a.budget.driver);
        let architecture = allocation.map_or_else(
            || driver.architecture(adapter.device_type, adapter.backend),
            |a| a.budget.architecture,
        );
        let scalar = scene.map(|scene| scene.bytes).or_else(|| {
            self.upload.as_ref().and_then(|job| {
                job.size
                    .into_iter()
                    .try_fold(job.bytes_per_voxel, usize::checked_mul)
            })
        });
        let mask = scene
            .and_then(|scene| scene.support.as_ref())
            .map_or(0, |view| {
                let size = view.texture().size();
                size.width as usize * size.height as usize * size.depth_or_array_layers as usize
            });
        let target_bytes = self
            .desktop
            .output
            .as_ref()
            .and_then(|out| resolution::bytes(out.capacity));
        let warm = self.desktop.warm_scene.as_ref().map_or(0, |(scene, _)| {
            scene.bytes.saturating_add(scene.support.as_ref().map_or(0, |texture| {
                let r = texture.texture().size();
                r.width as usize * r.height as usize * r.depth_or_array_layers as usize
            }))
        });
        let ess_bytes = active.map_or(0, Experimental::ess_bytes);
        let estimated_bytes = self.fixed_resource_bytes()
            + target_bytes.unwrap_or_default()
            + self.desktop.post_accounted
            + ess_bytes
            + warm
            + active.and_then(Experimental::counters).map_or(0, |b| b.size() as usize)
            + 16
            + mask
            + scalar.unwrap_or_default()
            + self
                .mesh
                .as_ref()
                .map_or(0, |(_, buffer)| buffer.size() as usize)
            - if active.is_none() {
                re2::TABLE_BYTES + re2::UNIFORM_BYTES
            } else {
                0
            };
        let grid = plan.and_then(|plan| plan.grid.as_ref());
        let grid_error = grid.and_then(|grid| grid.as_ref().err());
        let layout_error = matches!(state, Status::Fallback(Failure::UnsupportedTextureLayout));
        let grid_status = if grid_error.is_some() || layout_error {
            "invalid"
        } else if grid.is_some() {
            "valid"
        } else {
            "not_evaluated"
        };
        let grid_failure = grid_error
            .map(|error| format!("{error:?}"))
            .or_else(|| layout_error.then(|| "UnsupportedTextureLayout".to_owned()));
        let grid = grid.and_then(|grid| grid.as_ref().ok());
        let source_dimensions = plan.map(|plan| plan.source_size).or(source_size);
        let gpu_dimensions = plan.and_then(|plan| plan.gpu_size);
        let source_affine = plan.map(|plan| local_affine(plan.source_basis));
        let source_spacing = plan.and_then(|plan| {
            let spacing = plan
                .source_basis
                .to_cols_array_2d()
                .map(|column| Vec3::from_array(column).length());
            spacing
                .iter()
                .all(|mm| mm.is_finite() && *mm > 0.0)
                .then_some(spacing)
        });
        let lod = plan.and_then(|plan| plan.lod);
        let downsample = source_dimensions
            .zip(gpu_dimensions)
            .and_then(|(source, gpu)| re2::resampling_stride(source, gpu).ok())
            .map(|stride| stride.to_array());
        let downsample = lod.map(|plan| [1.0, 1.0, plan.ratio() as f32]).or(downsample);
        let mut report = json!({
            "schema": 5,
            "active_engine": actual,
            "state": format!("{state:?}"),
            "fallback": match state { Status::Fallback(reason) => Some(format!("{reason:?}")), _ => None },
            "device_generation": controller.device_generation(),
            "adapter": adapter.name,
            "device_type": format!("{:?}", adapter.device_type),
            "backend": format!("{:?}", adapter.backend),
            "driver": adapter.driver,
            "driver_info": adapter.driver_info,
            "device_features": format!("{:?}", self.desktop.device.features()),
            "max_texture_3d": limits.max_texture_dimension_3d,
            "max_buffer_bytes": limits.max_buffer_size,
            "sampled_textures_per_stage": limits.max_sampled_textures_per_shader_stage,
            "scalar_format": scene.map(|scene| format!("{:?}",scene.voxels.texture().format())),
            "ess_requested": self.desktop.render_quality.ess,
            "ess": active.map(Experimental::ess_report),

            "sampling": active.map(|engine| format!("{:?}",engine.sampling())),
            "gradient": active.map(|_| format!("{:?}",self.desktop.gradient)),
            "lighting": active.map(|_| format!("{:?}",self.desktop.lighting.mode)),
            "light_source": active.and(self.desktop.lighting.direction).map(|v| v.to_array()),
            "full_ray": active.map(Experimental::full_ray),
            "quality": frame.map(|p| p.profile.label()),
            "interactive": frame.map(|p| p.interactive),
            "ray_step_limit": 1920,
            "lod_requested": self.desktop.render_quality.lod,
            "volume_lod": lod.map(|p| json!({
                "method": format!("{:?}",p.pool), "source_layers": p.source_layers, "derived_layers": p.layers,
                "requested_spacing_mm": p.requested_mm, "actual_spacing_mm": p.actual_mm, "hybrid_weight_percent": p.hybrid,
                "retained_source_geometry": true,
            })),
            "lod_native_fallback": lod.is_none() && self.desktop.lod_rejected.is_some_and(|(generation, _)|
                self.desktop.draw_generation == Some(generation)),
            "scene_scalar_bytes": scalar,
            "estimated_explicit_gpu_bytes": estimated_bytes,
            "volume_uploads": counters.uploads,
            "initializations": counters.initializations,
            "switches": counters.switches,
            "cancelled_preparations": counters.cancelled,
            "last_re2_preparation_ms": self.desktop.prepare_ms,
            "last_upload_wall_ms": self.profile.map(|m| m.load_ms),
            "last_cpu_prepare_ms": self.profile.map(|m| m.encode_ms),
            "last_sampled_gpu_pass_ms": self.pass_gpu_ms(),
        });
        let grid_fields = json!({
            "source_dimensions": source_dimensions,
            "gpu_dimensions": gpu_dimensions,
            "downsampling_factors": downsample,
            "source_voxel_spacing_mm": source_spacing,
            "gpu_voxel_spacing_mm": grid.map(|grid| grid.spacing.to_array()),
            "source_affine": source_affine,
            "gpu_affine": grid.map(|grid| local_affine(grid.index_to_mm)),
            "grid_validation_status": grid_status,
            "grid_validation_failure_reason": grid_failure,
            "grid_validation_failure_details": (grid_status == "invalid").then(|| json!({
                "source_dimensions": source_dimensions, "gpu_dimensions": gpu_dimensions,
                "downsampling_factors": downsample, "source_voxel_spacing_mm": source_spacing,
                "scalar_format": scene.map(|scene| format!("{:?}",scene.voxels.texture().format())),
            })) ,
        });
        let memory_fields = json!({
            "memory_architecture": architecture,
            "memory_budget_mode": "native",
            "simulated_memory_limit_bytes": self.desktop.benchmark_memory_limit,
            "memory_telemetry_source": driver.source,
            "driver_reservation_bytes": driver.reservation,
            "driver_available_reservation_bytes": driver.available_reservation,
            "reported_host_visible_bytes": driver.host_visible,
            "reported_local_heap_bytes": driver.local_heap,
            "reported_host_budget_bytes": driver.host_budget,
            "reported_host_usage_bytes": driver.host_usage,
            "memory_budget_source": allocation.map(|a| a.budget.source),
            "system_ram_total_bytes": ram.0,
            "system_ram_available_bytes": ram.1,
            "reported_dedicated_memory_bytes": driver.dedicated,
            "reported_shared_memory_bytes": driver.shared,
            "reported_gpu_budget_bytes": driver.budget,
            "vulkan_optimal_3d_memory_type_bits": driver.texture_memory_type_bits,
            "vulkan_optimal_3d_requirements_bytes": driver.texture_requirements_bytes,
            "vulkan_compatible_planning_heap": driver.texture_heap,
            "reported_gpu_usage_bytes": driver.usage,
            "effective_gpu_budget_bytes": allocation.map(|a| a.budget.effective),
            "target_gpu_budget_bytes": allocation.map(|a| a.budget.target),
            "scalar_budget_bytes": allocation.map(|a| a.scalar().unwrap_or_default()),
            "volume_allocation_failed": self.desktop.scene_failed,
            "actual_allocation_failures": self.desktop.allocation_failures,
            "allocation_retries": self.desktop.retry_count,
            "recovery_scalar_limit_bytes": self.desktop.retry_scalar_limit,
            "estimated_persistent_gpu_bytes": estimated_bytes,
            "estimated_warm_gpu_bytes": warm,
            "memory_governor_gpu": self.desktop.governor.report(),
            "allocation_telemetry_unavailable": {
                "physical_local_heap": driver.dedicated.is_none(),
                "driver_budget": driver.budget.is_none(),
                "driver_usage": driver.usage.is_none(),
                "host_budget": driver.host_budget.is_none(),
                "ram_available": ram.1.is_none(),
            },
            "estimated_planned_persistent_gpu_bytes": allocation.zip(scalar).and_then(|(a, bytes)| a.persistent(bytes)),
            "estimated_peak_gpu_bytes": allocation.zip(scalar).and_then(|(a, bytes)| a.peak(bytes)),
            "estimated_upload_staging_bytes": allocation.map(|a| a.staging),
            "estimated_source_cpu_scalar_bytes": allocation.and_then(|a| a.source_cpu),
            "memory_budget_limiting_reason": allocation.and_then(|a| {
                a.budget.limiting_reason.or_else(|| {
                    plan.filter(|p| p.gpu_size.is_none()).map(|_| "resource_or_texture_limits")
                })
            }),
        });
        let d = &self.desktop;
        let output = d
            .output
            .as_ref()
            .filter(|out| active.is_some() && out.drawn > 0);
        let final_side = frame.map(|p| self.rendered_target(p).1);
        let pass_side = frame.and_then(|_| output.map(|o| o.shading_drawn).or(final_side));
        let steps = frame.and(d.ray_step);
        report["projection_inputs"] = frame.map_or(Value::Null, |p| json!({
            "lut": p.transfer.preset, "opacity": p.transfer.opacity, "shift": p.transfer.shift,
            "curve": p.transfer.curve, "window": [p.window.center, p.window.width],
            "yaw": p.camera.yaw, "pitch": p.camera.pitch, "zoom": p.camera.zoom, "pan": p.camera.pan,
            "crop": [p.crop.low.to_array(), p.crop.high.to_array()],
            "profile": p.profile.label(), "step_factor": p.step_factor,
            "brightness": p.brightness, "contrast": p.contrast, "smoothing": p.smoothing,
        }));
        let settings = d.render_quality;
        let re2_history = actual == "RE2" && d.pass_engine == Some(true);
        let history_last = re2_history.then(|| d.history.values.back().map(|(ms, _)| *ms)).flatten();
        let span = d
            .history
            .values
            .back()
            .zip(d.history.values.front())
            .map(|((_, last), (_, first))| last.saturating_duration_since(*first).as_secs_f64());
        let update_rate = span
            .filter(|&seconds| seconds > 0.0 && d.history.values.len() > 1)
            .map(|seconds| (d.history.values.len() - 1) as f64 / seconds);
        let output_fields = json!({
            "requested_render_resolution": settings.resolution,
            "effective_base_render_resolution": output.map(|_| [d.output_base; 2]),
            "current_render_resolution": final_side.map(|n| [n; 2]),
            "allocated_re2_target_side": d.output.as_ref().map(|out| out.capacity),
            "viewport_dimensions": output.map(|_| [d.viewport_side; 2]),
            "viewport_scale_factor": output.map(|_| d.viewport_scale),
            "rendered_ray_count_upper_bound": pass_side.map(|n| u64::from(n).pow(2)),
            "render_resolution_limiting_reason": output.and(d.output_limit),
            "render_target_bytes": target_bytes,
            "intermediate_target_bytes": d.post_accounted,
            "postprocess_requested": settings.post,
            "postprocess_active": output.map(|o| o.drawn_effect),
            "postprocess_fallback": output.and(d.post_failure),
            "postprocess_target_allocations": d.post_allocations,
            "dvr_pass_resolution": pass_side.map(|n| [n; 2]),
            "render_target_reallocation_count": d.output_allocations,
            "pipeline_compilations": d.pipeline_compilations,
            "last_render_target_transition_peak_bytes": d.last_target_transition_peak,
        });
        let [presentation_rate, presented_updates] = d.presentations.lock()
            .map_or([None; 2], |samples| samples.rates());
        let timing_fields = json!({
            "last_gpu_pass_ms": self.pass_gpu_ms(),
            "last_submit_completion_wall_ms": (!d.history.gpu).then_some(history_last).flatten(),
            "rolling_median_gpu_pass_ms": (re2_history && d.history.gpu).then(|| d.history.percentile(50)).flatten(),
            "rolling_p95_gpu_pass_ms": (re2_history && d.history.gpu).then(|| d.history.percentile(95)).flatten(),
            "actual_render_update_rate": re2_history.then_some(update_rate).flatten(),
            "frame_presentation_rate": presentation_rate,
            "unique_presented_update_rate": presented_updates,
            "cached_frame_presentations": d.cached_presentations.load(Ordering::Relaxed),
            "rendered_frame_count": d.rendered_frames,
            "completed_unique_render_updates": d.completed_frames,
            "last_interactive_session": re2_history.then_some(&d.motion.last),
            "dropped_or_cancelled_render_requests": d.dropped_frames,
            "deferred_render_requests": d.deferred_frames,
            "timing_source": history_last.map(|_| if d.history.gpu { "gpu_timestamp" } else { "submit_completion_wall" }),
        });
        let adaptation_fields = json!({
            "dynamic_boost_enabled": settings.boost,
            "dynamic_boost_active": re2_history && d.boost.active,
            "dynamic_boost_scale": output.map(|o| f64::from(o.drawn) / f64::from(d.output_base.max(1))),
            "dynamic_boost_target_fps": settings.boost_fps,
            "dynamic_boost_min_scale": 0.5,
            "dynamic_boost_transition_count": d.boost.transitions,
            "idle_restore_pending": d.boost.active && output.is_some_and(|o| o.drawn < d.output_base),
            "last_quality_restore_ms": d.boost.restore_ms,
            "adaptive_quality_enabled": settings.adaptive,
            "adaptive_quality_target_fps": settings.adaptive_fps,
            "adaptive_quality_state": if !settings.adaptive { "off" }
                else if d.adaptive.pending_volume.is_some() { "volume_pending" }
                else if d.adaptive.reached == Some(false) { "target_unmet" }
                else if d.adaptive.reached == Some(true) { "target_met" }
                else { "observing" },
            "adaptive_quality_reason": d.adaptive.reason,
            "adaptive_quality_observation_count": d.adaptive.observations,
            "adaptive_quality_transition_count": d.adaptive.transitions,
            "performance_target_reached": d.adaptive.reached,
            "performance_volume_downsampling_allowed": settings.performance_volume,
            "performance_volume_tier": d.adaptive.volume_tier,
            "requested_ray_step_mm": steps.map(|step| step[0]),
            "base_ray_step_mm": steps.map(|step| step[1]),
            "current_ray_step_mm": steps.map(|step| step[1]),
            "ray_step_statistic": "base_before_per_ray_budget",
            "step_limit_source": frame.map(|p| if p.style == RenderStyle::Vr {
                "max(requested, clipped_length_mm / 1919)"
            } else { "projection_spacing_and_diagonal" }),
            "requested_quality_profile": d.render_quality.preset,
            "resolved_pass_quality": d.applied_quality,
        });
        let fields = report.as_object_mut().expect("diagnostic object");
        for group in [
            grid_fields,
            memory_fields,
            output_fields,
            timing_fields,
            adaptation_fields,
        ] {
            if let Value::Object(group) = group {
                fields.extend(group);
            }
        }
        report
    }

    pub(crate) fn render_inspector(
        ui: &mut Ui,
        state: Option<&RenderState>,
        source_size: Option<[usize; 3]>,
        preferred: &str,
        fallback_status: &str,
        backend: Value,
        residency: Value,
    ) {
        let mut report = state.and_then(|state| {
            let guard = state.renderer.read();
            guard.callback_resources.get::<Self>().map(|r| r.diagnostic(source_size))
        }).unwrap_or_else(|| json!({"schema":5,"active_engine":fallback_status}));
        report["requested_engine"] = json!(preferred);
        report["viewer_state"] = json!(fallback_status);
        report["viewer_memory"] = residency;
        if let (Some(report), Value::Object(backend)) = (report.as_object_mut(), backend) {
            report.extend(backend);
        }
        let text = serde_json::to_string_pretty(&report).unwrap_or_default();
        if ui
            .button(tr("Копировать диагностику", "Copy diagnostics"))
            .clicked()
        {
            ui.ctx().copy_text(text.clone());
        }
        ui.small(tr(
            "Параметры качества находятся в разделе 3D. Расход памяти показан отдельно от оценок ресурсов.",
            "Adjust quality in 3D Visualization. Driver memory and resource estimates are reported separately.",
        ));
        ui.monospace(text);
    }
}
