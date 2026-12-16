use crate::i18n::{LocalizedError, tr};
use crate::lut::{Lookup, Transfer};
use crate::oblique::ObliqueField;
use crate::support::SupportMask;
use crate::volume_engine::{Profile, reconstruction::Slab};
use anyhow::{Result, ensure};
use dicom_pixeldata::VoiLutFunction;
use eframe::egui::{Color32, ColorImage};
use glam::{Mat3, Vec3};
use rayon::prelude::*;
use std::sync::{Arc, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    pub center: f32,
    pub width: f32,
    pub function: VoiLutFunction,
}

impl Window {
    pub const fn linear(center: f32, width: f32) -> Self {
        Self {
            center,
            width,
            function: VoiLutFunction::Linear,
        }
    }

    pub fn gray(self, value: f32, inverse: bool) -> Color32 {
        let scaled = match self.function {
            VoiLutFunction::LinearExact => (value - self.center) / self.width + 0.5,
            VoiLutFunction::Sigmoid => {
                1.0 / (1.0 + (-4.0 * ((value - self.center) / self.width)).exp())
            }
            _ if self.width <= 1.0 => f32::from(value > self.center - 0.5),
            _ => (value - self.center + 0.5) / (self.width - 1.0) + 0.5,
        };
        let gray = (scaled.clamp(0.0, 1.0) * 255.0) as u8;
        Color32::from_gray(if inverse { 255 - gray } else { gray })
    }
}

#[derive(Clone, Copy)]
pub struct Geometry {
    pub origin: Vec3,
    pub column: Vec3,
    pub row: Vec3,
    pub spacing: [f32; 2],
}

impl Geometry {
    pub fn pixel_center(self, x: usize, y: usize) -> Vec3 {
        self.origin
            + self.column * (x as f32 * self.spacing[0])
            + self.row * (y as f32 * self.spacing[1])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[derive(serde::Serialize, serde::Deserialize)]
pub enum Plane {
    Axial,
    Coronal,
    Sagittal,
}

impl Plane {
    pub const ALL: [Self; 3] = [Self::Axial, Self::Coronal, Self::Sagittal];

    pub fn index(self) -> usize {
        match self {
            Self::Axial => 0,
            Self::Coronal => 1,
            Self::Sagittal => 2,
        }
    }

    pub fn axes(self) -> (usize, usize, usize, bool) {
        match self {
            Self::Axial => (0, 1, 2, false),
            Self::Coronal => (0, 2, 1, true),
            Self::Sagittal => (1, 2, 0, true),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Axial => tr("Аксиальная", "Axial"),
            Self::Coronal => tr("Корональная", "Coronal"),
            Self::Sagittal => tr("Сагиттальная", "Sagittal"),
        }
    }

    pub fn markers(self) -> [&'static str; 4] {
        match self {
            Self::Axial => ["R", "L", "A", "P"],
            Self::Coronal => ["R", "L", "S", "I"],
            Self::Sagittal => ["A", "P", "S", "I"],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Samples {
    Raw,
    Render,
    Hu,
    VolumeRender,
}

pub struct VoxelPlane {
    pub values: Arc<[f32]>,
    pub hu: bool,
    pub padding: Option<[f32; 2]>,
}

impl VoxelPlane {
    pub fn contains_signal(&self, value: f32) -> bool {
        !self
            .padding
            .is_some_and(|[low, high]| (low..=high).contains(&value))
    }

    fn valid(&self, value: f32, mode: Samples) -> bool {
        (mode != Samples::Hu || self.hu) && self.contains_signal(value)
    }
}

pub struct Volume {
    pub size: [usize; 3],
    origin: Vec3,
    world_to_voxel: Mat3,
    spacing: Vec3,
    pub slices: Vec<VoxelPlane>,
    pub low: Vec3,
    pub high: Vec3,
    pub value_magnitude: f32,
    fill: f32,
    support: OnceLock<Option<SupportMask>>,
}

#[cfg(not(target_os = "android"))]
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct CachedGeometry {
    size: [usize; 3],
    origin: [f32; 3],
    inverse: [f32; 9],
    spacing: [f32; 3],
    low: [f32; 3],
    high: [f32; 3],
    fill: f32,
    value_magnitude: f32,
}

impl Volume {
    fn new(
        size: [usize; 3],
        geometry: Geometry,
        slice_delta: Vec3,
        slices: Vec<VoxelPlane>,
        fill: f32,
        value_magnitude: f32,
    ) -> Self {
        let columns = [
            geometry.column * geometry.spacing[0],
            geometry.row * geometry.spacing[1],
            slice_delta,
        ];
        let world_to_voxel = Mat3::from_cols_array_2d(&columns.map(|v| v.to_array())).inverse();
        let spacing = Vec3::from_array(columns.map(|v| v.length()));
        let mut low = geometry.origin;
        let mut high = geometry.origin;
        for axis in 0..3 {
            let edge = columns[axis] * (size[axis] - 1) as f32;
            low += edge.min(Vec3::ZERO);
            high += edge.max(Vec3::ZERO);
        }
        Self {
            size,
            origin: geometry.origin,
            world_to_voxel,
            spacing,
            slices,
            low,
            high,
            value_magnitude,
            fill,
            support: OnceLock::new(),
        }
    }

    pub(crate) fn order_slices<T>(size: [usize; 2], slices: &mut [(Geometry, T)]) -> Result<Vec3> {
        ensure!(
            slices.len() >= 2,
            LocalizedError(
                "Для реконструкции нужны как минимум два пространственных среза",
                "Reconstruction needs at least two spatial slices"
            )
        );
        let first = slices[0].0;
        ensure!(
            size.iter().all(|&n| n > 1)
                && first.origin.is_finite()
                && (first.column.length_squared() - 1.0).abs() < 0.005
                && (first.row.length_squared() - 1.0).abs() < 0.005
                && first.column.dot(first.row).abs() < 0.002
                && first.spacing.iter().all(|&mm| mm.is_finite() && mm > 0.0)
                && slices.iter().all(|(g, _)| g.origin.is_finite()),
            LocalizedError(
                "Некорректная пространственная геометрия DICOM",
                "Invalid DICOM spatial geometry"
            )
        );
        let count = size[0]
            .checked_mul(size[1])
            .and_then(|n| n.checked_mul(slices.len()));
        ensure!(
            count.is_some(),
            LocalizedError(
                "Некорректные размеры объёма DICOM",
                "Invalid DICOM volume dimensions"
            )
        );
        let normal = first.column.cross(first.row).normalize();
        ensure!(
            slices.iter().all(|(g, _)| {
                (g.column - first.column).length() < 0.002
                    && (g.row - first.row).length() < 0.002
                    && (g.spacing[0] - first.spacing[0]).abs() < 0.002
                    && (g.spacing[1] - first.spacing[1]).abs() < 0.002
            }),
            LocalizedError(
                "Геометрия кадров различается. Для этой серии доступен исходный просмотр",
                "Frame geometry differs. This series is available in the source view."
            )
        );
        slices.sort_by(|(a, _), (b, _)| a.origin.dot(normal).total_cmp(&b.origin.dot(normal)));
        ensure!(
            slices
                .windows(2)
                .all(|pair| (pair[1].0.origin - pair[0].0.origin).dot(normal) > 0.001),
            LocalizedError(
                "Обнаружены повторяющиеся позиции кадров DICOM",
                "Duplicate DICOM frame positions were detected"
            )
        );
        let first = slices[0].0;
        let last = slices[slices.len() - 1].0;
        let slice_delta = (last.origin - first.origin) / (slices.len() - 1) as f32;
        let step = slice_delta.dot(normal);
        ensure!(
            step > 0.001,
            LocalizedError(
                "Кадры повторяются в одной пространственной позиции",
                "Multiple frames occupy the same spatial position"
            )
        );
        let tolerance = (step * 0.03).clamp(0.025, 0.12);
        ensure!(
            slices.iter().enumerate().all(|(index, (g, _))| {
                let expected = first.origin + slice_delta * index as f32;
                (g.origin - expected).length() <= tolerance
            }),
            LocalizedError(
                "Расстояние между срезами неодинаково. Для этой серии доступен исходный просмотр",
                "Slice spacing is uneven. This series is available in the source view."
            )
        );
        let matrix = Mat3::from_cols(
            first.column * first.spacing[0],
            first.row * first.spacing[1],
            slice_delta,
        );
        let inverse = matrix.inverse();
        let far = first.origin
            + matrix
                * Vec3::new(
                    (size[0] - 1) as f32,
                    (size[1] - 1) as f32,
                    (slices.len() - 1) as f32,
                );
        ensure!(
            inverse.is_finite() && far.is_finite(),
            LocalizedError(
                "Некорректная геометрия объёма DICOM",
                "Invalid DICOM volume geometry"
            )
        );
        Ok(slice_delta)
    }

    pub(crate) fn from_ordered_slices(
        size: [usize; 2],
        origin: Geometry,
        delta: Vec3,
        slices: Vec<VoxelPlane>,
        fill: f32,
        value_magnitude: f32,
    ) -> Self {
        Self::new(
            [size[0], size[1], slices.len()],
            origin,
            delta,
            slices,
            fill,
            value_magnitude,
        )
    }

    #[cfg(test)]
    pub(crate) fn from_slices(
        size: [usize; 2],
        mut slices: Vec<(Geometry, VoxelPlane)>,
        fill: f32,
        value_magnitude: f32,
    ) -> Result<Self> {
        let delta = Self::order_slices(size, &mut slices)?;
        ensure!(
            slices
                .iter()
                .all(|(_, p)| Some(p.values.len()) == size[0].checked_mul(size[1]))
        );
        let origin = slices[0].0;
        Ok(Self::from_ordered_slices(
            size,
            origin,
            delta,
            slices.into_iter().map(|(_, pixels)| pixels).collect(),
            fill,
            value_magnitude,
        ))
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn cached_geometry(&self) -> CachedGeometry {
        CachedGeometry { size: self.size, origin: self.origin.to_array(),
            inverse: self.world_to_voxel.to_cols_array(), spacing: self.spacing.to_array(),
            low: self.low.to_array(), high: self.high.to_array(),
            fill: self.fill, value_magnitude: self.value_magnitude }
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn from_cached_geometry(metadata: CachedGeometry, slices: Vec<VoxelPlane>) -> Result<Self> {
        let CachedGeometry { size, origin, inverse, spacing, low, high, fill, value_magnitude } = metadata;
        let world_to_voxel = Mat3::from_cols_array(&inverse);
        ensure!(!size.contains(&0) && size[2] == slices.len()
            && slices.iter().all(|plane| Some(plane.values.len()) == size[0].checked_mul(size[1]))
            && world_to_voxel.is_finite() && world_to_voxel.inverse().is_finite()
            && spacing.into_iter().all(|x| x.is_finite() && x > 0.0)
            && origin.into_iter().chain(low).chain(high).chain([fill, value_magnitude]).all(f32::is_finite),
            "Invalid cached volume descriptor");
        Ok(Self { size, origin: Vec3::from_array(origin), world_to_voxel,
            spacing: Vec3::from_array(spacing), low: Vec3::from_array(low), high: Vec3::from_array(high),
            slices, value_magnitude, fill, support: OnceLock::new() })
    }

    pub fn center(&self) -> Vec3 {
        (self.low + self.high) * 0.5
    }

    pub fn step(&self, axis: usize) -> f32 {
        let mut direction = Vec3::ZERO;
        direction[axis] = 1.0;
        let step = self.voxel_delta(direction).length().recip();
        step.min((self.high[axis] - self.low[axis]).max(0.01))
    }

    pub fn voxel_delta(&self, delta: Vec3) -> Vec3 {
        self.world_to_voxel * delta
    }

    pub fn gradient_to_world(&self, sample_step: Vec3) -> Mat3 {
        let adjust = Mat3::from_diagonal(sample_step.recip());
        self.world_to_voxel.transpose() * adjust
    }

    pub fn voxel_position(&self, point: Vec3) -> Vec3 {
        self.voxel_delta(point - self.origin)
    }

    pub fn voxel_affine(&self) -> (Mat3, Vec3) {
        (self.world_to_voxel.inverse(), self.origin)
    }

    pub fn background(&self) -> f32 {
        self.fill
    }

    pub fn data_corners(&self) -> [Vec3; 8] {
        let (voxel_to_world, origin) = self.voxel_affine();
        let edge = Vec3::from_array(self.size.map(|count| (count - 1) as f32));
        std::array::from_fn(|index| {
            origin
                + voxel_to_world
                    * Vec3::new(
                        if index & 1 == 0 { 0.0 } else { edge.x },
                        if index & 2 == 0 { 0.0 } else { edge.y },
                        if index & 4 == 0 { 0.0 } else { edge.z },
                    )
        })
    }

    pub fn clamp_to_data(&self, point: Vec3) -> Vec3 {
        let edge = Vec3::from_array(self.size.map(|count| (count - 1) as f32));
        let voxel = self.voxel_position(point).clamp(Vec3::ZERO, edge);
        self.origin + self.world_to_voxel.inverse() * voxel
    }

    fn sample_at(&self, point: Vec3, mode: Samples) -> Option<f32> {
        let position = self.voxel_position(point);
        let edge = Vec3::from_array(self.size.map(|n| (n - 1) as f32));
        let border = if mode == Samples::VolumeRender { 0.5 } else { 0.002 };
        if position.cmplt(Vec3::splat(-border)).any()
            || position.cmpgt(edge + Vec3::splat(border)).any()
        {
            return None;
        }
        let position = position.clamp(Vec3::ZERO, edge);
        let base = position.floor();
        let fraction = position - base;
        let [x, y, z] = base.to_array().map(|value| value as usize);
        let [w, h, d] = self.size;
        let x1 = (x + 1).min(w - 1);
        let y1 = (y + 1).min(h - 1);
        let z1 = (z + 1).min(d - 1);
        let low = &self.slices[z];
        let high = &self.slices[z1];
        let at = |layer: &VoxelPlane, col, row: usize| layer.values[row * w + col];
        let interpolate = |a: f32, b: f32, t: f32| a * (1.0 - t) + b * t;
        if mode == Samples::VolumeRender {
            let mut covered = 0.0;
            let mut signal = 0.0;
            for (plane, z) in [(low, 1.0 - fraction.z), (high, fraction.z)] {
                for (col, x) in [(x, 1.0 - fraction.x), (x1, fraction.x)] {
                    for (row, y) in [(y, 1.0 - fraction.y), (y1, fraction.y)] {
                        let value = at(plane, col, row);
                        if value.is_finite() && plane.contains_signal(value) {
                            let weight = x * y * z;
                            covered += weight;
                            signal += value * weight;
                        }
                    }
                }
            }
            return (covered >= 0.85).then(|| signal / covered);
        }
        let layer = |plane: &VoxelPlane| {
            let a = at(plane, x, y);
            let b = at(plane, x1, y);
            let c = at(plane, x, y1);
            let d = at(plane, x1, y1);
            if mode != Samples::Raw {
                let Vec3 { x, y, .. } = fraction;
                let weights = [(1.0 - x) * (1.0 - y), x * (1.0 - y), (1.0 - x) * y, x * y];
                if [a, b, c, d]
                    .into_iter()
                    .zip(weights)
                    .any(|(value, weight)| weight > 1e-6 && !plane.valid(value, mode))
                {
                    return None;
                }
            }
            Some(interpolate(
                interpolate(a, b, fraction.x),
                interpolate(c, d, fraction.x),
                fraction.y,
            ))
        };
        if mode != Samples::Raw && fraction.z <= 1e-6 {
            return layer(low);
        }
        if mode != Samples::Raw && fraction.z >= 1.0 - 1e-6 {
            return layer(high);
        }
        Some(interpolate(layer(low)?, layer(high)?, fraction.z))
    }

    fn sample(&self, point: Vec3) -> f32 {
        self.sample_at(point, Samples::Raw).unwrap_or(self.fill)
    }

    pub fn sample_hu(&self, point: Vec3) -> Option<f32> {
        self.sample_at(point, Samples::Hu)
    }

    fn slab_samples(&self, normal: Vec3, thickness: f32) -> usize {
        let samples_per_mm = (self.world_to_voxel * normal).abs().max_element();
        ((thickness * samples_per_mm).ceil() as usize | 1).min(33)
    }

    fn slab_value(
        &self,
        point: Vec3,
        normal: Vec3,
        thickness: f32,
        count: usize,
        mode: Samples,
        projection: Slab,
    ) -> Option<f32> {
        projection.reduce((0..count).filter_map(|i| {
            let offset = ((i as f32 + 0.5) / count as f32 - 0.5) * thickness;
            self.sample_at(point + normal * offset, mode)
        }))
    }

    pub fn slab_hu(&self, point: Vec3, normal: Vec3, thickness: f32) -> Option<f32> {
        if thickness <= 0.0 {
            return self.sample_hu(point);
        }
        self.slab_value(
            point,
            normal,
            thickness,
            self.slab_samples(normal, thickness),
            Samples::Hu,
            Slab::Average,
        )
    }

    pub fn native_slab(
        &self,
        geometry: Geometry,
        source: [usize; 2],
        size: [usize; 2],
        window: Window,
        inverse: bool,
        thickness: f32,
    ) -> ColorImage {
        let normal = geometry.column.cross(geometry.row).normalize();
        let count = self.slab_samples(normal, thickness);
        let [width, height] = size;
        let mut image = ColorImage::filled(size, Color32::BLACK);
        image
            .pixels
            .par_chunks_mut(width)
            .enumerate()
            .for_each(|(y, row)| {
                let y = y * source[1] / height;
                for (x, pixel) in row.iter_mut().enumerate() {
                    let x = x * source[0] / width;
                    let point = geometry.pixel_center(x, y);
                    if let Some(value) = self.slab_value(
                        point,
                        normal,
                        thickness,
                        count,
                        Samples::Render,
                        Slab::Average,
                    ) {
                        *pixel = window.gray(value, inverse);
                    }
                }
            });
        image
    }

    pub fn spacing(&self) -> Vec3 {
        self.spacing
    }

    pub fn mpr_size(&self, plane: Plane) -> [usize; 2] {
        self.mpr_size_with_limit(plane, 768)
    }

    fn mpr_size_with_limit(&self, plane: Plane, max_side: usize) -> [usize; 2] {
        let (u, v, _, _) = plane.axes();
        let spans = self.high - self.low;
        let pitch =
            (spans[u].max(spans[v]) / (max_side - 1) as f32).max(self.spacing.min_element());
        [u, v].map(|axis| ((spans[axis] / pitch).ceil() as usize + 1).max(2))
    }

    pub fn mpr_point(&self, plane: Plane, position: f32, x: f32, y: f32) -> Vec3 {
        let (u, v, n, reverse) = plane.axes();
        let span = self.high - self.low;
        let mut point = self.low;
        point[n] = position;
        point[u] += span[u] * x;
        point[v] += span[v] * if reverse { 1.0 - y } else { y };
        point
    }

    pub fn slice(
        &self,
        plane: Plane,
        cross: Vec3,
        window: Window,
        inverse: bool,
        max_side: usize,
        slab: (f32, Slab),
    ) -> ColorImage {
        let (thickness, projection) = slab;
        let axis = plane.axes().2;
        let normal = Vec3::AXES[axis];
        let count = self.slab_samples(normal, thickness);
        self.paint_slice(self.mpr_size_with_limit(plane, max_side), |x, y| {
            let point = self.mpr_point(plane, cross[axis], x, y);
            let value = if thickness > 0.0 {
                self.slab_value(point, normal, thickness, count, Samples::Render, projection)
                    .unwrap_or(self.fill)
            } else {
                self.sample(point)
            };
            window.gray(value, inverse)
        })
    }

    pub fn oblique_slice(
        &self,
        field: ObliqueField,
        cross: Vec3,
        window: Window,
        inverse: bool,
        max_side: usize,
        thickness: f32,
        projection: Slab,
    ) -> ColorImage {
        let count = self.slab_samples(field.normal, thickness);
        self.paint_slice(field.size(self, max_side), |x, y| {
            let point = field.point(cross, x, y);
            let value = if thickness > 0.0 {
                self.slab_value(
                    point,
                    field.normal,
                    thickness,
                    count,
                    Samples::Render,
                    projection,
                )
            } else {
                self.sample_at(point, Samples::Raw)
            };
            value.map_or(Color32::BLACK, |value| window.gray(value, inverse))
        })
    }

    fn paint_slice(
        &self,
        [width, height]: [usize; 2],
        color: impl Fn(f32, f32) -> Color32 + Sync,
    ) -> ColorImage {
        let mut image = ColorImage::filled([width, height], Color32::BLACK);
        image
            .pixels
            .par_chunks_mut(width)
            .enumerate()
            .for_each(|(y, line)| {
                let yf = y as f32 / (height - 1) as f32;
                for (x, pixel) in line.iter_mut().enumerate() {
                    *pixel = color(x as f32 / (width - 1) as f32, yf);
                }
            });
        image
    }

    pub fn pick_visible(
        &self,
        origin: Vec3,
        direction: Vec3,
        projection: Projection,
    ) -> Option<Vec3> {
        let windowed = projection.windowed().is_some();
        let [low, high] = if windowed {
            projection.crop.surface_bounds(self)
        } else {
            projection.crop.bounds(self)
        };
        let inverse = direction.map(|d| {
            if d.abs() < 1.0e-7 {
                1.0e7_f32.copysign(d)
            } else {
                d.recip()
            }
        });
        let a = (low - origin) * inverse;
        let b = (high - origin) * inverse;
        let entry = a.min(b).max_element();
        let span = a.max(b).min_element() - entry;
        if !span.is_finite() || span <= 0.0 {
            return None;
        }
        let resolution = (self.spacing.min_element() * 0.5).max(0.1);
        let steps = ((span / resolution).ceil() as usize).clamp(1, 4096);
        let length = span / steps as f32;
        let (curve, domain) = projection.material();
        if windowed && projection.transfer.domain_inverse_width(domain) == 0.0 {
            return None;
        }
        let lookup = Lookup::from_table(curve.table(), domain);
        let support = projection
            .hide_support
            .then(|| self.support_mask())
            .flatten();
        let edge = Vec3::from_array(self.size.map(|n| (n - 1).max(1) as f32));
        let mut opacity = 0.0;
        let mut best = None;
        let mut peak = 0.0;
        for index in 0..steps {
            let point = origin + direction * (entry + (index as f32 + 0.5) * length);
            if support.is_some_and(|mask| mask.excludes(self.voxel_position(point) / edge)) {
                continue;
            }
            let samples = if windowed { Samples::VolumeRender } else { Samples::Render };
            if let Some(value) = self.sample_at(point, samples) {
                let extinction = lookup.sample(value)[3] * projection.transfer.opacity;
                let contribution = (1.0 - (-extinction * length).exp()) * (1.0 - opacity);
                if contribution > peak {
                    peak = contribution;
                    best = Some(point);
                }
                opacity += contribution;
                // DVR has no single surface. Pick the depth where the first visible material
                // contributes appreciably, or its strongest sample for translucent material.
                if opacity >= 0.12 {
                    return Some(point);
                }
            }
        }
        best.filter(|_| opacity > 0.012)
    }

    pub fn raycast(&self, projection: Projection) -> ColorImage {
        let Projection {
            camera,
            style,
            window,
            transfer,
            crop,
            interactive,
            hide_support,
            smoothing,
            step_factor,
            slab_mm,
            brightness,
            contrast,
            ..
        } = projection;
        let side = if interactive { 108 } else { 290 };
        let (direction, right, up) = camera.axes();
        let windowed = projection.windowed();
        let diameter = (self.high - self.low).length();
        let span = camera.render_span(diameter);
        let ray_step = if windowed.is_some() {
            projection.requested_step(self)
        } else {
            (self.spacing.min_element() * 0.85 * step_factor)
                .max(0.65)
                .max(diameter / if interactive { 108.0 } else { 700.0 })
        };
        let center = camera.render_center(self.center(), right, up, span);
        let [low, high] = if windowed.is_some() { crop.surface_bounds(self) } else { crop.bounds(self) };
        let lookup = Lookup::new(transfer);
        let support = hide_support.then(|| self.support_mask()).flatten();
        let edge = Vec3::from_array(self.size.map(|length| (length - 1).max(1) as f32));
        let sample = |point| {
            if support.is_some_and(|mask| mask.excludes(self.voxel_position(point) / edge)) {
                None
            } else {
                let samples = if windowed.is_some() { Samples::VolumeRender } else { Samples::Render };
                self.sample_at(point, samples)
            }
        };
        let density = |point| sample(point).map_or(0.0, |signal| lookup.sample(signal)[3]);
        let radius = self.spacing.min_element() * 0.8 * smoothing;
        let smooth_offsets = [
            Vec3::new(1.0, 1.0, 1.0),
            Vec3::new(-1.0, -1.0, 1.0),
            Vec3::new(-1.0, 1.0, -1.0),
            Vec3::new(1.0, -1.0, -1.0),
        ]
        .map(|direction| direction * radius);
        let dir_recip = direction.map(|d| {
            if d.abs() < 1.0e-7 {
                1.0e7_f32.copysign(d)
            } else {
                d.recip()
            }
        });
        let light = (-direction - right * 0.25 + up * 0.32).normalize();
        let mut image = ColorImage::filled([side, side], Color32::TRANSPARENT);
        if windowed.is_some() && transfer.domain_inverse_width(transfer.domain()) == 0.0 {
            return image;
        }
        image
            .pixels
            .par_chunks_mut(side)
            .enumerate()
            .for_each(|(y, line)| {
                let v = (0.5 - (y as f32 + 0.5) / side as f32) * span;
                for (x, pixel) in line.iter_mut().enumerate() {
                    let u = ((x as f32 + 0.5) / side as f32 - 0.5) * span;
                    let base = center + right * u + up * v;
                    let a = (low - base) * dir_recip;
                    let b = (high - base) * dir_recip;
                    let mut t = a.min(b).max_element();
                    let mut exit = a.max(b).min_element();
                    if style.is_projection() && slab_mm > 0.0 {
                        t = t.max(-slab_mm * 0.5);
                        exit = exit.min(slab_mm * 0.5);
                    }
                    let ray_step = if windowed.is_some() {
                        ray_step.max((exit - t) / 1919.0)
                    } else {
                        ray_step
                    };
                    let mut maximum = f32::NEG_INFINITY;
                    let mut minimum = f32::INFINITY;
                    let mut total = 0.0_f64;
                    let mut distance = 0.0_f64;
                    let mut color = Vec3::ZERO;
                    let mut opacity = 0.0;
                    while t < exit && opacity < 0.985 {
                        let length = (exit - t).min(ray_step);
                        let p = base + direction * (t + length * 0.5);
                        t += length;
                        let Some(mut value) = sample(p) else {
                            continue;
                        };
                        if style.is_projection() {
                            maximum = maximum.max(value);
                            minimum = minimum.min(value);
                            total += f64::from(value) * f64::from(length);
                            distance += f64::from(length);
                        } else {
                            if windowed.is_none() && smoothing > 0.0 && !interactive && lookup.sample(value)[3] > 0.0001 {
                                let mut sum = value * 3.0;
                                let mut weight = 3.0;
                                for offset in smooth_offsets {
                                    if let Some(neighbor) = sample(p + offset) {
                                        sum += neighbor;
                                        weight += 1.0;
                                    }
                                }
                                value = sum / weight;
                            }
                            let [red, green, blue, extinction] = lookup.sample(value);
                            if let Some(windowed) = windowed {
                                let alpha = -(-extinction * length * transfer.opacity).exp_m1() * (1.0 - opacity);
                                if alpha <= 0.0 {
                                    continue;
                                }
                                let direction = -direction;
                                let gradient = Vec3::from_array(Vec3::AXES.map(|axis| {
                                    let offset = axis * self.spacing.min_element();
                                    match (sample(p - offset), sample(p + offset)) {
                                        (Some(before), Some(after)) => 0.5 * (before - after),
                                        (Some(before), None) => before - value,
                                        (None, Some(after)) => value - after,
                                        _ => 0.0,
                                    }
                                }));
                                let [ambient, diffuse, specular, shininess] = windowed.light(!interactive);
                                let facing = gradient.normalize_or_zero().dot(direction).max(0.0);
                                let material = Vec3::from_array([red, green, blue].map(crate::lut::linear_channel));
                                color += (material * (ambient + diffuse * facing)
                                    + Vec3::splat(specular * facing.powf(shininess))) * alpha;
                                opacity += alpha;
                            } else if extinction > 0.0001 {
                                let (shade, specular) = if interactive {
                                    (0.87, 0.0)
                                } else {
                                    let gradient = Vec3::new(
                                        density(p + Vec3::X) - density(p - Vec3::X),
                                        density(p + Vec3::Y) - density(p - Vec3::Y),
                                        density(p + Vec3::Z) - density(p - Vec3::Z),
                                    );
                                    if gradient.length_squared() > 1e-6 {
                                        let normal = -gradient.normalize();
                                        let specular = normal
                                            .dot((light - direction).normalize())
                                            .max(0.0)
                                            .powi(20);
                                        (0.42 + 0.65 * normal.dot(light).max(0.0), specular * 0.14)
                                    } else {
                                        (0.82, 0.0)
                                    }
                                };
                                let alpha = (1.0 - (-extinction * length * transfer.opacity).exp())
                                    * (1.0 - opacity);
                                color += (Vec3::new(red, green, blue) * shade
                                    + Vec3::splat(specular))
                                    * alpha;
                                opacity += alpha;
                            }
                        }
                    }
                    if style.is_projection() && distance > 0.0 {
                        let value = match style {
                            RenderStyle::Minip => minimum,
                            RenderStyle::Average => (total / distance) as f32,
                            _ => maximum,
                        };
                        let gray = window.gray(value, false).r();
                        *pixel = Color32::from_gray(gray);
                    } else if opacity > 0.003 {
                        let color = ((color / opacity - Vec3::splat(0.5)) * contrast
                            + Vec3::splat(0.5 + brightness))
                            .clamp(Vec3::ZERO, Vec3::ONE);
                        let color = if windowed.is_some() {
                            color.map(|x| if x <= 0.0031308 { 12.92 * x } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 })
                        } else {
                            color
                        };
                        let [r, g, b] = color
                        .to_array()
                        .map(|x| (x * 255.0) as u8);
                        *pixel = Color32::from_rgba_unmultiplied(r, g, b, (opacity * 255.0) as u8);
                    }
                }
            });
        image
    }

    #[cfg(all(test, not(target_os = "android")))]
    pub(crate) fn set_test_support(&self, mask: SupportMask) {
        assert!(self.support.set(Some(mask)).is_ok());
    }

    pub fn prepare_support_mask(&self) {
        self.support.get_or_init(|| SupportMask::detect(self));
    }

    pub fn support_mask_prepared(&self) -> bool {
        self.support.get().is_some()
    }

    pub fn support_mask(&self) -> Option<&SupportMask> {
        self.support.get()?.as_ref()
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Camera {
    pub yaw: f32,
    pub pitch: f32,
    pub zoom: f32,
    pub pan: [f32; 2],
}

impl Camera {
    pub fn render_span(self, diameter: f32) -> f32 {
        diameter * 0.88 / self.zoom
    }

    pub fn render_center(self, center: Vec3, right: Vec3, up: Vec3, span: f32) -> Vec3 {
        center + (up * self.pan[1] - right * self.pan[0]) * span
    }

    pub fn axes(self) -> (Vec3, Vec3, Vec3) {
        let direction = Vec3::new(
            self.yaw.sin() * self.pitch.cos(),
            self.yaw.cos() * self.pitch.cos(),
            self.pitch.sin(),
        );
        let right = Vec3::new(self.yaw.cos(), -self.yaw.sin(), 0.0);
        (direction, right, right.cross(direction).normalize())
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Crop {
    pub low: Vec3,
    pub high: Vec3,
}

impl Default for Crop {
    fn default() -> Self {
        Self {
            low: Vec3::ZERO,
            high: Vec3::ONE,
        }
    }
}

impl Crop {
    pub fn bounds(self, volume: &Volume) -> [Vec3; 2] {
        let span = volume.high - volume.low;
        [volume.low + span * self.low, volume.low + span * self.high]
    }

    pub fn surface_bounds(self, volume: &Volume) -> [Vec3; 2] {
        let [mut low, mut high] = self.bounds(volume);
        let (basis, _) = volume.voxel_affine();
        let border = (basis.x_axis.abs() + basis.y_axis.abs() + basis.z_axis.abs()) * 0.5;
        for axis in 0..3 {
            if self.low[axis] == 0.0 {
                low[axis] -= border[axis];
            }
            if self.high[axis] == 1.0 {
                high[axis] += border[axis];
            }
        }
        [low, high]
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Projection {
    pub camera: Camera,
    pub style: RenderStyle,
    pub window: Window,
    pub transfer: Transfer,
    pub crop: Crop,
    pub interactive: bool,
    pub hide_support: bool,
    pub smoothing: f32,
    pub profile: Profile,
    pub step_factor: f32,
    pub slab_mm: f32,
    pub brightness: f32,
    pub contrast: f32,
}

impl Projection {
    pub(crate) fn material(self) -> (crate::lut::MaterialCurve, [f32; 2]) {
        (self.transfer.material(), self.transfer.domain())
    }

    pub(crate) fn windowed(self) -> Option<crate::lut::Windowed> {
        (self.style == RenderStyle::Vr).then(|| self.transfer.preset.windowed()).flatten()
    }

    /// Physical sample spacing shared by the two GPU volume paths.
    /// The fragment shader handles the budget after clipping each ray.
    pub(crate) fn requested_step(self, volume: &Volume) -> f32 {
        let detail = if self.interactive {
            0.86
        } else if self.profile == Profile::Advanced {
            0.40
        } else {
            0.63
        };
        let factor = if self.step_factor.is_finite() && self.step_factor > 0.0 {
            self.step_factor
        } else {
            1.0
        };
        volume.spacing().min_element() * detail * factor
    }
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            yaw: 0.48,
            pitch: -0.19,
            zoom: 1.25,
            pan: [0.0; 2],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderStyle {
    Vr,
    Mip,
    Minip,
    Average,
    Surface,
}

impl RenderStyle {
    pub fn is_projection(self) -> bool {
        matches!(self, Self::Mip | Self::Minip | Self::Average)
    }

    pub fn shader_mode(self) -> u32 {
        match self {
            Self::Vr | Self::Surface => 0,
            Self::Mip => 1,
            Self::Minip => 2,
            Self::Average => 3,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Vr => "DVR",
            Self::Mip => "MIP",
            Self::Minip => "MinIP",
            Self::Average => "AIP",
            Self::Surface => tr("Поверхность", "Surface"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_dimensions_are_validated_without_a_fixed_voxel_ceiling() {
        let pixels: std::sync::Arc<[f32]> = vec![0.0; 512 * 512].into();
        let slices = (0..1600)
            .map(|z| {
                (
                    Geometry {
                        origin: Vec3::new(0.0, 0.0, z as f32),
                        column: Vec3::X,
                        row: Vec3::Y,
                        spacing: [1.0, 1.0],
                    },
                    VoxelPlane {
                        values: pixels.clone(),
                        hu: false,
                        padding: None,
                    },
                )
            })
            .collect();
        let volume = Volume::from_slices([512, 512], slices, 0.0, 0.0).unwrap();
        assert_eq!(volume.size, [512, 512, 1600]);
    }

    #[test]
    fn thicker_slab_averages_signal_and_ignores_samples_outside_the_stack() {
        let geometry = Geometry {
            origin: Vec3::ZERO,
            column: Vec3::X,
            row: Vec3::Y,
            spacing: [1.0; 2],
        };
        let volume = Volume::new(
            [2, 2, 3],
            geometry,
            Vec3::Z,
            [0.0, 90.0, 0.0]
                .map(|value| VoxelPlane {
                    values: Arc::from([value; 4]),
                    hu: true,
                    padding: None,
                })
                .into(),
            -1024.0,
            1024.0,
        );
        assert_eq!(volume.slab_hu(Vec3::Z, Vec3::Z, 0.0), Some(90.0));
        assert_eq!(volume.slab_hu(Vec3::Z, Vec3::Z, 3.0), Some(30.0));
        assert_eq!(volume.slab_hu(Vec3::ZERO, Vec3::Z, 3.0), Some(45.0));
    }

    #[test]
    fn masks_separate_table_only_for_rendering() {
        let geometry = Geometry {
            origin: Vec3::ZERO,
            column: Vec3::X,
            row: Vec3::Y,
            spacing: [1.0; 2],
        };
        let voxels: Arc<[f32]> = (0..48 * 48)
            .map(|i| {
                let x = i % 48;
                let y = i / 48;
                if (x - 24_i32).pow(2) + (y - 21_i32).pow(2) < 14_i32.pow(2) {
                    300.0
                } else if (41..=43).contains(&y) && (3..=45).contains(&x) {
                    500.0
                } else {
                    -1024.0
                }
            })
            .collect::<Vec<_>>()
            .into();
        let volume = Volume::new(
            [48, 48, 8],
            geometry,
            Vec3::Z,
            (0..8)
                .map(|_| VoxelPlane {
                    values: voxels.clone(),
                    hu: true,
                    padding: None,
                })
                .collect(),
            -1024.0,
            1024.0,
        );
        volume.prepare_support_mask();
        let mask = volume.support_mask().unwrap();
        let table = Vec3::new(24.0, 42.0, 3.0);
        let size = Vec3::new(47.0, 47.0, 7.0);
        assert!(mask.excludes(table / size));
        assert!(!mask.excludes(Vec3::new(24.0, 22.0, 3.0) / size));
        assert_eq!(volume.sample_hu(table), Some(500.0));
    }

    #[test]
    fn tilted_reformat_uses_voxel_affine_and_the_selected_world_point() {
        let volume = Volume::new(
            [5, 6, 7],
            Geometry {
                origin: Vec3::new(10.0, 18.0, -42.0),
                column: Vec3::X,
                row: Vec3::Y,
                spacing: [0.8, 1.5],
            },
            Vec3::new(0.3, 0.0, 2.0),
            (0..7)
                .map(|z| VoxelPlane {
                    values: (0..30)
                        .map(|i| (i % 5 + 5 * (i / 5) + 20 * z) as f32)
                        .collect(),
                    hu: true,
                    padding: None,
                })
                .collect(),
            0.0,
            200.0,
        );
        let cross = Vec3::new(12.2, 21.75, -36.0);
        let mut planes = crate::oblique::ObliquePlanes::default();
        planes.rotate_in_view(Plane::Coronal, 0.58);
        let geometry = planes.field(&volume, Plane::Axial);
        let [u, v] = geometry.uv(cross);
        let point = geometry.point(cross, u, v);
        assert!(point.abs_diff_eq(cross, 1e-5));
        let position = volume.voxel_position(point);
        let expected = position.x + 5.0 * position.y + 20.0 * position.z;
        assert!((volume.sample_hu(point).unwrap() - expected).abs() < 1e-4);
        let stack = geometry.stack(&volume, cross);
        for index in [0, stack.count - 1] {
            let endpoint = cross + geometry.normal * stack.offset(index);
            assert!(volume.clamp_to_data(endpoint).abs_diff_eq(endpoint, 1e-4));
        }
    }

    #[test]
    fn gantry_tilt_preserves_voxel_positions() {
        let first = Geometry {
            origin: Vec3::ZERO,
            column: Vec3::X,
            row: Vec3::Y,
            spacing: [1.0, 1.0],
        };
        let second = Geometry {
            origin: Vec3::new(0.0, 0.5, 1.0),
            ..first
        };
        let voxels = |value| VoxelPlane {
            values: Arc::from([value; 4]),
            hu: true,
            padding: None,
        };
        let volume = Volume::from_slices(
            [2, 2],
            vec![(first, voxels(10.0)), (second, voxels(30.0))],
            -1024.0,
            1024.0,
        )
        .unwrap();
        assert_eq!(volume.sample_hu(Vec3::new(0.0, 1.5, 1.0)), Some(30.0));
        assert_eq!(volume.sample_hu(Vec3::new(0.0, 1.25, 0.5)), Some(20.0));
        assert_eq!(volume.sample_hu(Vec3::new(0.0, 0.1, 1.0)), None);
    }

    #[test]
    fn orders_oblique_slices_and_interpolates_in_patient_coordinates() {
        let column = Vec3::new(1.0, 1.0, 0.0).normalize();
        let row = Vec3::Z;
        let normal = column.cross(row);
        let base = Geometry {
            origin: Vec3::new(-10.0, 5.0, 7.0),
            column,
            row,
            spacing: [0.6, 0.9],
        };
        let shifted = |distance| Geometry {
            origin: base.origin + normal * distance,
            ..base
        };
        let lower = [0.0, 2.0, 4.0, 6.0];
        let middle = [20.0, 22.0, 24.0, 26.0];
        let upper = [40.0, 42.0, 44.0, 46.0];
        let plane = |data: &[f32]| VoxelPlane {
            values: Arc::from(data),
            hu: true,
            padding: None,
        };
        let volume = Volume::from_slices(
            [2, 2],
            vec![
                (shifted(4.0), plane(&upper)),
                (base, plane(&lower)),
                (shifted(2.0), plane(&middle)),
            ],
            -1000.0,
            1000.0,
        )
        .unwrap();
        let patient_point = base.origin + column * 0.3 + row * 0.45 + normal;
        assert!((volume.sample(patient_point) - 13.0).abs() < 0.001);
        assert_eq!(volume.sample_hu(patient_point).map(f32::round), Some(13.0));
        assert_eq!(volume.sample_hu(Vec3::splat(500.0)), None);
        assert!(
            Volume::from_slices(
                [2, 2],
                vec![
                    (base, plane(&lower)),
                    (shifted(3.0), plane(&middle)),
                    (shifted(4.0), plane(&upper))
                ],
                -1000.0,
                1000.0,
            )
            .is_err()
        );
    }
}
