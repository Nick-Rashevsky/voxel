use crate::volume::{Plane, Volume};
use glam::{Quat, Vec3};

#[derive(Clone, Copy)]
pub struct ObliquePlanes {
    orientation: Quat,
    roll: [f32; 3],
    revisions: [u64; 3],
}

impl Default for ObliquePlanes {
    fn default() -> Self {
        Self {
            orientation: Quat::IDENTITY,
            roll: [0.0; 3],
            revisions: [0; 3],
        }
    }
}

impl ObliquePlanes {
    pub fn reset(&mut self) {
        *self = Self {
            revisions: self.revisions.map(|revision| revision + 1),
            ..Self::default()
        };
    }

    pub fn revision(&self, plane: Plane) -> u64 {
        self.revisions[plane.index()]
    }

    pub fn normal(&self, plane: Plane) -> Vec3 {
        self.orientation * Vec3::AXES[plane.axes().2]
    }

    fn axes(&self, plane: Plane) -> (Vec3, Vec3) {
        let (u, v, _, reverse) = plane.axes();
        let right = self.orientation * Vec3::AXES[u];
        let down = self.orientation * Vec3::AXES[v] * if reverse { -1.0 } else { 1.0 };
        let (sin, cos) = self.roll[plane.index()].sin_cos();
        (right * cos + down * sin, down * cos - right * sin)
    }

    pub fn rotate_in_view(&mut self, plane: Plane, angle: f32) {
        let (right, down) = self.axes(plane);
        let turn = Quat::from_axis_angle(right.cross(down).normalize(), angle);
        self.orientation = (turn * self.orientation).normalize();
        // Keep this pane's image stationary while its two intersecting planes turn.
        self.roll[plane.index()] =
            (self.roll[plane.index()] - angle).rem_euclid(std::f32::consts::TAU);
        for other in Plane::ALL {
            if other != plane {
                self.revisions[other.index()] += 1;
            }
        }
    }

    pub fn field(&self, volume: &Volume, plane: Plane) -> ObliqueField {
        let (right, down) = self.axes(plane);
        let center = volume.center();
        let corners = volume.data_corners();
        let extent = [right, down].map(|axis| {
            let half = corners
                .into_iter()
                .map(|point| (point - center).dot(axis).abs())
                .fold(0.0_f32, f32::max);
            (2.0 * half).max(0.01)
        });
        ObliqueField {
            center,
            right,
            down,
            normal: self.normal(plane),
            extent,
        }
    }
}

#[derive(Clone, Copy)]
pub struct ObliqueField {
    center: Vec3,
    pub right: Vec3,
    pub down: Vec3,
    pub normal: Vec3,
    pub extent: [f32; 2],
}

impl ObliqueField {
    pub fn distance(self, point: Vec3) -> f32 {
        (point - self.center).dot(self.normal)
    }

    pub fn uv(self, point: Vec3) -> [f32; 2] {
        let relative = point - self.center;
        [
            0.5 + relative.dot(self.right) / self.extent[0],
            0.5 + relative.dot(self.down) / self.extent[1],
        ]
    }

    pub fn point(self, cross: Vec3, x: f32, y: f32) -> Vec3 {
        self.center
            + self.normal * self.distance(cross)
            + self.right * ((x - 0.5) * self.extent[0])
            + self.down * ((y - 0.5) * self.extent[1])
    }

    pub fn size(self, volume: &Volume, max_side: usize) -> [usize; 2] {
        let pitch = (self.extent[0].max(self.extent[1]) / (max_side - 1) as f32)
            .max(volume.spacing().min_element());
        self.extent
            .map(|extent| ((extent / pitch).ceil() as usize + 1).clamp(2, max_side))
    }

    pub fn stack(self, volume: &Volume, cross: Vec3) -> StackRange {
        let point = volume.voxel_position(cross);
        let axis = volume.voxel_delta(self.normal);
        let mut low = f32::NEG_INFINITY;
        let mut high = f32::INFINITY;
        for i in 0..3 {
            if axis[i].abs() > 1e-7 {
                let near = -point[i] / axis[i];
                let far = ((volume.size[i] - 1) as f32 - point[i]) / axis[i];
                low = low.max(near.min(far));
                high = high.min(near.max(far));
            }
        }
        let span = (high - low).max(0.0);
        let count = if span > 0.001 {
            (span * axis.length()).round().max(1.0) as usize + 1
        } else {
            1
        };
        StackRange { low, span, count }
    }

    pub fn crop_polygon(self, cross: Vec3, low: Vec3, high: Vec3) -> Vec<[f32; 2]> {
        let corners: [Vec3; 8] = std::array::from_fn(|i| {
            Vec3::new(
                if i & 1 == 0 { low.x } else { high.x },
                if i & 2 == 0 { low.y } else { high.y },
                if i & 4 == 0 { low.z } else { high.z },
            )
        });
        let position = self.distance(cross);
        let signed = corners.map(|corner| self.distance(corner) - position);
        let mut polygon = Vec::with_capacity(6);
        for i in 0..8 {
            if signed[i].abs() < 1e-4 {
                polygon.push(self.uv(corners[i]));
            }
            for mask in [1, 2, 4] {
                let j = i ^ mask;
                if i < j
                    && signed[i].abs() >= 1e-4
                    && signed[j].abs() >= 1e-4
                    && signed[i].is_sign_positive() != signed[j].is_sign_positive()
                {
                    polygon.push(
                        self.uv(corners[i].lerp(corners[j], signed[i] / (signed[i] - signed[j]))),
                    );
                }
            }
        }
        if polygon.len() < 3 {
            return Vec::new();
        }
        let mean = [
            polygon.iter().map(|p| p[0]).sum::<f32>() / polygon.len() as f32,
            polygon.iter().map(|p| p[1]).sum::<f32>() / polygon.len() as f32,
        ];
        let angle = |p: &[f32; 2]| (p[1] - mean[1]).atan2(p[0] - mean[0]);
        polygon.sort_by(|a, b| angle(a).total_cmp(&angle(b)));
        polygon
    }
}

#[derive(Clone, Copy)]
pub struct StackRange {
    low: f32,
    span: f32,
    pub count: usize,
}

impl StackRange {
    pub fn index(self) -> usize {
        if self.count <= 1 {
            0
        } else {
            ((-self.low / self.span).clamp(0.0, 1.0) * (self.count - 1) as f32).round() as usize
        }
    }

    pub fn offset(self, index: usize) -> f32 {
        if self.count <= 1 {
            0.0
        } else {
            self.low + self.span * (index as f32 / (self.count - 1) as f32)
        }
    }
}

pub fn orientation_label(direction: Vec3) -> String {
    let components = direction.to_array();
    let mut axes = [0, 1, 2];
    axes.sort_by(|&a, &b| components[b].abs().total_cmp(&components[a].abs()));
    axes.into_iter()
        .filter(|&i| components[i].abs() >= 0.18)
        .map(|i| {
            if components[i].is_sign_positive() {
                ['L', 'P', 'S'][i]
            } else {
                ['R', 'A', 'I'][i]
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn successive_turns_keep_planes_perpendicular_and_the_active_image_stationary() {
        let mut planes = ObliquePlanes::default();
        for (plane, angle) in [
            (Plane::Axial, 0.51),
            (Plane::Sagittal, -0.27),
            (Plane::Coronal, 1.01),
        ] {
            let (right, down) = planes.axes(plane);
            planes.rotate_in_view(plane, angle);
            let (rotated_right, rotated_down) = planes.axes(plane);
            assert!(right.abs_diff_eq(rotated_right, 1e-6));
            assert!(down.abs_diff_eq(rotated_down, 1e-6));
            let [a, b, c] = Plane::ALL.map(|plane| planes.normal(plane));
            assert!(a.dot(b).abs() < 1e-6 && b.dot(c).abs() < 1e-6 && a.dot(c).abs() < 1e-6);
        }
        assert!(!planes.normal(Plane::Axial).abs_diff_eq(Vec3::Z, 0.02));
    }
}
