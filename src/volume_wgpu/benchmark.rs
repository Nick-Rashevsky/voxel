use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;

use serde::Serialize;
use serde_json::{Value, json};

use super::*;
use crate::{
    dicom::memory::available_memory,
    lut::{Curve, Preset, Transfer},
    volume::{Camera, Crop, Geometry, VoxelPlane, Window},
};

use crate::volume_engine::{
    backend::{Api, Session},
    resolution::Resolution,
};

const BASELINE: &str = "PUBLIC-BETA-PREP";
const SEED: u32 = 0xC070_2026;
const ALL: &[char] = &[
    'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'P', 'Q', 'T', 'X', 'Y',
];

#[derive(Debug, Serialize)]
struct Config {
    #[serde(skip)]
    output: PathBuf,
    scenarios: Vec<char>,
    frames: u32,
    warmup: u32,
    cycles: u32,
    quality: Profile,
    simulated_memory_mib: Option<u32>,
    legacy_scalar_limit_mib: Option<u32>,
    render: RenderQuality,
    viewport_side: u32,
    ess_brick: usize,
    signature: bool,
    image: bool,
    matched: bool,
    lut: Preset,
    wbvr: Option<[f32; 2]>,
    smoothing: Option<f32>,
    step: Option<f32>,
    measure_ess: bool,
    cache_check: bool,
    motion_frames: u32,
    gpu_backend: Option<Api>,
    safe_mode: bool,
}

impl Config {
    fn parse(args: Vec<OsString>) -> Result<Self> {
        let mut args = args.into_iter();
        let mut config = Self {
            output: args.next().context(
                "usage: --re2-benchmark OUTPUT [--scenario smoke|all|A..K] [--frames N] [--warmup N] [--cycles N] [--quality basic|advanced] [--memory-mib N | --legacy-scalar-mib 112|224] [--resolution 256|512|768|1024|1536|2048|native] [--viewport N] [--boost on|off] [--adaptive on|off] [--motion N] [--gpu-backend=API] [--ess auto|on|off] [--ess-brick 4|8|16|32] [--signature] [--image] [--matched] [--lut bone|tissue|vessels|lung|gray|ct-bone|highest-density] [--wbvr WW WL] [--preset auto|performance|balanced|high|ultra] [--smoothing 0..1] [--step 0.5..2.5] [--fxaa on|off] [--upscale native|uq|quality|balanced|performance] [--native-when-idle on|off] [--ess-counters] [--cache-check] [--z-lod native|1x|2x|3x|MM] [--pool average|max|min|hybrid] [--hybrid 0..100] [--ray-jitter on|off] [--safe-mode]"
            )?.into(),
            scenarios: vec!['S'],
            frames: 12,
            warmup: 3,
            cycles: 1,
            quality: Profile::Basic,
            simulated_memory_mib: None,
            legacy_scalar_limit_mib: None,
            render: RenderQuality::default(),
            viewport_side: 512,
            ess_brick: re2::ess::DEFAULT_BRICK,
            signature: false,
            image: false,
            matched: false,
            lut: Preset::Bone,
            wbvr: None,
            smoothing: None,
            step: None,
            measure_ess: false,
            cache_check: false,
            motion_frames: 8,
            gpu_backend: None,
            safe_mode: false,
        };
        while let Some(key) = args.next() {
            if key == "--ess-counters" {
                config.measure_ess = true;
                continue;
            }
            if key == "--matched" {
                config.matched = true;
                continue;
            }
            if key == "--image" {
                config.image = true;
                config.signature = true;
                continue;
            }
            if key == "--signature" {
                config.signature = true;
                continue;
            }
            if key == "--cache-check" {
                config.cache_check = true;
                continue;
            }
            if key == "--safe-mode" {
                config.safe_mode = true;
                continue;
            }
            if let Some(api) = key
                .to_str()
                .and_then(|arg| arg.strip_prefix("--gpu-backend="))
            {
                config.gpu_backend = Some(Api::parse(api).context("unknown graphics API")?);
                continue;
            }
            let value = args.next().context("missing benchmark option value")?;
            let value = value.to_str().context("benchmark option must be UTF-8")?;
            match key.to_str() {
                Some("--scenario") => {
                    config.scenarios = match value {
                        "smoke" => vec!['S'],
                        "all" => ALL.to_vec(),
                        _ => {
                            let mut chars = value.chars();
                            let selected = chars
                                .next()
                                .filter(|c| ALL.contains(c))
                                .context("unknown scenario")?;
                            ensure!(chars.next().is_none(), "unknown scenario");
                            vec![selected]
                        }
                    }
                }
                Some("--z-lod") => config.render.lod.mode = match value {
                    "native" => lod::Mode::Native,
                    "1x" => lod::Mode::Median1,
                    "2x" => lod::Mode::Median2,
                    "3x" => lod::Mode::Median3,
                    _ => {
                        config.render.lod.custom_mm = value.parse()?;
                        ensure!((0.05..=30.0).contains(&config.render.lod.custom_mm), "invalid custom Z spacing");
                        lod::Mode::Custom
                    }
                },
                Some("--pool") => config.render.lod.pool = match value {
                    "average" => lod::Pool::Average,
                    "max" => lod::Pool::Maximum,
                    "min" => lod::Pool::Minimum,
                    "hybrid" => lod::Pool::Hybrid,
                    _ => bail!("expected average, max, min, or hybrid"),
                },
                Some("--hybrid") => {
                    config.render.lod.hybrid = value.parse()?;
                    ensure!(config.render.lod.hybrid <= 100, "hybrid weight must be 0–100");
                }
                Some("--ray-jitter") => config.render.lod.jitter = on_off(value)?,
                Some("--frames") => config.frames = value.parse()?,
                Some("--warmup") => config.warmup = value.parse()?,
                Some("--cycles") => config.cycles = value.parse()?,
                Some("--memory-mib") => {
                    let mib = value.parse()?;
                    ensure!((1..=32768).contains(&mib), "invalid memory budget");
                    config.simulated_memory_mib = Some(mib);
                }
                Some("--legacy-scalar-mib") => {
                    ensure!(
                        matches!(value, "112" | "224"),
                        "legacy scalar reference must be 112 or 224 MiB"
                    );
                    config.legacy_scalar_limit_mib = Some(value.parse()?);
                }
                Some("--resolution") => {
                    config.render.resolution = match value {
                        "256" => Resolution::P256,
                        "512" => Resolution::P512,
                        "768" => Resolution::P768,
                        "1024" => Resolution::P1024,
                        "1536" => Resolution::P1536,
                        "2048" => Resolution::P2048,
                        "native" => Resolution::Native,
                        _ => bail!("invalid render resolution"),
                    };
                }
                Some("--viewport") => config.viewport_side = value.parse()?,
                Some("--motion") => config.motion_frames = value.parse()?,
                Some("--ess") => {
                    config.render.ess = match value {
                        "auto" => re2::ess::EssMode::Automatic,
                        "on" => re2::ess::EssMode::On,
                        "off" => re2::ess::EssMode::Off,
                        _ => bail!("expected auto, on, or off"),
                    }
                }
                Some("--preset") => {
                    use crate::volume_engine::quality::Preset;
                    config.render.select_preset(match value {
                        "auto" => Preset::Auto, "fast" | "performance" => Preset::Fast, "balanced" => Preset::Balanced,
                        "high" => Preset::High, "ultra" => Preset::Ultra, _ => bail!("unknown quality preset"),
                    });
                }
                Some("--wbvr") => {
                    ensure!(std::env::var("VOXEL_DEVELOPER").as_deref() == Ok("1"),
                        "WBVR requires VOXEL_DEVELOPER=1");
                    let width: f32 = value.parse()?;
                    let level: f32 = args.next().and_then(|v| v.into_string().ok())
                        .context("missing WBVR level")?.parse()?;
                    ensure!((1.0..=131072.0).contains(&width) && (-65536.0..=65536.0).contains(&level),
                        "invalid WBVR window");
                    config.wbvr = Some([width, level]);
                }
                Some("--lut") => config.lut = match value {
                    "bone" => Preset::Bone, "tissue" => Preset::Tissue, "vessels" => Preset::Vessels,
                    "lung" => Preset::Lung, "gray" => Preset::Gray,
                    "ct-bone" => Preset::CtBone, "highest-density" => Preset::HighestDensity,
                    _ => bail!("unknown visual LUT"),
                },
                Some("--smoothing") => {
                    let value = value.parse()?;
                    ensure!((0.0..=1.0).contains(&value), "invalid volume smoothing");
                    config.smoothing = Some(value);
                }
                Some("--step") => {
                    let value = value.parse()?;
                    ensure!((0.5..=2.5).contains(&value), "invalid step multiplier");
                    config.step = Some(value);
                }
                Some("--fxaa") => config.render.post.fxaa = on_off(value)?,
                Some("--native-when-idle") => config.render.post.native_when_idle = on_off(value)?,
                Some("--upscale") => {
                    use crate::volume_engine::quality::Upscale;
                    config.render.post.upscale = match value {
                        "native" => Upscale::Native, "uq" => Upscale::UltraQuality,
                        "quality" => Upscale::Quality, "balanced" => Upscale::Balanced,
                        "performance" => Upscale::Performance, _ => bail!("unknown upscaler"),
                    };
                }
                Some("--ess-brick") => {
                    let edge = value.parse()?;
                    ensure!([4, 8, 16, 32].contains(&edge), "invalid brick edge");
                    config.ess_brick = edge;
                }
                Some("--boost") => config.render.boost = on_off(value)?,
                Some("--adaptive") => config.render.adaptive = on_off(value)?,
                Some("--performance-volume") => config.render.performance_volume = on_off(value)?,
                Some("--gpu-backend") => {
                    config.gpu_backend = Some(Api::parse(value).context("unknown graphics API")?)
                }
                Some("--quality") => {
                    config.quality = match value {
                        "basic" => Profile::Basic,
                        "advanced" => Profile::Advanced,
                        _ => bail!("unknown quality"),
                    }
                }
                _ => bail!("unknown benchmark option"),
            }
        }
        ensure!(
            (1..=600).contains(&config.frames)
                && config.warmup <= 60
                && (1..=30).contains(&config.cycles),
            "benchmark bounds: frames 1–600, warmup 0–60, cycles 1–30"
        );
        ensure!(
            config.legacy_scalar_limit_mib.is_none() || config.simulated_memory_mib.is_none(),
            "choose either the memory budget or the legacy scalar reference"
        );
        ensure!(
            (1..=4096).contains(&config.viewport_side) && config.motion_frames <= 300,
            "benchmark bounds: viewport 1–4096, motion 0–300"
        );
        if config.matched {
            // Compare native DVR passes, with a single projection shared by both engines.
            config.render.resolution = Resolution::Native;
            config.render.boost = false;
            config.render.adaptive = false;
            config.render.performance_volume = false;
            config.render.post = Default::default();
            config.render.lod = Default::default();
        }
        Ok(config)
    }

    fn cancelled(&self) -> bool {
        self.output.join("cancel").is_file()
    }
}

fn on_off(value: &str) -> Result<bool> {
    match value {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => bail!("expected on or off"),
    }
}

#[derive(Serialize)]
struct Scenario {
    id: char,
    dimensions: [usize; 3],
    spacing_mm: [f32; 3],
    shear_x_mm_per_slice: f32,
}

impl Scenario {
    fn new(id: char) -> Self {
        Self {
            id,
            dimensions: match id {
                'S' => [48, 40, 32],
                'T' => [48, 40, 33],
                'X' => [512, 512, 551],
                'Y' => [512, 512, 207],
                'B' => [256; 3],
                'C' => [512; 3],
                'D' => [512, 512, 1000],
                'I' => [512, 512, 584],
                'J' => [512, 512, 551],
                'K' => [512, 512, 207],
                _ => [128; 3],
            },
            spacing_mm: if matches!(id, 'T' | 'X') {
                [0.471, 0.471, 0.300]
            } else if id == 'Y' {
                [0.471, 0.471, 0.800]
            } else if matches!(id, 'E' | 'F' | 'I' | 'J' | 'K') {
                [0.6, 0.9, 2.0]
            } else {
                [1.0; 3]
            },
            shear_x_mm_per_slice: if matches!(id, 'F' | 'I' | 'J' | 'K') {
                0.25
            } else {
                0.0
            },
        }
    }

    fn make_volume(&self, cancelled: impl Fn() -> bool) -> Result<Option<Volume>> {
        let [w, h, d] = self.dimensions;
        let [sx, sy, sz] = self.spacing_mm;
        let axis = |i, n| (i as f32 + 0.5) * 2.0 / n as f32 - 1.0;
        let mut slices = Vec::with_capacity(d);
        for z in 0..d {
            if cancelled() {
                return Ok(None);
            }
            let pz = axis(z, d);
            let mut values = Vec::new();
            values.try_reserve_exact(w.checked_mul(h).context("invalid plane size")?)?;
            for y in 0..h {
                let py = axis(y, h);
                for x in 0..w {
                    let px = axis(x, w);
                    let noise = ((x as u32).wrapping_mul(73856093)
                        ^ (y as u32).wrapping_mul(19349663)
                        ^ (z as u32).wrapping_mul(83492791)
                        ^ SEED)
                        % 17;
                    let radius = px * px + py * py + pz * pz;
                    let scalar = if self.id == 'P' {
                        if radius < 0.045 || (px.abs() < 0.018 && (py - 0.31).abs() < 0.016) {
                            1150.0 + noise as f32
                        } else {
                            -1024.0
                        }
                    } else if self.id == 'Q' {
                        680.0 + 300.0 * (px + py + 0.2 * pz).abs() + noise as f32
                    } else if matches!(self.id, 'H' | 'I' | 'J' | 'K' | 'T' | 'X' | 'Y')
                        && (z == d / 2 || radius > 0.8)
                    {
                        -2048.0
                    } else if self.id == 'G'
                        && (x.abs_diff(w / 2) < 1
                            || (x.abs_diff(w / 3) < 2 && z.abs_diff(d / 2) < 2))
                    {
                        1100.0
                    } else if matches!(self.id, 'T' | 'X' | 'Y') {
                        let plate = (pz - 0.2 * px).abs() < 2.0 / d as f32
                            && px.abs() < 0.65 && py.abs() < 0.55
                            && (px - 0.25).abs() + (py - 0.25).abs() > 0.12;
                        let pair = (z.abs_diff(d / 4) <= 1 || z.abs_diff((d / 4 + 4).min(d - 1)) <= 1)
                            && (px - 0.1).abs() < 0.22 && py.abs() < 0.3;
                        let tube = (px + 0.25 + 0.08 * pz).hypot(py - 0.22) < 0.065;
                        let sphere = (px + 0.2).powi(2) + (py + 0.3).powi(2) + (pz - 0.1).powi(2) < 0.105;
                        if plate || pair || tube { 1200.0 }
                        else if sphere { 630.0 }
                        else if radius < 0.61 && noise == 0 && x % 9 == 0 { 1800.0 }
                        else { -1024.0 }
                    } else if radius < 0.45 {
                        85.0 + 420.0 * (0.45 - radius) + noise as f32
                    } else if radius < 0.68 {
                        600.0 + 180.0 * px + noise as f32
                    } else {
                        -1024.0
                    };
                    values.push(scalar);
                }
            }
            slices.push((
                Geometry {
                    origin: Vec3::new(z as f32 * self.shear_x_mm_per_slice, 0.0, z as f32 * sz),
                    column: Vec3::X,
                    row: Vec3::Y,
                    spacing: [sx, sy],
                },
                VoxelPlane {
                    values: values.into(),
                    hu: true,
                    padding: (matches!(self.id, 'H' | 'I' | 'J' | 'K' | 'T' | 'X' | 'Y')).then_some([-2048.0; 2]),
                },
            ));
        }
        let delta = Volume::order_slices([w, h], &mut slices)?;
        let origin = slices[0].0;
        Ok(Some(Volume::from_ordered_slices(
            [w, h],
            origin,
            delta,
            slices.into_iter().map(|(_, plane)| plane).collect(),
            -1024.0,
            500.0,
        )))
    }

    fn check_budget(&self, caps: Capabilities, legacy_scalar_limit_mib: Option<u32>) -> Result<()> {
        let bytes = if matches!(self.id, 'H' | 'I' | 'J' | 'K' | 'T' | 'X' | 'Y') {
            4
        } else {
            2
        };
        let mut upper = caps;
        upper.budget = legacy_scalar_limit_mib.map_or(usize::MAX, |mib| mib as usize * memory::MIB);
        let planned = upper
            .texture_size(self.dimensions, bytes)
            .context("GPU texture limits or budget")?;
        let source = self
            .dimensions
            .into_iter()
            .try_fold(size_of::<f32>(), usize::checked_mul)
            .context("CPU size overflow")?;
        // A single Vec-to-Arc slice conversion overlaps its backing allocation
        // with that slice, while order_slices only moves the Arc handles.
        let plane = self.dimensions[0]
            .checked_mul(self.dimensions[1])
            .and_then(|pixels| pixels.checked_mul(size_of::<f32>()))
            .context("CPU plane size overflow")?;
        let scalar = planned
            .into_iter()
            .try_fold(bytes, usize::checked_mul)
            .context("GPU size overflow")?;
        let peak = source
            .checked_add(plane)
            .and_then(|b| b.checked_add(scalar))
            .and_then(|b| b.checked_add(64 * memory::MIB))
            .context("memory estimate overflow")?;

        ensure!(
            available_memory().map_or(peak <= 128 * 1024 * 1024, |available| peak <= available / 2),
            "insufficient available system memory for estimated peak of {peak} bytes"
        );
        Ok(())
    }
}

#[derive(Serialize)]
struct Run {
    scenario: char,
    cycle: u32,
    engine: &'static str,
    status: &'static str,
    reason: Option<String>,
    viewport: Option<[u32; 2]>,
    generation_ms: Option<f64>,
    first_submit_ms: Option<f64>,
    preparation_ms: Option<f64>,
    hot_switch_submit_ms: Option<f64>,
    quality_restore_submit_ms: Option<f64>,
    soak_transitions: u32,
    interactive_submit_fps: Option<f64>,
    interactive_interval_ms: Option<f64>,
    interactive_completed_updates: Option<u64>,
    interactive_completed_fps: Option<f64>,
    frame_submit_ms: Vec<f64>,
    frame_gpu_ms: Vec<Option<f64>>,
    frame_sides: Vec<u32>,
    motion_sides: Vec<u32>,
    restored_side: Option<u32>,
    median_submit_ms: Option<f64>,
    p95_submit_ms: Option<f64>,
    diagnostics: Option<Value>,
    rgba_sha256: Option<String>,
    readback_ms: Option<f64>,
    ess_counters: Option<Value>,
    disk_roundtrip: Option<Value>,
    warm_reopen_ms: Option<f64>,
}

impl Run {
    fn new(scenario: char, cycle: u32, engine: &'static str) -> Self {
        Self {
            scenario,
            cycle,
            engine,
            status: "NOT RUN",
            reason: None,
            viewport: None,
            generation_ms: None,
            first_submit_ms: None,
            preparation_ms: None,
            hot_switch_submit_ms: None,
            quality_restore_submit_ms: None,
            soak_transitions: 0,
            interactive_submit_fps: None,
            interactive_interval_ms: None,
            interactive_completed_updates: None,
            interactive_completed_fps: None,
            frame_submit_ms: Vec::new(),
            frame_gpu_ms: Vec::new(),
            frame_sides: Vec::new(),
            motion_sides: Vec::new(),
            restored_side: None,
            median_submit_ms: None,
            p95_submit_ms: None,
            diagnostics: None,
            rgba_sha256: None,
            readback_ms: None,
            ess_counters: None,
            disk_roundtrip: None,
            warm_reopen_ms: None,
        }
    }
}

fn duration_ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

fn submitted_frame(state: &RenderState, renderer: &mut Renderer, view: &View) -> Result<f64> {
    let start = Instant::now();
    let _ = view.repaint.run(Default::default(), |_| {});
    let mut encoder = state.device.create_command_encoder(&Default::default());
    renderer.prepare(&state.device, &state.queue, &mut encoder, view)?;
    let submission = state.queue.submit([encoder.finish()]);
    state.device.poll(PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(Duration::from_secs(60)),
    })?;
    let elapsed = duration_ms(start);
    renderer.desktop.collect_timing(renderer.timer.as_ref());
    Ok(elapsed)
}

fn await_image(
    state: &RenderState,
    renderer: &mut Renderer,
    view: &View,
    engine: &str,
    config: &Config,
) -> Result<Option<f64>> {
    let start = Instant::now();
    while !config.cancelled() {
        ensure!(
            start.elapsed() < Duration::from_secs(120),
            "frame preparation timed out"
        );
        submitted_frame(state, renderer, view)?;
        let status = renderer.desktop.controller.status();
        if let Status::Fallback(reason) = status {
            bail!("RE2 fallback: {reason:?}");
        }
        if renderer.desktop.lost.load(Ordering::Acquire) {
            bail!("GPU device lost");
        }
        if renderer.rendered == Some(view.projection) && (engine == "RE1" || status == Status::Re2)
        {
            return Ok(Some(duration_ms(start)));
        }
        if renderer.upload.is_some() {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    Ok(None)
}

#[cfg(test)]
fn signature(state: &RenderState, renderer: &Renderer, view: &View) -> Result<(String, f64)> {
    signature_image(state, renderer, view, None)
}

fn signature_image(state: &RenderState, renderer: &Renderer, view: &View, path: Option<&std::path::Path>) -> Result<(String, f64)> {
    use sha2::{Digest, Sha256};
    let (source, side) = renderer.rendered_target(view.projection);
    ensure!(
        (1..=1024).contains(&side),
        "Signature readback requires a side of at most 1024"
    );
    let started = Instant::now();
    let row = (side * 4).next_multiple_of(COPY_BYTES_PER_ROW_ALIGNMENT);
    let read = state.device.create_buffer(&BufferDescriptor {
        label: Some("Voxel synthetic signature"),
        size: u64::from(side) * u64::from(row),
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = state.device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        source.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &read,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(side),
            },
        },
        extent([side as usize, side as usize, 1]),
    );
    let submission = state.queue.submit([encoder.finish()]);
    let (sender, completed) = mpsc::sync_channel(1);
    read.slice(..).map_async(MapMode::Read, move |result| {
        let _ = sender.send(result);
    });
    state.device.poll(PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(Duration::from_secs(30)),
    })?;
    completed.recv()??;
    let mut hash = Sha256::new();
    let mut pixels = path.map(|_| Vec::with_capacity(side as usize * side as usize * 4));
    for line in read.slice(..).get_mapped_range().chunks_exact(row as usize) {
        let rgba = &line[..side as usize * 4];
        hash.update(rgba);
        if let Some(pixels) = &mut pixels { pixels.extend_from_slice(rgba); }
    }
    read.unmap();
    let elapsed = duration_ms(started);
    if let Some((path, mut pixels)) = path.zip(pixels) {
        let linear_color = view.projection.style == RenderStyle::Vr
            && renderer.desktop.controller.active().is_some();
        for rgba in pixels.chunks_exact_mut(4) {
            let alpha = f32::from(rgba[3]);
            if alpha == 0.0 {
                continue;
            }
            for value in &mut rgba[..3] {
                let straight = (f32::from(*value) / alpha).clamp(0.0, 1.0);
                let srgb = if !linear_color {
                    straight
                } else if straight <= 0.0031308 {
                    12.92 * straight
                } else {
                    1.055 * straight.powf(1.0 / 2.4) - 0.055
                };
                *value = (srgb * 255.0).round() as u8;
            }
        }
        image::save_buffer(path, &pixels, side, side, image::ColorType::Rgba8)?;
    }
    Ok((format!("{:x}", hash.finalize()), elapsed))
}

fn ess_counters(state: &RenderState, source: &Buffer) -> Result<Value> {
    let dst = state.device.create_buffer(&BufferDescriptor {
        label: Some("Read ray diagnostic counters"),
        size: re2::COUNTER_BYTES,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = state.device.create_command_encoder(&Default::default());
    encoder.copy_buffer_to_buffer(source, 0, &dst, 0, re2::COUNTER_BYTES);
    let id = state.queue.submit([encoder.finish()]);
    let (send, ready) = mpsc::sync_channel(1);
    dst.slice(..).map_async(MapMode::Read, move |status| {
        let _ = send.send(status);
    });
    state.device.poll(PollType::Wait {
        submission_index: Some(id),
        timeout: Some(Duration::from_secs(30)),
    })?;
    ready.recv()??;
    let words: [u32; re2::COUNTER_BYTES as usize / 4] = {
        let map = dst.slice(..).get_mapped_range();
        std::array::from_fn(|i| {
            u32::from_ne_bytes(map[i * 4..(i + 1) * 4].try_into().expect("counter word"))
        })
    };
    dst.unmap();
    let wide = |i: usize| (u64::from(words[i + 1]) << 32) | u64::from(words[i]);
    let distance = wide(2);
    Ok(
        json!({ "ray_sample_count":words[0], "skipped_blocks":words[1],
        "skipped_distance_mm":distance as f64/1024.0,
        "max_primary_ray_mm": words[4] as f64 / 1000.0,
        "max_effective_step_mm": words[5] as f64 / 1_000_000.0,
        "max_geometric_steps": words[6],
        "primary_coarsened_rays": words[7],
        "sample_definition":"primary scalar evaluation; excludes gradient and smoothing taps",
        "timings_include_instrumentation":true }),
    )
}

// Inspect the whole native projection AFTER timing. No atomic storage,
// copies or device waits in the timed passes. Windowed RE1 and RE2
// integrate to cell faces. A GPU counter run checks the RE2 maximum.
fn ray_statistics(view: &View, side: u32, re2: bool, base: f32) -> Value {
    let v = &view.volume;
    let projection = view.projection;
    let camera = projection.camera;
    let (dir, right, up) = camera.axes();
    let span = camera.render_span((v.high - v.low).length());
    let origin = camera.render_center(v.center(), right, up, span);
    let windowed = projection.windowed().is_some();
    let [mut low, mut high] = if windowed && !re2 {
        projection.crop.surface_bounds(v)
    } else {
        projection.crop.bounds(v)
    };
    let border = if re2 || windowed { 0.5 } else { 0.0 };
    if re2 {
        // Uncropped faces follow the transformed cell domain.
        for axis in 0..3 {
            if projection.crop.low[axis] <= 0.0 { low[axis] = f32::NEG_INFINITY; }
            if projection.crop.high[axis] >= 1.0 { high[axis] = f32::INFINITY; }
        }
    }
    let direction = v.voxel_delta(dir.normalize());
    let last = Vec3::from_array(v.size.map(|n| (n - 1) as f32 + border));
    let mut rays = 0u32;
    let mut coarsened = 0u32;
    let mut longest = 0.0f32;
    let mut minimum = f32::INFINITY;
    for y in 0..side {
        for x in 0..side {
            let at = |i| ((i as f32 + 0.5) / side as f32 - 0.5) * span;
            let p = origin + right * at(x) - up * at(y);
            let mut enter = -1e30f32;
            let mut exit = 1e30f32;
            for (start, delta, lo, hi) in [
                (p, dir.normalize(), low, high),
                (v.voxel_position(p), direction, Vec3::splat(-border), last),
            ] {
                for axis in 0..3 {
                    let d = delta[axis];
                    if d.abs() < 1e-10 {
                        if start[axis] < lo[axis] || start[axis] > hi[axis] { exit = enter; }
                    } else {
                        let a = (lo[axis] - start[axis]) / d;
                        let b = (hi[axis] - start[axis]) / d;
                        enter = enter.max(a.min(b));
                        exit = exit.min(a.max(b));
                    }
                }
            }
            if enter >= exit { continue; }
            let length = exit - enter;
            let step = base.max(length / 1919.0);
            rays += 1;
            coarsened += u32::from(step > base);
            longest = longest.max(length);
            minimum = minimum.min(step);
        }
    }
    json!({
        "source": "native_pixel_centres_cpu_geometry_after_timing",
        "rays": rays, "budget_limited_rays": coarsened,
        "max_ray_mm": longest, "min_stride_mm": minimum,
        "max_stride_mm": (rays > 0).then_some(base.max(longest / 1919.0)),
        "limit": if coarsened > 0 { "clipped_length_over_1919" } else { "requested" }
    })
}

fn measure(
    config: &Config,
    state: &RenderState,
    renderer: &mut Renderer,
    view: &mut View,
    row: &mut Run,
) -> Result<()> {
    let switching = row.engine == "RE2";
    if switching {
        renderer.desktop.set_request(Some(view.generation));
    }
    let first = await_image(state, renderer, view, row.engine, config)?;
    let Some(first) = first else {
        return Ok(());
    };
    let reference = match (row.scenario, config.legacy_scalar_limit_mib) {
        ('I', Some(112)) => Some([295, 295, 337]),
        ('I', Some(224)) => Some([372, 372, 424]),
        ('J', Some(224)) => Some([379, 379, 408]),
        ('K', Some(112)) => Some([418, 418, 168]),
        ('K', Some(224)) => Some([512, 512, 207]),
        _ => None,
    };
    if let Some(size) = reference {
        ensure!(
            renderer
                .scene
                .as_ref()
                .is_some_and(|scene| scene.size == size),
            "legacy scalar reference was constrained by the device or available memory"
        );
    }
    row.first_submit_ms = Some(first);
    if switching {
        row.hot_switch_submit_ms = Some(first);
        row.preparation_ms = renderer.desktop.prepare_ms;
    }
    let side = renderer.rendered_target(view.projection).1;
    row.viewport = Some([side, side]);
    for i in 0..config.frames + config.warmup {
        if config.cancelled() {
            return Ok(());
        }
        // Invalidate only the completed frame, preserving the inputs and scene.
        renderer.rendered = None;
        let pass = renderer.desktop.pass_id;
        let elapsed = await_image(state, renderer, view, row.engine, config)?;
        let Some(elapsed) = elapsed else {
            return Ok(());
        };
        if i >= config.warmup {
            row.frame_submit_ms.push(elapsed);
            row.frame_sides
                .push(renderer.rendered_target(view.projection).1);
            row.frame_gpu_ms.push(
                (renderer.desktop.pass_id > pass).then(|| renderer.pass_gpu_ms().map(f64::from)).flatten(),
            );
        }
    }
    if config.motion_frames > 0 {
        let viewport = view.viewport;
        if config.matched {
            view.viewport.0 = renderer.targets[0].view.texture().width();
        }
        let camera = view.projection.camera;
        view.projection.interactive = true;
        let before = if switching { renderer.desktop.completed_frames } else { renderer.desktop.pass_id };
        let motion_started = Instant::now();
        for i in 1..=config.motion_frames {
            if config.cancelled() {
                return Ok(());
            }
            view.projection.camera.yaw = camera.yaw + i as f32 * 0.035;
            submitted_frame(state, renderer, view)?;
            row.motion_sides
                .push(renderer.rendered_target(view.projection).1);
        }
        view.viewport = viewport;
        view.projection.camera = camera;
        view.projection.interactive = false;
        let motion_ms = duration_ms(motion_started);
        let after = if switching { renderer.desktop.completed_frames } else { renderer.desktop.pass_id };
        let completed = after.saturating_sub(before);
        row.interactive_interval_ms = Some(motion_ms);
        row.interactive_completed_updates = Some(completed);
        row.interactive_submit_fps =
            (motion_ms > 0.0).then_some(1000.0 * f64::from(config.motion_frames) / motion_ms);
        row.interactive_completed_fps =
            (motion_ms > 0.0).then_some(1000.0 * completed as f64 / motion_ms);
        if switching && renderer.desktop.render_quality.boost {
            std::thread::sleep(adaptation::RESTORE_DELAY);
        }
        row.quality_restore_submit_ms = await_image(state, renderer, view, row.engine, config)?;
        let restored = renderer.rendered_target(view.projection).1;
        row.restored_side = Some(restored);
        ensure!(
            !switching || config.cancelled() || restored == renderer.desktop.output_base,
            "idle frame did not restore the effective base resolution"
        );
    }
    let mut samples = row.frame_submit_ms.clone();
    samples.sort_by(f64::total_cmp);
    let n = samples.len();
    row.median_submit_ms = Some((samples[(n - 1) / 2] + samples[n / 2]) * 0.5);
    row.p95_submit_ms = Some(samples[(95 * n).div_ceil(100) - 1]);
    if config.signature {
        let path = config.image.then(|| config.output.join(format!("{}-{}-{}.png",
            row.scenario, row.cycle, row.engine)));
        let (hash, elapsed) = signature_image(state, renderer, view, path.as_deref())?;
        row.rgba_sha256 = Some(hash);
        row.readback_ms = Some(elapsed);
    }
    if switching && config.measure_ess {
        let side = renderer.rendered_target(view.projection).1;
        ensure!(side <= 1024, "Counter run requires side at most 1024");
        row.ess_counters = if let Some(counters) = renderer
            .desktop
            .controller
            .active()
            .and_then(Experimental::counters)
        {
            Some(ess_counters(state, counters)?)
        } else {
            Some(json!({ "status":"SKIP", "reason":"fragment writable storage unavailable" }))
        };
    }
    let mut diagnostics = renderer.diagnostic(Some(view.volume.size));
    if renderer.scene.as_ref().is_some_and(|s| s.size == view.volume.size)
        && let Some(width) = diagnostics["dvr_pass_resolution"][0].as_u64()
        && let Some(base) = diagnostics["base_ray_step_mm"].as_f64()
    {
        let stats = ray_statistics(view, width as u32, switching, base as f32);
        diagnostics["current_ray_step_mm"] = stats["max_stride_mm"].clone();
        diagnostics["step_limit_source"] = stats["limit"].clone();
        diagnostics["ray_step_statistic"] = json!("maximum_clipped_stride");
        diagnostics["ray_statistics"] = stats;
    }
    if config.matched {
        let expected = view.viewport.0;
        ensure!(row.frame_sides.iter().all(|&s| s == expected)
            && diagnostics["dvr_pass_resolution"] == json!([expected, expected])
            && renderer.scene.as_ref().is_some_and(|s| s.size == view.volume.size)
            && renderer.rendered == Some(view.projection),
            "matched requires native volume, identical pass dimensions and restored projection");
    }
    row.diagnostics = Some(diagnostics);
    if switching && config.cache_check {
        use crate::volume_engine::disk_cache::{DiskSettings, Session};
        ensure!(
            view.volume.size.iter().product::<usize>() <= 128_usize.pow(3),
            "Cache benchmark requires a small synthetic phantom"
        );
        let store = Arc::new(Session::open(&DiskSettings {
            enabled: true,
            directory: Some(std::fs::canonicalize(&config.output)?),
            max_gib: 1,
        })?);
        let write_start = Instant::now();
        let ticket = store.store(&view.volume, || !config.cancelled())?;
        let write_ms = duration_ms(write_start);
        let restore_start = Instant::now();
        let restored = ticket.restore(|| !config.cancelled())?;
        let read_ms = duration_ms(restore_start);
        ensure!(
            restored.voxel_affine() == view.volume.voxel_affine()
                && restored
                    .slices
                    .iter()
                    .zip(&view.volume.slices)
                    .all(|(a, b)| a.values == b.values && a.hu == b.hu && a.padding == b.padding),
            "Cache volume round-trip mismatch"
        );
        row.disk_roundtrip =
            Some(json!({"write_ms":write_ms,"read_ms":read_ms,"cache":store.report()}));
        drop(ticket);
        let uploads = renderer.desktop.controller.counters().uploads;
        renderer.park_scene();
        renderer.desktop.set_request(Some(view.generation));
        row.warm_reopen_ms = await_image(state, renderer, view, row.engine, config)?;
        ensure!(
            renderer.desktop.controller.counters().uploads == uploads,
            "Warm scene was uploaded"
        );
    }
    if switching && config.cycles > 1 {
        let uploads = renderer.desktop.controller.counters().uploads;
        let original = view.projection;
        let light = renderer.desktop.lighting;
        view.projection.crop.high.x = 0.75;
        view.projection.transfer.curve = Curve {
            points: [[0.35, 0.55, 0.73, 0.125]; 5],
            replace: true,
        };
        renderer.desktop.lighting.mode = re2::LightingMode::Diffuse;
        submitted_frame(state, renderer, view)?;
        ensure!(
            renderer.desktop.controller.status() == Status::Re2,
            "RE2 became inactive during soak"
        );
        view.projection = original;
        renderer.desktop.lighting = light;
        renderer.desktop.set_request(None);
        await_image(state, renderer, view, "RE1", config)?;
        ensure!(
            renderer.desktop.controller.counters().uploads == uploads,
            "soak re-uploaded scalar data"
        );
        row.soak_transitions = 2;
    }
    if !config.cancelled() {
        row.status = "PASS";
    }
    Ok(())
}

pub(crate) fn run(args: Vec<OsString>) -> Result<()> {
    let config = Config::parse(args)?;
    std::fs::create_dir_all(&config.output)?;
    let json_file = std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(config.output.join("benchmark.json"))?;
    let csv_file = std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(config.output.join("benchmark.csv"))?;
    let (runs, system) = run_scenarios(&config);
    let report = json!({
        "schema":4,"baseline":BASELINE,"app_version":env!("CARGO_PKG_VERSION"),"seed":SEED,
        "os":std::env::consts::OS,"arch":std::env::consts::ARCH,"system":system,
        "config":config,"scenarios":config.scenarios.iter().copied().map(Scenario::new).collect::<Vec<_>>(),
        "result":if config.cancelled() {"CANCELLED"} else if runs.iter().any(|r|r.status == "FAIL") {"FAIL"} else if runs.iter().all(|r|r.status=="PASS") {"PASS"} else {"SKIP"},
        "runs":runs,
    });
    serde_json::to_writer_pretty(json_file, &report)?;
    write_csv(csv_file, &report, &runs)?;
    Ok(())
}

fn make_state(api: Api) -> Result<RenderState> {
    let descriptor = InstanceDescriptor {
        backends: api.mask(),
        ..InstanceDescriptor::from_env_or_default()
    };
    let instance = Instance::new(&descriptor);
    let adapter = pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default()))?;
    let required_features = adapter.features() & Features::TIMESTAMP_QUERY;
    let mut required_limits = Limits::default();
    required_limits.max_texture_dimension_3d = adapter.limits().max_texture_dimension_3d.min(2048);
    let (device, queue) = pollster::block_on(adapter.request_device(&DeviceDescriptor {
        required_features,
        required_limits,
        ..Default::default()
    }))?;
    let renderer = eframe::egui_wgpu::Renderer::new(&device, TARGET_FORMAT, Default::default());
    Ok(RenderState {
        adapter,
        available_adapters: vec![],
        device,
        queue,
        target_format: TARGET_FORMAT,
        renderer: Arc::new(eframe::egui::mutex::RwLock::new(renderer)),
    })
}

fn system_info() -> Value {
    let cpu = cpu_description();
    json!({"cpu":cpu,"logical_cpus":std::thread::available_parallelism().ok().map(|n|n.get()),
        "available_ram_at_start":available_memory(),"process_rss_bytes":process_rss()})
}

#[cfg(target_os = "linux")]
fn cpu_description() -> Option<String> {
    std::fs::read_to_string("/proc/cpuinfo")
        .ok()?
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            (key.trim() == "model name").then(|| value.trim().to_owned())
        })
}

#[cfg(not(target_os = "linux"))]
fn cpu_description() -> Option<String> {
    std::env::var("PROCESSOR_IDENTIFIER").ok()
}

fn process_rss() -> Option<u64> {
    std::fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find_map(|line| {
            line.strip_prefix("VmRSS:")?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()?
                .checked_mul(1024)
        })
}

fn run_scenarios(config: &Config) -> (Vec<Run>, Value) {
    let initial = system_info();
    let mut output = Vec::new();
    if config.cancelled() {
        for &scenario in &config.scenarios {
            for engine in ["RE1", "RE2"] {
                let mut row = Run::new(scenario, 1, engine);
                row.reason = Some("cancelled before allocation".into());
                output.push(row);
            }
        }
        return (output, initial);
    }
    let mut api = Session::resolve(
        Api::Auto,
        config.gpu_backend,
        Backends::from_env(),
        config.safe_mode,
    );
    let initialization = Instant::now();
    let state = api
        .attempts(Api::compiled())
        .into_iter()
        .find_map(|backend| match make_state(backend) {
            Ok(state) => Some(state),
            Err(_) => {
                api.fallback = Some("backend_initialization_failed");
                None
            }
        });
    let backend_ms = duration_ms(initialization);
    let Some(state) = state else {
        for &scenario in &config.scenarios {
            for engine in ["RE1", "RE2"] {
                let mut row = Run::new(scenario, 1, engine);
                row.status = "FAIL";
                row.reason = Some("headless wgpu adapter or device unavailable".into());
                output.push(row);
            }
        }
        return (
            output,
            json!({"host":initial,"backend_selection":api.diagnostics(Api::Auto, "unavailable")}),
        );
    };
    let caps = Capabilities::detect(&state.adapter, &state.device);
    let software = state.adapter.get_info().device_type == DeviceType::Cpu;
    let mut renderer = match checked(&state.device, || Renderer::new(&state, software, caps)) {
        Ok(renderer) => renderer,
        Err(_) => {
            for &scenario in &config.scenarios {
                for engine in ["RE1", "RE2"] {
                    let mut row = Run::new(scenario, 1, engine);
                    row.status = "FAIL";
                    row.reason = Some("renderer initialization failed".into());
                    output.push(row);
                }
            }
            return (output, initial);
        }
    };
    renderer.desktop.benchmark_memory_limit = config
        .simulated_memory_mib
        .map(|mib| mib as usize * memory::MIB);
    renderer.desktop.render_quality = config.render;
    renderer.desktop.measure_all_passes = true;
    renderer.desktop.apply_detail();
    renderer.desktop.brick_edge = config.ess_brick;
    renderer.desktop.measure_ess = config.measure_ess
        && state
            .adapter
            .get_downlevel_capabilities()
            .flags
            .contains(DownlevelFlags::FRAGMENT_WRITABLE_STORAGE)
        && state.device.limits().max_storage_buffers_per_shader_stage > 0;
    renderer.desktop.legacy_scalar_limit = config
        .legacy_scalar_limit_mib
        .map(|mib| mib as usize * memory::MIB);
    let lost = renderer.desktop.lost.clone();
    state.device.set_device_lost_callback(move |_, _| {
        lost.store(true, Ordering::Release);
    });
    let device_info = renderer.diagnostic(None);
    let mut rss = Vec::new();
    let mut generation = 0;
    for &id in &config.scenarios {
        let scenario = Scenario::new(id);
        for cycle in 1..=config.cycles {
            let mut rows = [Run::new(id, cycle, "RE1"), Run::new(id, cycle, "RE2")];
            let skip = if config.cancelled() {
                Some("cancelled before scenario".to_owned())
            } else if config.render.detail.map_or(config.quality, |d| d.profile) == Profile::Advanced && !renderer.caps.supports_advanced() {
                Some("Advanced unavailable on this device".to_owned())
            } else {
                scenario
                    .check_budget(renderer.caps, config.legacy_scalar_limit_mib)
                    .err()
                    .map(|err| err.to_string())
            };
            if let Some(reason) = skip {
                for row in &mut rows {
                    if !config.cancelled() {
                        row.status = "SKIP";
                    }
                    row.reason = Some(reason.clone());
                }
                output.extend(rows);
                continue;
            }
            let start = Instant::now();
            let volume = match scenario.make_volume(|| config.cancelled()) {
                Ok(Some(volume)) => volume,
                result => {
                    let reason = if result.is_err() {
                        "synthetic volume allocation or geometry failed"
                    } else {
                        "cancelled during generation"
                    };
                    for row in &mut rows {
                        row.status = if result.is_err() { "FAIL" } else { "NOT RUN" };
                        row.reason = Some(reason.into());
                    }
                    output.extend(rows);
                    continue;
                }
            };
            let generate_ms = duration_ms(start);
            generation += 1;
            let lut = if config.wbvr.is_some() && config.lut.windowed().is_none() {
                Preset::HighestDensity
            } else {
                config.lut
            };
            let window = config.wbvr.map(|[width, level]| Window::linear(level, width))
                .or_else(|| lut.default_window()).unwrap_or(Window::linear(160.0, 850.0));
            let mut view = View {
                generation,
                viewport: (config.viewport_side, 1.0),
                volume: Arc::new(volume),
                projection: Projection {
                    camera: Camera {
                        yaw: 0.23,
                        pitch: 0.14,
                        zoom: 1.0,
                        pan: [0.0; 2],
                    },
                    style: RenderStyle::Vr,
                    window,
                    transfer: Transfer {
                        preset: lut,
                        opacity: 3.0,
                        shift: 0.0,
                        window,
                        curve: Curve::default(),
                    },
                    crop: Crop::default(),
                    interactive: false,
                    hide_support: false,
                    smoothing: config.smoothing.or(config.render.detail.and_then(|d| d.smoothing)).unwrap_or(0.45),
                    profile: caps.resolve(config.render.detail.map_or(config.quality, |d| d.profile)),
                    step_factor: config.step.or(config.render.detail.map(|d| d.step)).unwrap_or(1.0),
                    slab_mm: 0.0,
                    brightness: 0.0,
                    contrast: 1.0,
                },
                sample: None,
                surface: None,
                repaint: Default::default(),
                fallback: Box::new(|| {}),
            };
            if config.matched {
                view.viewport.0 = renderer.targets[target_index(view.projection)].view.texture().width();
            }
            let reference = view.projection;
            for row in &mut rows {
                view.projection = reference;
                if config.safe_mode && row.engine == "RE2" {
                    row.status = "SKIP";
                    row.reason = Some("safe mode uses RE1".into());
                    continue;
                }
                row.generation_ms = Some(generate_ms);
                renderer.desktop.prepare_ms = None;
                let measured = measure(config, &state, &mut renderer, &mut view, row);
                if let Err(error) = measured {
                    row.status = "FAIL";
                    row.reason = Some(error.to_string());
                    row.diagnostics = Some(renderer.diagnostic(Some(view.volume.size)));
                } else if config.cancelled() && row.status != "PASS" {
                    row.reason = Some("cancelled at a frame boundary".into());
                }
            }
            renderer.release_scene();
            drop(view);
            let _ = state.device.poll(PollType::Wait {
                submission_index: None,
                timeout: Some(Duration::from_secs(60)),
            });
            rss.push(process_rss());
            if config.matched && rows.iter().all(|row| row.status == "PASS")
                && (rows[0].viewport != rows[1].viewport || rows[0].motion_sides != rows[1].motion_sides
                    || rows[0].diagnostics.as_ref().map(|d| &d["projection_inputs"])
                        != rows[1].diagnostics.as_ref().map(|d| &d["projection_inputs"]))
            {
                rows[1].status = "FAIL";
                rows[1].reason = Some("comparison requires identical projection inputs and render dimensions".into());
            }
            output.extend(rows);
        }
    }
    (
        output,
        json!({"host":initial,"device":device_info,"process_rss_after_release":rss,
            "backend_initialization_ms":backend_ms,"backend_selection":api.diagnostics(Api::Auto,
                Api::from_backend(state.adapter.get_info().backend))}),
    )
}

fn write_csv(mut out: std::fs::File, report: &Value, runs: &[Run]) -> Result<()> {
    fn cell(v: &str) -> String {
        format!("\"{}\"", v.replace('"', "\"\""))
    }
    writeln!(
        out,
        "schema,baseline,version,os,arch,scenario,cycle,engine,status,reason,pass,submit_ms,gpu_ms,render_side,median_ms,p95_ms,width,height,diagnostics"
    )?;
    for row in runs {
        let time = |v: Option<f64>| v.map(|v| format!("{v:.6}")).unwrap_or_default();
        let [width, height] = row.viewport.unwrap_or_default();
        for i in 0..row.frame_submit_ms.len().max(1) {
            let values = [
                "2".into(),
                BASELINE.into(),
                env!("CARGO_PKG_VERSION").into(),
                report["os"].as_str().unwrap_or("").into(),
                report["arch"].as_str().unwrap_or("").into(),
                row.scenario.to_string(),
                row.cycle.to_string(),
                row.engine.into(),
                row.status.into(),
                row.reason.clone().unwrap_or_default(),
                row.frame_submit_ms
                    .get(i)
                    .map(|_| (i + 1).to_string())
                    .unwrap_or_default(),
                time(row.frame_submit_ms.get(i).copied()),
                time(row.frame_gpu_ms.get(i).copied().flatten()),
                row.frame_sides
                    .get(i)
                    .map(u32::to_string)
                    .unwrap_or_default(),
                time(row.median_submit_ms),
                time(row.p95_submit_ms),
                width.to_string(),
                height.to_string(),
                row.diagnostics
                    .as_ref()
                    .map(Value::to_string)
                    .unwrap_or_default(),
            ];
            writeln!(
                out,
                "{}",
                values.iter().map(|v| cell(v)).collect::<Vec<_>>().join(",")
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matched_resolves_native_and_keeps_requested_material() {
        let config = Config::parse(["unused", "--lut", "lung", "--matched", "--boost", "on",
            "--adaptive", "on", "--resolution", "512", "--fxaa", "on"].into_iter()
            .map(OsString::from).collect()).unwrap();
        assert_eq!(config.lut, Preset::Lung);
        assert_eq!(config.render.resolution, Resolution::Native);
        assert!(!config.render.adaptive && !config.render.boost && !config.render.post.requested());
    }

    #[test]
    #[ignore = "requires a wgpu Vulkan adapter"]
    fn production_ess_validates_shape_transfer_and_boundary_matrix() {
        validate_ess_matrix();
    }

    #[test]
    #[ignore = "requires a wgpu Vulkan adapter"]
    fn production_volume_lod_preserves_native_and_skips_conservatively() {
        let state = make_state(Api::Vulkan).expect("Vulkan adapter");
        let caps = Capabilities::detect(&state.adapter, &state.device);
        let mut renderer = checked(&state.device, || Renderer::new(&state, true, caps)).unwrap();
        let config = Config::parse(vec![OsString::from("unused-test-output")]).unwrap();
        renderer.desktop.render_quality.resolution = Resolution::Native;
        renderer.desktop.render_quality.adaptive = false;
        renderer.desktop.render_quality.ess = re2::ess::EssMode::Off;
        renderer.desktop.draw_generation = Some(1);
        let volume = Arc::new(Scenario::new('T').make_volume(|| false).unwrap().unwrap());
        let mut removed = vec![0; 27];
        removed[13] = 255;
        volume.set_test_support(crate::support::SupportMask { size: [3; 3], removed });
        let window = Window::linear(160.0, 850.0);
        let mut view = View {
            generation: 1,
            viewport: (64, 1.0),
            volume,
            projection: Projection {
                camera: Camera { yaw: -0.5, pitch: 0.25, ..Default::default() },
                style: RenderStyle::Vr,
                window,
                transfer: Transfer { preset: Preset::Bone, opacity: 2.0, shift: 0.0, window, curve: Curve::default() },
                crop: Crop { low: Vec3::new(0.01, 0.14, 0.1), high: Vec3::new(1.0, 0.87, 0.95) },
                interactive: false,
                hide_support: true,
                smoothing: 0.25,
                profile: Profile::Basic,
                step_factor: 1.0,
                slab_mm: 0.0,
                brightness: 0.0,
                contrast: 1.0,
            },
            sample: None, surface: None, repaint: Default::default(), fallback: Box::new(|| {}),
        };
        let draw = |renderer: &mut Renderer, view: &View, engine: &str| {
            assert!(await_image(&state, renderer, view, engine, &config).unwrap().is_some());
            signature(&state, renderer, view).unwrap().0
        };
        let native_re1 = draw(&mut renderer, &view, "RE1");
        renderer.desktop.set_request(Some(1));
        view.projection.style = RenderStyle::Mip;
        let native_mip = draw(&mut renderer, &view, "RE2");
        view.projection.style = RenderStyle::Minip;
        let native_minip = draw(&mut renderer, &view, "RE2");
        view.projection.style = RenderStyle::Vr;
        let native_re2 = draw(&mut renderer, &view, "RE2");
        // Change windows on a single resident scene, including the return to Legacy.
        // Each off/on comparison exercises invalidation of the real occupancy texture.
        let uploads = renderer.desktop.controller.counters().uploads;
        let mut previous = native_re2.clone();
        for (preset, window) in [
            (Preset::HighestDensity, Window::linear(40.0, 400.0)),
            (Preset::HighestDensity, Window::linear(500.0, 2004.0)),
            (Preset::CtBone, Window::linear(350.0, 600.0)),
            (Preset::CtBone, Window::linear(500.0, 800.0)),
        ] {
            view.projection.transfer.preset = preset;
            view.projection.transfer.window = window;
            renderer.desktop.render_quality.ess = re2::ess::EssMode::On;
            let with_ess = draw(&mut renderer, &view, "RE2");
            renderer.desktop.render_quality.ess = re2::ess::EssMode::Off;
            renderer.rendered = None;
            assert_eq!(draw(&mut renderer, &view, "RE2"), with_ess);
            assert_ne!(with_ess, previous);
            previous = with_ess;
        }
        view.projection.transfer.preset = Preset::Bone;
        view.projection.transfer.window = window;
        assert_eq!(draw(&mut renderer, &view, "RE2"), native_re2);
        assert_eq!(renderer.desktop.controller.counters().uploads, uploads);
        let native_size = view.volume.size;
        for pool in [lod::Pool::Average, lod::Pool::Maximum, lod::Pool::Minimum, lod::Pool::Hybrid] {
            for jitter in [false, true] {
                let mut quality = renderer.desktop.render_quality;
                quality.lod = lod::Settings {
                    mode: lod::Mode::Median2, pool, jitter, ..Default::default()
                };
                quality.ess = re2::ess::EssMode::Off;
                renderer.desktop.render_quality = quality;
                renderer.rendered = None;
                let without_ess = draw(&mut renderer, &view, "RE2");
                let scene = renderer.scene.as_ref().unwrap();
                assert_eq!(scene.size[..2], native_size[..2]);
                assert!(scene.size[2] < native_size[2]);
                let uploads = renderer.desktop.controller.counters().uploads;
                renderer.desktop.render_quality.ess = re2::ess::EssMode::On;
                renderer.rendered = None;
                let with_ess = draw(&mut renderer, &view, "RE2");
                assert_eq!(without_ess, with_ess, "ESS altered {pool:?} with jitter {jitter}");
                assert!(renderer.desktop.controller.active().unwrap().ess_report()["active"].as_bool().unwrap());
                assert_eq!(renderer.desktop.controller.counters().uploads, uploads);
            }
        }
        view.projection.style = RenderStyle::Mip;
        assert_eq!(draw(&mut renderer, &view, "RE2"), native_mip);
        view.projection.style = RenderStyle::Minip;
        assert_eq!(draw(&mut renderer, &view, "RE2"), native_minip);
        let mut quality = renderer.desktop.render_quality;
        quality.lod = Default::default();
        quality.ess = re2::ess::EssMode::Off;
        renderer.desktop.render_quality = quality;
        view.projection.style = RenderStyle::Vr;
        assert_eq!(draw(&mut renderer, &view, "RE2"), native_re2);
        renderer.desktop.set_request(None);
        renderer.rendered = None;
        assert_eq!(draw(&mut renderer, &view, "RE1"), native_re1);
    }

    fn validate_ess_matrix() {
        use re2::ess::EssMode;
        let state = make_state(Api::Vulkan).expect("Vulkan adapter");
        let caps = Capabilities::detect(&state.adapter, &state.device);
        let mut renderer = checked(&state.device, || Renderer::new(&state, true, caps)).unwrap();
        let config = Config::parse(vec![OsString::from("unused-test-output")]).unwrap();
        renderer.desktop.render_quality.resolution = Resolution::Native;
        renderer.desktop.render_quality.adaptive = false;
        renderer.desktop.measure_ess = state.adapter.get_downlevel_capabilities().flags
            .contains(DownlevelFlags::FRAGMENT_WRITABLE_STORAGE)
            && state.device.limits().max_storage_buffers_per_shader_stage > 0;
        let cases = [
            "transparent",
            "opaque",
            "sphere",
            "cylinder",
            "thin",
            "checkerboard",
            "overlap",
            "nonmonotone",
            "affine",
            "support_clip",
            "partial",
            "singleton",
        ];
        for (case_index, name) in cases.into_iter().enumerate() {
            let [w, h, d]: [usize; 3] = if name == "singleton" {
                [1, 17, 13]
            } else {
                [33, 29, 25]
            };
            let padding = (name == "affine").then_some([-2048.0; 2]);
            let planes = (0..d)
                .map(|z| {
                    let values = (0..w * h)
                        .map(|i| {
                            let p = Vec3::new(
                                i.rem_euclid(w) as f32 - (w - 1) as f32 / 2.0,
                                (i / w) as f32 - (h - 1) as f32 / 2.0,
                                z as f32 - (d - 1) as f32 / 2.0,
                            );
                            if (name == "affine" && z == 8) || (name == "singleton" && i > 14) {
                                -2048.0
                            } else {
                                let inside = match name {
                                    "transparent" => false,
                                    "opaque" => true,
                                    "cylinder" => p.x * p.x + p.y * p.y < 9.0,
                                    "thin" => p.x.abs() < 0.1 && p.z.abs() < 4.0,
                                    "overlap" => (p - Vec3::new(0.0, -4.0, -4.0)).length_squared() < 30.0
                                        || (p - Vec3::new(0.0, 4.0, 4.0)).length_squared() < 30.0,
                                    "checkerboard" => (i.rem_euclid(w) + i / w + z) % 2 == 0,
                                    "partial" => i.rem_euclid(w) >= w - 2 && z >= d - 3,
                                    _ => p.length_squared() < 25.0,
                                };
                                if inside && name == "nonmonotone" {
                                    170.0 + p.x * 15.0
                                } else if inside {
                                    850.0
                                } else {
                                    -1024.0
                                }
                            }
                        })
                        .collect::<Vec<_>>()
                        .into();
                    VoxelPlane {
                        values,
                        hu: true,
                        padding,
                    }
                })
                .collect();
            let delta = if name == "affine" {
                Vec3::new(0.25, 0.0, 1.8)
            } else {
                Vec3::Z
            };
            let volume = Arc::new(Volume::from_ordered_slices(
                [w, h],
                Geometry {
                    origin: Vec3::ZERO,
                    column: Vec3::X,
                    row: Vec3::Y,
                    spacing: [0.7, 1.2],
                },
                delta,
                planes,
                -1024.0,
                1000.0,
            ));
            let support_clip = name == "support_clip";
            if support_clip {
                let mut removed = vec![0; 27];
                removed[13] = 255;
                volume.set_test_support(crate::support::SupportMask {
                    size: [3; 3],
                    removed,
                });
            }
            let generation = case_index as u64 + 1;
            let window = Window::linear(160.0, 850.0);
            let mut curve = Curve::default();
            if name == "nonmonotone" {
                curve.replace = true;
                curve.points = [[0.35, 0.61, 0.8, 0.0]; 5];
                curve.points[2][3] = 0.6;
            }
            let mut crop = Crop::default();
            if support_clip {
                crop.low.x = 0.22;
                crop.high.y = 0.74;
            }
            let mut view = View {
                generation,
                viewport: (96, 1.0),
                volume,
                projection: Projection {
                    camera: Camera {
                        yaw: -0.5,
                        pitch: 0.25,
                        zoom: 1.0,
                        pan: [0.0; 2],
                    },
                    style: RenderStyle::Vr,
                    window,
                    transfer: Transfer {
                        preset: Preset::Gray,
                        opacity: 1.0,
                        shift: 0.0,
                        window,
                        curve,
                    },
                    crop,
                    interactive: false,
                    hide_support: support_clip,
                    smoothing: 1.0,
                    profile: Profile::Basic,
                    step_factor: 1.0,
                    slab_mm: 0.0,
                    brightness: 0.0,
                    contrast: 1.0,
                },
                sample: None,
                surface: None,
                repaint: Default::default(),
                fallback: Box::new(|| {}),
            };
            renderer.desktop.set_request(Some(generation));
            renderer.desktop.lighting.direction = if case_index % 2 == 0 { None }
                else { Some(Vec3::new(-0.2, -0.5, 0.8)) };
            let mut hashes = Vec::new();
            let mut counts = Vec::new();
            for mode in [EssMode::Off, EssMode::On] {
                renderer.desktop.render_quality.ess = mode;
                renderer.rendered = None;
                assert!(
                    await_image(&state, &mut renderer, &view, "RE2", &config)
                        .unwrap()
                        .is_some(),
                    "{name}"
                );
                assert_eq!(
                    renderer.desktop.controller.active().unwrap().ess_report()["active"],
                    mode == EssMode::On
                );
                hashes.push(signature(&state, &renderer, &view).unwrap().0);
                if let Some(buffer) = renderer.desktop.controller.active().unwrap().counters() {
                    let stats = ess_counters(&state, buffer).unwrap();
                    counts.push(stats["ray_sample_count"].as_u64().unwrap());
                }
            }
            assert_eq!(hashes[0], hashes[1], "{name}");
            if let [without, with] = counts[..] {
                assert!(with <= without, "{name}");
            }
            assert_eq!(renderer.desktop.controller.counters().uploads, generation);
            println!("{name}: {}", hashes[0]);
            if support_clip {
                for style in [RenderStyle::Mip, RenderStyle::Minip, RenderStyle::Average] {
                    view.projection.style = style;
                    assert!(
                        await_image(&state, &mut renderer, &view, "RE2", &config)
                            .unwrap()
                            .is_some()
                    );
                    assert_eq!(
                        renderer.desktop.controller.active().unwrap().ess_report()["active"],
                        false
                    );
                }
            }
            renderer.release_scene();
        }
    }

    #[test]
    #[ignore = "requires a wgpu Vulkan adapter"]
    fn production_postprocessing_and_timestamp_domains() {
        let config = Config::parse(
            ["unused", "--gpu-backend", "vulkan", "--resolution", "native", "--viewport", "96",
             "--frames", "2", "--warmup", "1", "--motion", "0", "--boost", "off", "--adaptive", "off",
             "--upscale", "quality", "--native-when-idle", "off"]
                .into_iter().map(OsString::from).collect()
        ).unwrap();
        let (runs, _) = run_scenarios(&config);
        assert!(runs.iter().all(|row| row.status == "PASS"), "{:?}",
            runs.iter().map(|r| &r.reason).collect::<Vec<_>>());
        let [re1, re2] = &runs[..] else { panic!("both versions required") };
        let report = re2.diagnostics.as_ref().unwrap();
        assert_eq!(report["postprocess_active"], "easu");
        assert_eq!(report["dvr_pass_resolution"], json!([64, 64]));
        assert_eq!(report["current_render_resolution"], json!([96, 96]));
        assert_eq!(report["volume_uploads"], 1);
        assert_eq!(report["postprocess_target_allocations"], 1);
        for row in [re1, re2] {
            let diagnostic = row.diagnostics.as_ref().unwrap();
            assert_eq!(diagnostic["active_engine"], row.engine);
            if diagnostic["device_features"].as_str().unwrap().contains("TIMESTAMP_QUERY") {
                assert!(row.frame_gpu_ms.iter().all(|v| v.is_some_and(|ms| ms > 0.0)));
            }
        }
        let state = make_state(Api::Vulkan).unwrap();
        let caps = Capabilities::detect(&state.adapter, &state.device);
        let mut renderer = checked(&state.device, || Renderer::new(&state, true, caps)).unwrap();
        renderer.desktop.pass_id = 81;
        renderer.desktop.pass_engine = Some(false);
        if let Some(timer) = &mut renderer.timer {
            timer.pass_id = 80;
            timer.value.store(87.0_f32.to_bits(), Ordering::Relaxed);
        }
        assert_eq!(renderer.pass_gpu_ms(), None);
    }

    #[test]
    fn benchmark_arguments_are_bounded_and_synthetic() {
        let argv = |strings: &[&str]| strings.iter().copied().map(OsString::from).collect();
        let c = Config::parse(argv(&["out", "--scenario", "all", "--frames", "3"])).unwrap();
        assert_eq!(c.scenarios, ALL);
        assert!(Config::parse(argv(&["out", "--frames", "0"])).is_err());
        assert!(Config::parse(argv(&["out", "--scenario", "patient.dcm"])).is_err());
        assert_ne!(Scenario::new('F').shear_x_mm_per_slice, 0.0);
        let legacy = Config::parse(argv(&[
            "out",
            "--scenario",
            "I",
            "--legacy-scalar-mib",
            "112",
        ]))
        .unwrap();
        assert_eq!(legacy.legacy_scalar_limit_mib, Some(112));
        assert_eq!(Scenario::new('I').dimensions, [512, 512, 584]);
        let manual = Config::parse(argv(&["out", "--memory-mib", "2048"])).unwrap();
        assert_eq!(manual.simulated_memory_mib, Some(2048));
        assert!(Config::parse(argv(&["out", "--memory-mib", "9999999"])).is_err());
        assert!(
            Config::parse(argv(&[
                "out",
                "--memory-mib",
                "2048",
                "--legacy-scalar-mib",
                "112"
            ]))
            .is_err()
        );
    }
}
