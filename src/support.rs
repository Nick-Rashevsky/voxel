use crate::volume::Volume;
use glam::Vec3;
use rayon::prelude::*;

pub struct SupportMask {
    pub size: [usize; 3],
    pub removed: Vec<u8>,
}

#[derive(Clone, Copy)]
struct Component {
    count: usize,
    center: usize,
    low: [usize; 3],
    high: [usize; 3],
}

impl Component {
    fn new() -> Self {
        Self {
            count: 0,
            center: 0,
            low: [usize::MAX; 3],
            high: [0; 3],
        }
    }

    fn add(&mut self, point: [usize; 3], size: [usize; 3]) {
        self.count += 1;
        if (0..2).all(|axis| point[axis] * 4 >= size[axis] && point[axis] * 4 < size[axis] * 3) {
            self.center += 1;
        }
        for (axis, value) in point.into_iter().enumerate() {
            self.low[axis] = self.low[axis].min(value);
            self.high[axis] = self.high[axis].max(value);
        }
    }
}

impl SupportMask {
    pub fn detect(volume: &Volume) -> Option<Self> {
        if !volume.slices.iter().all(|slice| slice.hu) {
            return None;
        }
        let size = volume.size.map(|size| size.min(120));
        let [w, h, depth] = size;
        let plane = w * h;
        let unassigned = u32::MAX;
        let native_index = |axis: usize, cell: usize| {
            let last = size[axis].saturating_sub(1).max(1);
            (cell * (volume.size[axis] - 1) + last / 2) / last
        };
        let mut labels = vec![0; plane * depth];
        labels
            .par_chunks_mut(plane)
            .enumerate()
            .for_each(|(z, layer)| {
                let slice = &volume.slices[native_index(2, z)];
                for (i, label) in layer.iter_mut().enumerate() {
                    let index = native_index(1, i / w) * volume.size[0] + native_index(0, i % w);
                    let value = slice.values[index];
                    if value >= -450.0 && slice.contains_signal(value) {
                        *label = unassigned;
                    }
                }
            });
        let point_at = |index| [index % w, (index / w) % h, index / plane];
        let mut components = vec![Component::new()];
        let mut queue = Vec::new();
        for index in 0..labels.len() {
            if labels[index] != unassigned {
                continue;
            }
            let label = components.len() as u32;
            let mut component = Component::new();
            queue.clear();
            queue.push(index);
            labels[index] = label;
            let mut cursor = 0;
            while let Some(&voxel) = queue.get(cursor) {
                cursor += 1;
                let [x, y, z] = point_at(voxel);
                component.add([x, y, z], size);
                for neighbor in [
                    (x > 0).then(|| voxel - 1),
                    (x + 1 < w).then_some(voxel + 1),
                    (y > 0).then(|| voxel - w),
                    (y + 1 < h).then_some(voxel + w),
                    (z > 0).then(|| voxel - plane),
                    (z + 1 < depth).then_some(voxel + plane),
                ]
                .into_iter()
                .flatten()
                {
                    if labels[neighbor] == unassigned {
                        labels[neighbor] = label;
                        queue.push(neighbor);
                    }
                }
            }
            components.push(component);
        }
        let (body_id, body) = components
            .iter()
            .enumerate()
            .skip(1)
            .max_by_key(|(_, c)| (c.center, c.count))?;
        if body.center < (w * h * depth / 500).max(16) || body.high[2] == body.low[2] {
            return None;
        }
        let mut footprint = vec![Component::new(); depth];
        for (index, &label) in labels.iter().enumerate() {
            if label as usize == body_id {
                let [x, y, z] = point_at(index);
                footprint[z].add([x, y, z], size);
            }
        }

        let mut outside = vec![0; components.len()];
        let mut at_edge = vec![0; components.len()];
        for (index, &label) in labels.iter().enumerate() {
            let label = label as usize;
            if label == 0 || label == body_id {
                continue;
            }
            let point = point_at(index);
            let section = &footprint[point[2]];
            let envelope = if section.count == 0 { body } else { section };
            if (0..2).any(|axis| {
                point[axis] + 1 < envelope.low[axis] || point[axis] > envelope.high[axis] + 1
            }) {
                outside[label] += 1;
            }
            if (0..2)
                .any(|axis| point[axis] * 10 < size[axis] || point[axis] * 10 >= size[axis] * 9)
            {
                at_edge[label] += 1;
            }
        }
        let spacing = volume.spacing();
        let remove: Vec<_> = components
            .iter()
            .enumerate()
            .map(|(id, component)| {
                if id == 0 || id == body_id || outside[id] * 5 < component.count * 4 {
                    return false;
                }
                let [width, height, length] =
                    std::array::from_fn(|axis| component.high[axis] - component.low[axis] + 1);
                let mm_x = width as f32 * spacing.x * volume.size[0] as f32 / w as f32;
                let mm_y = height as f32 * spacing.y * volume.size[1] as f32 / h as f32;
                let support =
                    length >= depth.min(4) && width * 4 >= w && mm_y <= 24.0_f32.max(mm_x * 0.15);
                let small_peripheral_object =
                    component.count * 120 < body.count && at_edge[id] * 10 >= component.count * 9;
                support || small_peripheral_object
            })
            .collect();
        if !remove.iter().any(|&remove| remove) {
            return None;
        }
        let removed = labels
            .into_par_iter()
            .map(|label| if remove[label as usize] { 255 } else { 0 })
            .collect();
        Some(Self { size, removed })
    }

    pub fn excludes(&self, uv: Vec3) -> bool {
        if uv.cmplt(Vec3::ZERO).any() || uv.cmpgt(Vec3::ONE).any() {
            return false;
        }
        let point = uv.to_array();
        let [x, y, z] = std::array::from_fn(|axis| {
            ((self.size[axis] - 1) as f32 * point[axis]).round() as usize
        });
        self.removed[(z * self.size[1] + y) * self.size[0] + x] != 0
    }
}
