//! Registered segmentation surfaces in DICOM patient coordinates (LPS, mm).

use crate::{i18n::tr, volume::Volume};
use anyhow::{Context, Result, bail, ensure};
use eframe::egui::{Color32, ColorImage, ecolor::Hsva};
use glam::{Mat3, Vec3};
use rayon::prelude::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const MAX_MASK_BYTES: usize = 384 * 1024 * 1024;
const MAX_VERTICES: usize = 900_000;
const MAX_CELL_VERTICES: usize = 6 * 2 * 3;
const TETRAHEDRA: [[usize; 4]; 6] = [
    [0, 1, 3, 7],
    [0, 3, 2, 7],
    [0, 2, 6, 7],
    [0, 6, 4, 7],
    [0, 4, 5, 7],
    [0, 5, 1, 7],
];

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub color: [f32; 3],
}

pub struct Surface {
    pub vertices: Vec<Vertex>,
    pub sampling: [usize; 3],
}

pub struct Segment {
    pub key: u16,
    pub id: i32,
    pub name: Option<String>,
    pub color: Color32,
    bounds: ([usize; 3], [usize; 3]),
}

pub struct SegmentMask {
    size: [usize; 3],
    labels: Vec<u8>,
    format: LabelFormat,
    basis: Mat3,
    inverse: Mat3,
    origin: Vec3,
    pub segments: Vec<Segment>,
}

#[derive(Clone, Copy)]
struct LabelFormat {
    bytes: usize,
    little: bool,
    signed: bool,
}

impl LabelFormat {
    fn key(self, label: &[u8]) -> u16 {
        if self.bytes == 1 {
            u16::from(label[0])
        } else if self.little {
            u16::from_le_bytes([label[0], label[1]])
        } else {
            u16::from_be_bytes([label[0], label[1]])
        }
    }

    fn id(self, key: u16) -> i32 {
        if self.signed {
            i32::from(key as i16)
        } else {
            i32::from(key)
        }
    }
}

struct Mask {
    size: [usize; 3],
    foreground: Vec<u8>,
}

impl SegmentMask {
    pub fn read(path: &Path, volume: &Volume, cancel: &AtomicBool) -> Result<Self> {
        let mut input = BufReader::new(File::open(path)?);
        let mut header = [0; 352];
        input.read_exact(&mut header)?;
        let little = i32::from_le_bytes(header[0..4].try_into()?) == 348;
        ensure!(
            little || i32::from_be_bytes(header[0..4].try_into()?) == 348,
            "NIfTI-1 header"
        );
        ensure!(&header[344..348] == b"n+1\0", "NIfTI-1 .nii");
        let short = |offset| {
            let b = [header[offset], header[offset + 1]];
            if little {
                i16::from_le_bytes(b)
            } else {
                i16::from_be_bytes(b)
            }
        };
        let float = |offset: usize| {
            let bytes = header[offset..offset + 4].try_into().unwrap();
            if little {
                f32::from_le_bytes(bytes)
            } else {
                f32::from_be_bytes(bytes)
            }
        };
        let size = [42, 44, 46].map(|offset| short(offset) as usize);
        ensure!(
            short(40) == 3 && size == volume.size,
            "{}",
            tr(
                "Размер сетки маски отличается от выбранной серии",
                "Mask grid dimensions differ from the selected series"
            )
        );
        ensure!(
            short(254) > 0 && header[123] & 7 == 2,
            "NIfTI-1 sform in mm"
        );
        let scale = float(112);
        ensure!(
            scale == 0.0 || (scale == 1.0 && float(116) == 0.0),
            "NIfTI label scaling must be identity"
        );
        let ras_column =
            |i: usize| Vec3::new(float(280 + i * 4), float(296 + i * 4), float(312 + i * 4));
        let lps_column = |i| ras_column(i) * Vec3::new(-1.0, -1.0, 1.0);
        let affine = Mat3::from_cols(lps_column(0), lps_column(1), lps_column(2));
        let origin = lps_column(3);
        let (expected, first) = volume.voxel_affine();
        let registered = (0..8).all(|corner| {
            let index = Vec3::from_array(std::array::from_fn(|axis| {
                if corner & (1 << axis) == 0 {
                    0.0
                } else {
                    (size[axis] - 1) as f32
                }
            }));
            (affine * index + origin).distance(expected * index + first) <= 0.15
        });
        ensure!(
            registered && (0..3).all(|i| affine.col(i).distance(expected.col(i)) <= 0.002),
            "{}",
            tr(
                "Маска не зарегистрирована в геометрии этой серии",
                "Mask is not registered to this series geometry"
            )
        );
        let bytes = match (short(70), short(72)) {
            (2, 8) => 1,
            (4 | 512, 16) => 2,
            _ => bail!("NIfTI-1 labels must be uint8, int16 or uint16"),
        };
        let offset = float(108);
        ensure!(
            offset.is_finite() && offset >= 352.0 && offset.fract() == 0.0,
            "NIfTI voxel offset"
        );
        let count: usize = size.iter().product();
        ensure!(
            count <= MAX_MASK_BYTES / bytes,
            "NIfTI mask exceeds memory limit"
        );
        let format = LabelFormat {
            bytes,
            little,
            signed: short(70) == 4,
        };
        let names = if header[348] != 0 {
            extension_names(&mut input, offset as u64, little)
        } else {
            BTreeMap::new()
        };
        input.seek(SeekFrom::Start(offset as u64))?;
        let mut labels = Vec::new();
        labels
            .try_reserve_exact(count * bytes)
            .context("NIfTI mask memory")?;
        let mut bounds = vec![None::<([usize; 3], [usize; 3])>; 1 << 16];
        let [width, height, _] = size;
        let mut chunk = vec![0_u8; 131072];
        while labels.len() < count * bytes {
            ensure!(!cancel.load(Ordering::Relaxed), "Segmentation canceled");
            let n = (count * bytes - labels.len()).min(chunk.len());
            let block = &mut chunk[..n];
            input.read_exact(block)?;
            let start = labels.len() / bytes;
            for (i, label) in block.chunks_exact(bytes).enumerate() {
                let key = format.key(label);
                if key != 0 {
                    let index = start + i;
                    let voxel = [
                        index % width,
                        index / width % height,
                        index / width / height,
                    ];
                    let (low, high) = bounds[usize::from(key)].get_or_insert((voxel, voxel));
                    for axis in 0..3 {
                        low[axis] = low[axis].min(voxel[axis]);
                        high[axis] = high[axis].max(voxel[axis]);
                    }
                }
            }
            labels.extend_from_slice(block);
        }
        let mut segments = bounds
            .into_iter()
            .enumerate()
            .skip(1)
            .filter_map(|(key, bounds)| {
                let bounds = bounds?;
                let key = key as u16;
                let id = format.id(key);
                let hue = (f64::from(key) * 0.6180339887498949).fract() as f32;
                Some(Segment {
                    key,
                    id,
                    name: names.get(&id).cloned(),
                    color: Hsva::new(hue, 0.76, 0.97, 1.0).into(),
                    bounds,
                })
            })
            .collect::<Vec<_>>();
        segments.sort_by_key(|segment| segment.id);
        ensure!(
            !segments.is_empty(),
            "{}",
            tr("Маска пуста", "The mask is empty")
        );
        Ok(Self {
            size,
            labels,
            format,
            basis: expected,
            inverse: expected.inverse(),
            origin: first,
            segments,
        })
    }

    fn segment_mask(&self, segment: &Segment, cancel: &AtomicBool) -> Result<Mask> {
        let (low, high) = segment.bounds;
        let size = std::array::from_fn(|axis| high[axis] - low[axis] + 1);
        let [width, height, _] = self.size;
        let bytes = self.format.bytes;
        let mut foreground = Vec::new();
        foreground
            .try_reserve_exact(size.iter().product())
            .context("Selected mask memory")?;
        for z in low[2]..=high[2] {
            ensure!(!cancel.load(Ordering::Relaxed), "Segmentation canceled");
            for y in low[1]..=high[1] {
                let start = ((z * height + y) * width + low[0]) * bytes;
                let row = &self.labels[start..start + size[0] * bytes];
                foreground.extend(
                    row.chunks_exact(bytes)
                        .map(|label| u8::from(self.format.key(label) == segment.key)),
                );
            }
        }
        Ok(Mask { size, foreground })
    }

    fn label(&self, voxel: Vec3) -> u16 {
        let voxel = voxel.round();
        let limit = Vec3::from_array(self.size.map(|n| n as f32));
        if !voxel.cmpge(Vec3::ZERO).all() || !voxel.cmplt(limit).all() {
            return 0;
        }
        let [x, y, z] = voxel.to_array().map(|n| n as usize);
        let start = ((z * self.size[1] + y) * self.size[0] + x) * self.format.bytes;
        self.format
            .key(&self.labels[start..start + self.format.bytes])
    }

    pub fn surface(&self, selection: &BTreeSet<u16>, cancel: &AtomicBool) -> Result<Surface> {
        let mut selected: Vec<_> = self
            .segments
            .iter()
            .filter(|segment| selection.contains(&segment.key))
            .collect();
        let mut output = Surface {
            vertices: Vec::new(),
            sampling: [1; 3],
        };
        selected.sort_unstable_by_key(|segment| {
            let (low, high) = segment.bounds;
            (0..3)
                .map(|axis| high[axis] - low[axis] + 1)
                .product::<usize>()
        });
        let count = selected.len();
        for (index, segment) in selected.into_iter().enumerate() {
            let budget = (MAX_VERTICES - output.vertices.len()) / (count - index);
            let mask = self.segment_mask(segment, cancel)?;
            let start = Vec3::from_array(segment.bounds.0.map(|n| n as f32));
            let origin = self.origin + self.basis * start;
            let mut surface = Surface::build(mask, self.basis, origin, budget, cancel)?;
            let color = [segment.color.r(), segment.color.g(), segment.color.b()]
                .map(|channel| f32::from(channel) / 255.0);
            for vertex in &mut surface.vertices {
                vertex.color = color;
            }
            output
                .vertices
                .try_reserve(surface.vertices.len())
                .context("Segmentation mesh memory")?;
            output.vertices.append(&mut surface.vertices);
            for axis in 0..3 {
                output.sampling[axis] = output.sampling[axis].max(surface.sampling[axis]);
            }
        }
        Ok(output)
    }
}

pub struct SegmentOverlay {
    mask: Arc<SegmentMask>,
    colors: Vec<Color32>,
}

impl SegmentOverlay {
    pub fn new(mask: Arc<SegmentMask>, selection: &BTreeSet<u16>) -> Self {
        let mut colors = vec![Color32::TRANSPARENT; 1 << 16];
        for segment in &mask.segments {
            if selection.contains(&segment.key) {
                colors[usize::from(segment.key)] = segment.color;
            }
        }
        Self { mask, colors }
    }

    pub fn paint(&self, image: &mut ColorImage, point: impl Fn(usize, usize) -> Vec3 + Sync) {
        let width = image.size[0];
        image
            .pixels
            .par_chunks_mut(width)
            .enumerate()
            .for_each(|(y, line)| {
                for (x, pixel) in line.iter_mut().enumerate() {
                    let voxel = self.mask.inverse * (point(x, y) - self.mask.origin);
                    let color = self.colors[usize::from(self.mask.label(voxel))];
                    if color != Color32::TRANSPARENT {
                        let mix = |a, b| ((u16::from(a) * 3 + u16::from(b) * 2 + 2) / 5) as u8;
                        *pixel = Color32::from_rgb(
                            mix(pixel.r(), color.r()),
                            mix(pixel.g(), color.g()),
                            mix(pixel.b(), color.b()),
                        );
                    }
                }
            });
    }
}

fn extension_names(
    input: &mut (impl Read + Seek),
    offset: u64,
    little: bool,
) -> BTreeMap<i32, String> {
    // Bound optional metadata independently of the voxel buffer. Other extensions remain opaque.
    const MAX_METADATA: u64 = 1024 * 1024;
    if offset.saturating_sub(352) > MAX_METADATA {
        return BTreeMap::new();
    }
    let mut position = 352;
    let mut names = BTreeMap::new();
    while position + 8 <= offset {
        let mut header = [0_u8; 8];
        if input.read_exact(&mut header).is_err() {
            break;
        }
        let number = if little {
            i32::from_le_bytes
        } else {
            i32::from_be_bytes
        };
        let length = number(header[..4].try_into().unwrap());
        let code = number(header[4..].try_into().unwrap());
        if length < 16 || length % 16 != 0 || position + length as u64 > offset {
            break;
        }
        position += length as u64;
        if code != 0 {
            if input.seek(SeekFrom::Start(position)).is_err() {
                break;
            }
            continue;
        }
        let mut data = vec![0; length as usize - 8];
        if input.read_exact(&mut data).is_err() {
            break;
        }
        let content = data.split(|&byte| byte == 0).next().unwrap_or_default();
        names.extend(caret_labels(content));
    }
    names
}

fn caret_labels(bytes: &[u8]) -> BTreeMap<i32, String> {
    use quick_xml::{Reader, events::Event};
    let mut xml = Reader::from_reader(bytes);
    let mut names = BTreeMap::new();
    let mut caret = false;
    let mut table = false;
    let mut label: Option<(i32, String)> = None;
    loop {
        match xml.read_event() {
            Ok(Event::Start(tag)) => match tag.name().as_ref() {
                b"CaretExtension" => caret = true,
                b"LabelTable" if caret => table = true,
                b"Label" if table => {
                    label = tag
                        .attributes()
                        .flatten()
                        .find(|attribute| attribute.key.as_ref() == b"Key")
                        .and_then(|attribute| {
                            std::str::from_utf8(&attribute.value).ok()?.parse().ok()
                        })
                        .map(|id| (id, String::new()));
                }
                _ => {}
            },
            Ok(Event::Text(value)) => {
                if let (Some((_, name)), Ok(text)) = (&mut label, value.decode()) {
                    name.push_str(&text);
                }
            }
            Ok(Event::CData(value)) => {
                if let (Some((_, name)), Ok(text)) = (&mut label, value.decode()) {
                    name.push_str(&text);
                }
            }
            Ok(Event::End(tag)) => match tag.name().as_ref() {
                b"Label" => {
                    if let Some((id, name)) = label.take() {
                        let name = name.replace('_', " ");
                        let name: String = name
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .chars()
                            .take(120)
                            .collect();
                        if !name.is_empty() {
                            names.insert(id, name);
                        }
                    }
                }
                b"LabelTable" => table = false,
                b"CaretExtension" => caret = false,
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    names
}

impl Mask {
    fn contains(&self, [x, y, z]: [i32; 3]) -> bool {
        let [x, y, z] = [x, y, z].map(|n| n as usize);
        let [w, h, d] = self.size;
        x < w && y < h && z < d && self.foreground[(z * h + y) * w + x] != 0
    }
    fn bounds(&self, cancel: &AtomicBool) -> Result<([i32; 3], [i32; 3])> {
        let [w, h, _] = self.size;
        let mut low = self.size.map(|n| n as i32);
        let mut high = [-1; 3];
        for (z, layer) in self.foreground.chunks_exact(w * h).enumerate() {
            ensure!(!cancel.load(Ordering::Relaxed), "Segmentation canceled");
            for (y, row) in layer.chunks_exact(w).enumerate() {
                if let Some(x) = memchr::memchr(1, row) {
                    let last = memchr::memrchr(1, row).unwrap();
                    let start = [x as i32, y as i32, z as i32];
                    let end = [last as i32, y as i32, z as i32];
                    for axis in 0..3 {
                        low[axis] = low[axis].min(start[axis]);
                        high[axis] = high[axis].max(end[axis]);
                    }
                }
            }
        }
        ensure!(high[2] >= 0, "{}", tr("Маска пуста", "The mask is empty"));
        Ok((low, high))
    }

    fn coarsen(&self, factors: [usize; 3], cancel: &AtomicBool) -> Result<Self> {
        let [fx, fy, fz] = factors;
        let [w, h, _] = self.size;
        let size = std::array::from_fn(|axis| self.size[axis].div_ceil(factors[axis]));
        let [out_w, out_h, _] = size;
        let count = size.iter().product();
        let mut foreground = Vec::new();
        foreground
            .try_reserve_exact(count)
            .context("Reduced mask memory")?;
        foreground.resize(count, 0);
        for (z, layer) in self.foreground.chunks_exact(w * h).enumerate() {
            ensure!(!cancel.load(Ordering::Relaxed), "Segmentation canceled");
            for (y, row) in layer.chunks_exact(w).enumerate() {
                let dst = (z / fz * out_h + y / fy) * out_w;
                // Keep a block occupied if it contains even one labeled voxel.
                for (pixel, samples) in foreground[dst..dst + out_w].iter_mut().zip(row.chunks(fx))
                {
                    *pixel |= u8::from(samples.contains(&1));
                }
            }
        }
        Ok(Self { size, foreground })
    }
}

impl Surface {
    fn build(
        mut mask: Mask,
        basis: Mat3,
        origin: Vec3,
        budget: usize,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        let original = mask.size;
        let spacing = [basis.x_axis, basis.y_axis, basis.z_axis].map(Vec3::length);
        let mut sampling = [1; 3];
        loop {
            if let Some(vertices) =
                Self::triangulate(&mask, original, sampling, basis, origin, budget, cancel)?
            {
                return Ok(Self { vertices, sampling });
            }

            let pitch: [f32; 3] = std::array::from_fn(|axis| {
                if mask.size[axis] > 1 {
                    spacing[axis] * sampling[axis] as f32
                } else {
                    f32::INFINITY
                }
            });
            let smallest = pitch.into_iter().fold(f32::INFINITY, f32::min);
            ensure!(smallest.is_finite(), "Segmentation mesh budget");
            let factors = pitch.map(|step| if step <= smallest * 1.5 { 2 } else { 1 });
            mask = mask.coarsen(factors, cancel)?;
            for axis in 0..3 {
                sampling[axis] *= factors[axis];
            }
        }
    }

    fn triangulate(
        mask: &Mask,
        original: [usize; 3],
        sampling: [usize; 3],
        basis: Mat3,
        origin: Vec3,
        budget: usize,
        cancel: &AtomicBool,
    ) -> Result<Option<Vec<Vertex>>> {
        let (low, high) = mask.bounds(cancel)?;
        let coordinates: [Vec<f32>; 3] = std::array::from_fn(|axis| {
            (-1..=mask.size[axis] as i32)
                .map(|index| sample_center(index, original[axis], sampling[axis]))
                .collect()
        });
        let mut vertices = Vec::new();
        for z in low[2] - 1..=high[2] {
            ensure!(!cancel.load(Ordering::Relaxed), "Segmentation canceled");
            for y in low[1] - 1..=high[1] {
                for x in low[0] - 1..=high[0] {
                    let positions = std::array::from_fn::<_, 8, _>(|i| {
                        [
                            x + (i & 1) as i32,
                            y + ((i >> 1) & 1) as i32,
                            z + ((i >> 2) & 1) as i32,
                        ]
                    });
                    let inside = positions.map(|p| mask.contains(p));
                    if inside.iter().all(|value| *value == inside[0]) {
                        continue;
                    }
                    let remaining = budget - vertices.len();
                    if remaining < MAX_CELL_VERTICES {
                        return Ok(None);
                    }
                    if vertices.capacity() - vertices.len() < MAX_CELL_VERTICES {
                        vertices
                            .try_reserve_exact(remaining.min(16_384))
                            .context("Segmentation mesh memory")?;
                    }
                    let world = positions.map(|p| {
                        let index = Vec3::from_array(std::array::from_fn(|axis| {
                            coordinates[axis][(p[axis] + 1) as usize]
                        }));
                        origin + basis * index
                    });
                    for tetra in TETRAHEDRA {
                        let mut inner = [Vec3::ZERO; 4];
                        let mut outer = [Vec3::ZERO; 4];
                        let (mut ni, mut no) = (0, 0);
                        for index in tetra {
                            if inside[index] {
                                inner[ni] = world[index];
                                ni += 1;
                            } else {
                                outer[no] = world[index];
                                no += 1;
                            }
                        }
                        if ni == 0 || no == 0 {
                            continue;
                        }
                        let mut triangle = |a: Vec3, mut b: Vec3, mut c: Vec3| {
                            let mut normal = (b - a).cross(c - a).normalize_or_zero();
                            if normal.dot(outer[0] - inner[0]) < 0.0 {
                                std::mem::swap(&mut b, &mut c);
                                normal = -normal;
                            }
                            vertices.extend([a, b, c].map(|position| Vertex {
                                position: position.to_array(),
                                normal: normal.to_array(),
                                color: [0.0; 3],
                            }));
                        };
                        let midpoint = |a, b| (a + b) * 0.5;
                        if ni == 1 {
                            triangle(
                                midpoint(inner[0], outer[0]),
                                midpoint(inner[0], outer[1]),
                                midpoint(inner[0], outer[2]),
                            );
                        } else if no == 1 {
                            triangle(
                                midpoint(outer[0], inner[0]),
                                midpoint(outer[0], inner[1]),
                                midpoint(outer[0], inner[2]),
                            );
                        } else {
                            let [a, b, c, d] = [
                                midpoint(inner[0], outer[0]),
                                midpoint(inner[0], outer[1]),
                                midpoint(inner[1], outer[0]),
                                midpoint(inner[1], outer[1]),
                            ];
                            triangle(a, b, c);
                            triangle(b, d, c);
                        }
                    }
                }
            }
        }
        Ok(Some(vertices))
    }
}

fn sample_center(index: i32, size: usize, stride: usize) -> f32 {
    let blocks = size.div_ceil(stride);
    let block = index.clamp(0, blocks as i32 - 1) as usize;
    let start = block * stride;
    let end = (start + stride).min(size);
    let center = (start + end - 1) as f32 * 0.5;
    // Reflect the exterior sample about the real voxel boundary, including a partial last block.
    if index < 0 {
        -1.0 - center
    } else if index as usize == blocks {
        2.0 * size as f32 - 1.0 - center
    } else {
        center
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::volume::{Geometry, VoxelPlane};
    use std::{io::Write, sync::Arc};

    #[test]
    fn nifti_surface_uses_patient_mm_and_validates_registration() {
        let slices = (0..3)
            .map(|z| {
                (
                    Geometry {
                        origin: Vec3::new(10.0, 20.0, 30.0 + z as f32 * 4.0),
                        column: Vec3::X,
                        row: Vec3::Y,
                        spacing: [2.0, 3.0],
                    },
                    VoxelPlane {
                        values: Arc::from([0.0; 9]),
                        hu: true,
                        padding: None,
                    },
                )
            })
            .collect();
        let volume = Volume::from_slices([3, 3], slices, -1024.0, 1024.0).unwrap();
        let mut header = [0_u8; 352];
        header[..4].copy_from_slice(&348_i32.to_le_bytes());
        for (offset, value) in [
            (40, 3_i16),
            (42, 3),
            (44, 3),
            (46, 3),
            (70, 4),
            (72, 16),
            (254, 1),
        ] {
            header[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        }
        let xml = b"<CaretExtension><VolumeInformation Index=\"0\"><LabelTable><Label Key=\"1\"><![CDATA[lung_left]]></Label><Label Key=\"42\">Absent</Label></LabelTable></VolumeInformation></CaretExtension>";
        let extension_size = (8 + xml.len()).next_multiple_of(16);
        let mut extension = vec![0; extension_size];
        extension[..4].copy_from_slice(&(extension_size as u32).to_le_bytes());
        extension[8..8 + xml.len()].copy_from_slice(xml);
        for (offset, value) in [
            (108, (352 + extension_size) as f32),
            (280, -2.0),
            (292, -10.0),
            (300, -3.0),
            (308, -20.0),
            (320, 4.0),
            (324, 30.0),
        ] {
            header[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        header[123] = 2;
        header[344..348].copy_from_slice(b"n+1\0");
        header[348] = 1;
        let mut labels = [0_i16; 27];
        labels[13] = 1;
        labels[26] = -513;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&header).unwrap();
        file.write_all(&extension).unwrap();
        for label in labels {
            file.write_all(&label.to_le_bytes()).unwrap();
        }
        file.flush().unwrap();
        let cancel = AtomicBool::new(false);
        let mask = SegmentMask::read(file.path(), &volume, &cancel).unwrap();
        assert_eq!(
            mask.segments
                .iter()
                .map(|segment| segment.id)
                .collect::<Vec<_>>(),
            [-513, 1]
        );
        assert_eq!(mask.segments[0].name, None);
        assert_eq!(mask.segments[1].name.as_deref(), Some("lung left"));
        let mesh = mask.surface(&BTreeSet::from([1]), &cancel).unwrap();
        assert_eq!(mesh.sampling, [1; 3]);
        assert_eq!(mesh.vertices.len() % 3, 0);
        let (low, high) = mesh.vertices.iter().fold(
            (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(low, high), vertex| {
                let point = Vec3::from(vertex.position);
                (low.min(point), high.max(point))
            },
        );
        assert_eq!(low, Vec3::new(11.0, 21.5, 32.0));
        assert_eq!(high, Vec3::new(13.0, 24.5, 36.0));
        let other = mask
            .surface(&BTreeSet::from([(-513_i16) as u16]), &cancel)
            .unwrap();
        assert!(
            other
                .vertices
                .iter()
                .all(|vertex| vertex.position[0] >= 13.0)
        );
        assert!(
            other
                .vertices
                .iter()
                .any(|vertex| vertex.position[0] == 15.0)
        );
        let both = mask
            .surface(&BTreeSet::from([1, (-513_i16) as u16]), &cancel)
            .unwrap();
        assert_ne!(mesh.vertices[0].color, other.vertices[0].color);
        assert_eq!(
            both.vertices.len(),
            mesh.vertices.len() + other.vertices.len()
        );
        assert!(
            both.vertices
                .iter()
                .any(|v| v.color == mesh.vertices[0].color)
        );
        assert!(
            both.vertices
                .iter()
                .any(|v| v.color == other.vertices[0].color)
        );
        let overlay = SegmentOverlay::new(Arc::new(mask), &BTreeSet::from([1]));
        let mut image = ColorImage::filled([4, 1], Color32::GRAY);
        overlay.paint(&mut image, |x, _| match x {
            0 => Vec3::new(12.0, 23.0, 34.0),
            1 => Vec3::new(14.0, 26.0, 38.0),
            2 => Vec3::new(13.1, 23.0, 34.0),
            _ => Vec3::new(40.0, 20.0, 30.0),
        });
        assert_ne!(image.pixels[0], Color32::GRAY);
        assert_eq!(&image.pixels[1..], &[Color32::GRAY; 3]);
        file.seek(SeekFrom::Start(292)).unwrap();
        file.write_all(&(-20.0_f32).to_le_bytes()).unwrap();
        file.flush().unwrap();
        assert!(SegmentMask::read(file.path(), &volume, &cancel).is_err());
    }
    #[test]
    fn total_segmentation_mask_over_the_vertex_budget_opens_with_anisotropic_sampling() {
        let size = [156, 156, 96];
        let spacing = [0.8, 0.8, 2.5];
        let origin = Vec3::new(10.0, 20.0, -120.0);
        let [w, h, d] = size;
        let plane = Arc::<[f32]>::from(vec![20.0; w * h]);
        let slices = (0..d)
            .map(|z| {
                (
                    Geometry {
                        origin: origin + Vec3::Z * (z as f32 * spacing[2]),
                        column: Vec3::X,
                        row: Vec3::Y,
                        spacing: [spacing[0], spacing[1]],
                    },
                    VoxelPlane {
                        values: Arc::clone(&plane),
                        hu: true,
                        padding: None,
                    },
                )
            })
            .collect();
        let volume = Volume::from_slices([w, h], slices, -1024.0, 1024.0).unwrap();
        let mut labels = vec![0u16; w * h * d];
        for (label, x, y) in [(1, 6, 6), (5, 80, 6), (12, 6, 80), (24, 80, 80)] {
            for z in 8..72 {
                for row in y..y + 56 {
                    let base = (z * h + row) * w;
                    labels[base + x..base + x + 56].fill(label);
                }
            }
        }
        // A sub-block component near the edge survives the conservative reduction.
        let tiny = [154, 153, 93];
        labels[(tiny[2] * h + tiny[1]) * w + tiny[0]] = 101;
        let mut header = [0u8; 352];
        header[..4].copy_from_slice(&348i32.to_le_bytes());
        for (offset, value) in [
            (40, 3_i16),
            (42, w as i16),
            (44, h as i16),
            (46, d as i16),
            (70, 512),
            (72, 16),
            (254, 1),
        ] {
            header[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        }
        for (offset, value) in [
            (108, 352.0_f32),
            (112, 1.0),
            (280, -spacing[0]),
            (292, -origin.x),
            (300, -spacing[1]),
            (308, -origin.y),
            (320, spacing[2]),
            (324, origin.z),
        ] {
            header[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        header[123] = 2;
        header[344..348].copy_from_slice(b"n+1\0");
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&header).unwrap();
        let bytes: Vec<u8> = labels.into_iter().flat_map(u16::to_le_bytes).collect();
        file.write_all(&bytes).unwrap();
        file.flush().unwrap();

        let cancel = AtomicBool::new(false);
        let mask = SegmentMask::read(file.path(), &volume, &cancel).unwrap();
        let all = mask.segments.iter().map(|segment| segment.key).collect();
        let mesh = mask.surface(&all, &cancel).unwrap();
        assert!(mesh.sampling[0] > mesh.sampling[2]);
        assert_eq!(mesh.sampling[0], mesh.sampling[1]);
        assert!(mesh.vertices.len() <= MAX_VERTICES);
        assert!(mesh.vertices.len() > 100_000);
        let mut regions = [false; 5];
        for vertex in &mesh.vertices {
            let p = Vec3::from_array(vertex.position);
            assert!(p.is_finite() && Vec3::from_array(vertex.normal).is_finite());
            let index = volume.voxel_position(p);
            assert!(index.cmpge(Vec3::splat(-0.501)).all());
            assert!(
                index
                    .cmple(Vec3::from_array(size.map(|n| n as f32 - 0.499)))
                    .all()
            );
            if index.z > 91.0 {
                regions[4] = true;
            } else {
                let quadrant = usize::from(index.x > 70.0) + 2 * usize::from(index.y > 70.0);
                regions[quadrant] = true;
            }
        }
        assert!(regions.into_iter().all(|present| present));
    }

    #[test]
    fn reduced_grid_covers_partial_blocks_at_both_image_edges() {
        let (n, step) = (9, 4);
        let positions: Vec<_> = (-1..=3).map(|i| sample_center(i, n, step)).collect();
        assert_eq!(positions, [-2.5, 1.5, 5.5, 8.0, 9.0]);
        assert_eq!((positions[0] + positions[1]) * 0.5, -0.5);
        assert_eq!((positions[3] + positions[4]) * 0.5, 8.5);
    }
}
