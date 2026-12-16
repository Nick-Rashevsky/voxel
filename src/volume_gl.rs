use crate::lut::{MaterialCurve, TABLE_SIZE, linear_channel};
use crate::support::SupportMask;
use crate::volume::{Projection, RenderStyle, Volume};
use anyhow::{Result, anyhow, ensure};
use dicom_pixeldata::VoiLutFunction;
use eframe::{
    egui::{PaintCallback, Rect},
    egui_glow::{CallbackFn, ShaderVersion},
    glow::{self, HasContext},
};
use glam::Vec3;
use std::sync::{Arc, Mutex};

const PREVIEW: i32 = 144;
const DETAIL: i32 = 480;
const MAX_TEXTURE_BYTES: usize = 224 * 1024 * 1024;

pub struct Renderer {
    program: glow::Program,
    composite: glow::Program,
    vao: glow::VertexArray,
    framebuffer: glow::Framebuffer,
    targets: [glow::Texture; 2],
    texture: glow::Texture,
    support_texture: glow::Texture,
    support_series: Option<u64>,
    support_size: [usize; 3],
    lut_texture: glow::Texture,
    lut: Option<MaterialCurve>,
    masked: bool,
    size: [usize; 3],
    scale: f32,
    series: Option<u64>,
    rendered: Option<Projection>,
}

pub type Gpu = Arc<Mutex<Renderer>>;

impl Renderer {
    pub fn new(gl: &glow::Context) -> Result<Gpu> {
        // Creating and destroying these handles happens on eframe's OpenGL thread.
        unsafe {
            let shader_version = ShaderVersion::get(gl);
            ensure!(
                shader_version.is_new_shader_interface(),
                "OpenGL shader version"
            );
            let version = shader_version.version_declaration();
            let precision = if shader_version.is_embedded() {
                "precision highp float; precision highp int;\n"
            } else {
                ""
            };
            let program = compile(gl, version, precision, include_str!("volume.frag"))?;
            let composite = match compile(gl, version, precision, COMPOSITE) {
                Ok(program) => program,
                Err(error) => {
                    gl.delete_program(program);
                    return Err(error);
                }
            };
            let vao = gl.create_vertex_array().map_err(|e| anyhow!(e))?;
            let framebuffer = gl.create_framebuffer().map_err(|e| anyhow!(e))?;
            let texture = gl.create_texture().map_err(|e| anyhow!(e))?;
            let support_texture = gl.create_texture().map_err(|e| anyhow!(e))?;
            let lut_texture = gl.create_texture().map_err(|e| anyhow!(e))?;
            let preview = allocate_target(gl, PREVIEW)?;
            let detail = allocate_target(gl, DETAIL)?;
            Ok(Arc::new(Mutex::new(Self {
                program,
                composite,
                vao,
                framebuffer,
                targets: [preview, detail],
                texture,
                support_texture,
                support_series: None,
                support_size: [1; 3],
                lut_texture,
                lut: None,
                masked: false,
                size: [0; 3],
                scale: 1.0,
                series: None,
                rendered: None,
            })))
        }
    }

    pub fn uses_software(gl: &glow::Context) -> bool {
        let name = unsafe { gl.get_parameter_string(glow::RENDERER) }.to_lowercase();
        [
            "llvmpipe",
            "softpipe",
            "swiftshader",
            "gdi generic",
            "software rasterizer",
            "lavapipe",
            "basic render driver",
        ]
        .iter()
        .any(|word| name.contains(word))
    }

    pub fn paint(
        renderer: Gpu,
        rect: Rect,
        series: u64,
        volume: Arc<Volume>,
        projection: Projection,
        sample: Option<Rect>,
        fallback: impl Fn() + Send + Sync + 'static,
    ) -> PaintCallback {
        PaintCallback {
            rect,
            callback: Arc::new(CallbackFn::new(move |info, painter| {
                let result = renderer.lock().unwrap().render(
                    painter.gl(),
                    &info,
                    series,
                    &volume,
                    projection,
                    sample,
                );
                if let Err(error) = result {
                    eprintln!("OpenGL volume renderer: {error:#}");
                    fallback();
                }
            })),
        }
    }

    fn render(
        &mut self,
        gl: &glow::Context,
        info: &eframe::egui::PaintCallbackInfo,
        series: u64,
        volume: &Volume,
        projection: Projection,
        sample: Option<Rect>,
    ) -> Result<()> {
        // egui sets the onscreen viewport and restores its draw state after callbacks.
        unsafe {
            if self.series != Some(series) {
                self.upload(gl, volume)?;
                self.series = Some(series);
                self.rendered = None;
            }
            if projection.hide_support
                && self.support_series != Some(series)
                && let Some(mask) = volume.support_mask()
            {
                self.upload_support(gl, mask)?;
                self.support_series = Some(series);
            }
            let target = self.targets[usize::from(!projection.interactive)];
            if self.rendered != Some(projection) {
                let material = projection.transfer.material();
                if projection.style == RenderStyle::Vr && self.lut != Some(material) {
                    self.upload_lut(gl, material)?;
                }
                let old = gl.get_parameter_framebuffer(glow::FRAMEBUFFER_BINDING);
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.framebuffer));
                gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(target),
                    0,
                );
                let complete =
                    gl.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE;
                if complete {
                    let side = if projection.interactive {
                        PREVIEW
                    } else {
                        DETAIL
                    };
                    gl.viewport(0, 0, side, side);
                    gl.disable(glow::SCISSOR_TEST);
                    gl.disable(glow::BLEND);
                    self.draw_projection(gl, volume, projection);
                }
                gl.bind_framebuffer(glow::FRAMEBUFFER, old);
                ensure!(complete, "OpenGL volume framebuffer");
                self.rendered = Some(projection);
            }
            let viewport = info.viewport_in_pixels();
            let clip = info.clip_rect_in_pixels();
            gl.viewport(
                viewport.left_px,
                viewport.from_bottom_px,
                viewport.width_px,
                viewport.height_px,
            );
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(
                clip.left_px,
                clip.from_bottom_px,
                clip.width_px,
                clip.height_px,
            );
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(target));
            gl.use_program(Some(self.composite));
            let uv = sample.unwrap_or(Rect::from_min_max(
                eframe::egui::Pos2::ZERO,
                eframe::egui::pos2(1.0, 1.0),
            ));
            gl.uniform_4_f32(
                gl.get_uniform_location(self.composite, "sample_bounds")
                    .as_ref(),
                uv.left(),
                1.0 - uv.bottom(),
                uv.width(),
                uv.height(),
            );
            gl.uniform_1_i32(
                gl.get_uniform_location(self.composite, "loupe").as_ref(),
                i32::from(sample.is_some()),
            );
            gl.bind_vertex_array(Some(self.vao));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
        }
        Ok(())
    }

    fn upload(&mut self, gl: &glow::Context, volume: &Volume) -> Result<()> {
        unsafe {
            let max_size = gl.get_parameter_i32(glow::MAX_3D_TEXTURE_SIZE) as usize;
            ensure!(max_size >= 2, "OpenGL 3D texture size");
            self.masked = volume.slices.iter().any(|slice| slice.padding.is_some());
            let channels = if self.masked { 2 } else { 1 };
            let (internal_format, format) = if self.masked {
                (glow::RG16F, glow::RG)
            } else {
                (glow::R16F, glow::RED)
            };
            let mut size = volume.size.map(|n| n.min(max_size));
            let capacity = MAX_TEXTURE_BYTES / (channels * 2);
            let count = size.iter().product::<usize>();
            if count > capacity {
                let scale = (capacity as f64 / count as f64).cbrt();
                size = size.map(|n| ((n as f64 * scale) as usize).max(n.min(2)));
                while size.iter().product::<usize>() > capacity {
                    let index = (0..3).max_by_key(|&axis| size[axis]).unwrap();
                    size[index] -= 1;
                }
            }
            self.size = size;
            self.scale = (volume.value_magnitude / 30_000.0).max(1.0);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_3D, Some(self.texture));
            for axis in [
                glow::TEXTURE_WRAP_S,
                glow::TEXTURE_WRAP_T,
                glow::TEXTURE_WRAP_R,
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_3D, axis, glow::CLAMP_TO_EDGE as i32);
            }
            for filter in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
                gl.tex_parameter_i32(glow::TEXTURE_3D, filter, glow::LINEAR as i32);
            }
            let [w, h, d] = size.map(|n| n as i32);
            gl.get_error();
            gl.tex_image_3d(
                glow::TEXTURE_3D,
                0,
                internal_format as i32,
                w,
                h,
                d,
                0,
                format,
                glow::FLOAT,
                glow::PixelUnpackData::Slice(None),
            );
            ensure!(
                gl.get_error() == glow::NO_ERROR,
                "OpenGL volume texture allocation"
            );
            let mut reduced = Vec::new();
            let source_index = |axis: usize, index: usize| {
                if size[axis] == 1 {
                    0
                } else {
                    let scale = size[axis] - 1;
                    (index * (volume.size[axis] - 1) + scale / 2) / scale
                }
            };
            for z in 0..size[2] {
                let source = &volume.slices[source_index(2, z)];
                let pixels: &[f32] =
                    if !self.masked && size[..2] == volume.size[..2] && self.scale == 1.0 {
                        &source.values
                    } else {
                        reduced.clear();
                        for y in 0..size[1] {
                            let row = source_index(1, y) * volume.size[0];
                            for x in 0..size[0] {
                                let value = source.values[row + source_index(0, x)];
                                if self.masked {
                                    if source.contains_signal(value) {
                                        reduced.extend([value / self.scale, 1.0]);
                                    } else {
                                        reduced.extend([0.0, 0.0]);
                                    }
                                } else {
                                    reduced.push(value / self.scale);
                                }
                            }
                        }
                        &reduced
                    };
                gl.tex_sub_image_3d(
                    glow::TEXTURE_3D,
                    0,
                    0,
                    0,
                    z as i32,
                    w,
                    h,
                    1,
                    format,
                    glow::FLOAT,
                    glow::PixelUnpackData::Slice(Some(bytemuck::cast_slice(pixels))),
                );
            }
            ensure!(
                gl.get_error() == glow::NO_ERROR,
                "OpenGL volume texture data"
            );
        }
        Ok(())
    }

    fn upload_lut(&mut self, gl: &glow::Context, material: MaterialCurve) -> Result<()> {
        let mut entries = material.table();
        if matches!(material, MaterialCurve::Windowed(_)) {
            for entry in &mut entries {
                entry[..3].iter_mut().for_each(|c| *c = linear_channel(*c));
            }
        }
        unsafe {
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.lut_texture));
            for filter in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, filter, glow::LINEAR as i32);
            }
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA16F as i32,
                TABLE_SIZE as i32,
                1,
                0,
                glow::RGBA,
                glow::FLOAT,
                glow::PixelUnpackData::Slice(Some(bytemuck::cast_slice(&entries))),
            );
            ensure!(gl.get_error() == glow::NO_ERROR, "OpenGL transfer texture");
        }
        self.lut = Some(material);
        Ok(())
    }

    fn upload_support(&mut self, gl: &glow::Context, mask: &SupportMask) -> Result<()> {
        unsafe {
            gl.active_texture(glow::TEXTURE2);
            gl.bind_texture(glow::TEXTURE_3D, Some(self.support_texture));
            for axis in [
                glow::TEXTURE_WRAP_S,
                glow::TEXTURE_WRAP_T,
                glow::TEXTURE_WRAP_R,
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_3D, axis, glow::CLAMP_TO_EDGE as i32);
            }
            for filter in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
                gl.tex_parameter_i32(glow::TEXTURE_3D, filter, glow::NEAREST as i32);
            }
            let alignment = gl.get_parameter_i32(glow::UNPACK_ALIGNMENT);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            let [w, h, d] = mask.size.map(|length| length as i32);
            gl.tex_image_3d(
                glow::TEXTURE_3D,
                0,
                glow::R8 as i32,
                w,
                h,
                d,
                0,
                glow::RED,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&mask.removed)),
            );
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, alignment);
            ensure!(gl.get_error() == glow::NO_ERROR, "OpenGL support mask");
        }
        self.support_size = mask.size;
        Ok(())
    }

    fn draw_projection(&self, gl: &glow::Context, volume: &Volume, view: Projection) {
        let (dir, right, up) = view.camera.axes();
        let diameter = (volume.high - volume.low).length();
        let span = view.camera.render_span(diameter);
        let dimensions = Vec3::from_array(self.size.map(|n| n as f32));
        let edge = Vec3::from_array(volume.size.map(|n| (n - 1).max(1) as f32));
        let half = Vec3::splat(0.5) / dimensions;
        let stretch = (Vec3::ONE - 2.0 * half) / edge;
        let center = view.camera.render_center(volume.center(), right, up, span);
        let windowed = view.windowed();
        let [clip_low, clip_high] = if windowed.is_some() {
            view.crop.surface_bounds(volume)
        } else {
            view.crop.bounds(volume)
        };
        let light = if windowed.is_some() { -dir } else { (-dir - right * 0.25 + up * 0.32).normalize() };
        let gradient = volume.gradient_to_world(edge / (dimensions - Vec3::ONE).max(Vec3::ONE));
        let step = if windowed.is_some() {
            view.requested_step(volume)
        } else {
            (volume.spacing().min_element() * 0.70 * view.step_factor)
                .max(0.46)
                .max(diameter / if view.interactive { 118.0 } else { 630.0 })
        };
        let [low, high] = view.transfer.domain();
        let voi = match view.window.function {
            VoiLutFunction::LinearExact => 1,
            VoiLutFunction::Sigmoid => 2,
            _ => 0,
        };
        unsafe {
            gl.use_program(Some(self.program));
            gl.bind_vertex_array(Some(self.vao));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_3D, Some(self.texture));
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.lut_texture));
            gl.active_texture(glow::TEXTURE2);
            gl.bind_texture(
                glow::TEXTURE_3D,
                Some(if view.hide_support {
                    self.support_texture
                } else {
                    self.texture
                }),
            );
            gl.uniform_matrix_3_f32_slice(
                gl.get_uniform_location(self.program, "gradient_to_world")
                    .as_ref(),
                false,
                &gradient.to_cols_array(),
            );
            gl.uniform_1_f32(
                gl.get_uniform_location(self.program, "tex_scale").as_ref(),
                self.scale,
            );
            gl.uniform_1_f32(
                gl.get_uniform_location(self.program, "smoothing").as_ref(),
                view.smoothing,
            );
            gl.uniform_4_f32_slice(
                gl.get_uniform_location(self.program, "clinical_light").as_ref(),
                &windowed.map_or([0.0; 4], |model| model.light(!view.interactive)),
            );
            for (name, value) in [
                ("world_center", center),
                ("world_right", right * span),
                ("world_up", up * span),
                ("world_dir", dir),
                ("clip_low", clip_low),
                ("clip_high", clip_high),
                ("tex_center", volume.voxel_position(center) * stretch + half),
                ("tex_right", volume.voxel_delta(right * span) * stretch),
                ("tex_up", volume.voxel_delta(up * span) * stretch),
                ("tex_dir", volume.voxel_delta(dir) * stretch),
                ("tex_step", dimensions.recip()),
                ("tex_half", half),
                (
                    "support_size",
                    Vec3::from_array(self.support_size.map(|length| length as f32)),
                ),
                ("light_dir", light),
                (
                    "window_data",
                    Vec3::new(view.window.center, view.window.width, step),
                ),
                (
                    "transfer_domain",
                    Vec3::new(low, view.transfer.domain_inverse_width([low, high]), view.transfer.opacity),
                ),
            ] {
                gl.uniform_3_f32_slice(
                    gl.get_uniform_location(self.program, name).as_ref(),
                    &value.to_array(),
                );
            }
            for (name, value) in [
                ("slab_mm", view.slab_mm),
                ("brightness", view.brightness),
                ("contrast", view.contrast),
            ] {
                gl.uniform_1_f32(gl.get_uniform_location(self.program, name).as_ref(), value);
            }
            for (name, value) in [
                ("mip", view.style.shader_mode() as i32),
                ("windowed", i32::from(windowed.is_some())),
                ("preview", i32::from(view.interactive)),
                ("voi", voi),
                ("validity_channel", i32::from(self.masked)),
                ("tex", 0),
                ("transfer_lut", 1),
                ("support_mask", 2),
                ("hide_support", i32::from(view.hide_support)),
            ] {
                gl.uniform_1_i32(gl.get_uniform_location(self.program, name).as_ref(), value);
            }
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
        }
    }

    pub fn destroy(&self, gl: &glow::Context) {
        unsafe {
            gl.delete_program(self.program);
            gl.delete_program(self.composite);
            gl.delete_vertex_array(self.vao);
            gl.delete_framebuffer(self.framebuffer);
            gl.delete_texture(self.texture);
            gl.delete_texture(self.support_texture);
            gl.delete_texture(self.lut_texture);
            for texture in self.targets {
                gl.delete_texture(texture);
            }
        }
    }
}

unsafe fn allocate_target(gl: &glow::Context, size: i32) -> Result<glow::Texture> {
    unsafe {
        let texture = gl.create_texture().map_err(|e| anyhow!(e))?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        for filter in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, filter, glow::LINEAR as i32);
        }
        for axis in [glow::TEXTURE_WRAP_S, glow::TEXTURE_WRAP_T] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, axis, glow::CLAMP_TO_EDGE as i32);
        }
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            size,
            size,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        Ok(texture)
    }
}

unsafe fn compile(
    gl: &glow::Context,
    version: &str,
    precision: &str,
    fragment: &str,
) -> Result<glow::Program> {
    unsafe {
        let program = gl.create_program().map_err(|e| anyhow!(e))?;
        let mut shaders = Vec::new();
        let result = (|| -> Result<()> {
            for (kind, source) in [
                (glow::VERTEX_SHADER, VERTEX),
                (glow::FRAGMENT_SHADER, fragment),
            ] {
                let shader = gl.create_shader(kind).map_err(|e| anyhow!(e))?;
                shaders.push(shader);
                gl.shader_source(shader, &format!("{version}{precision}{source}"));
                gl.compile_shader(shader);
                ensure!(
                    gl.get_shader_compile_status(shader),
                    "{}",
                    gl.get_shader_info_log(shader)
                );
                gl.attach_shader(program, shader);
            }
            gl.link_program(program);
            ensure!(
                gl.get_program_link_status(program),
                "{}",
                gl.get_program_info_log(program)
            );
            Ok(())
        })();
        for shader in shaders {
            gl.delete_shader(shader);
        }
        if let Err(error) = result {
            gl.delete_program(program);
            return Err(error);
        }
        Ok(program)
    }
}

const VERTEX: &str = r#"
out vec2 uv;
void main() {
    vec2 point = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    uv = point;
    gl_Position = vec4(point * 2.0 - 1.0, 0.0, 1.0);
}
"#;

const COMPOSITE: &str = r#"
in vec2 uv;
uniform sampler2D source_image;
uniform vec4 sample_bounds;
uniform int loupe;
out vec4 color;
void main() {
    if (loupe != 0 && distance(uv, vec2(0.5)) > 0.5) discard;
    color = texture(source_image, sample_bounds.xy + uv * sample_bounds.zw);
}
"#;
