use super::surface::Surface;
use crate::{
    image_view::ImageView,
    volume::{Camera, Projection, RenderStyle, Volume},
};
use eframe::egui::{Pos2, Rect, pos2};
use glam::Vec3;

pub struct RulerView {
    image: ImageView,
    center: Vec3,
    direction: Vec3,
    right: Vec3,
    up: Vec3,
    span: f32,
}

impl RulerView {
    pub fn new(bounds: Rect, volume: &Volume, camera: Camera) -> Self {
        let (direction, right, up) = camera.axes();
        let span = camera.render_span((volume.high - volume.low).length());
        Self {
            image: bounds.into(),
            center: camera.render_center(volume.center(), right, up, span),
            direction,
            right,
            up,
            span,
        }
    }

    pub fn project(&self, point: Vec3) -> Pos2 {
        let delta = point - self.center;
        self.image.to_screen(pos2(
            0.5 + delta.dot(self.right) / self.span,
            0.5 - delta.dot(self.up) / self.span,
        ))
    }

    pub fn pick(
        &self,
        position: Pos2,
        volume: &Volume,
        projection: Projection,
        surface: Option<&Surface>,
    ) -> Option<Vec3> {
        if !self.image.contains(position) {
            return None;
        }
        let uv = self.image.uv(position);
        let base = self.center + (self.right * (uv.x - 0.5) + self.up * (0.5 - uv.y)) * self.span;
        match projection.style {
            RenderStyle::Vr => volume.pick_visible(base, self.direction, projection),
            RenderStyle::Surface => {
                let crop = projection.crop.surface_bounds(volume);
                surface?
                    .vertices
                    .chunks_exact(3)
                    .filter_map(|tri| {
                        intersect_triangle(
                            base,
                            self.direction,
                            tri[0].position.into(),
                            tri[1].position.into(),
                            tri[2].position.into(),
                        )
                    })
                    .filter(|(_, point)| {
                        point.cmpge(crop[0] - Vec3::splat(0.001)).all()
                            && point.cmple(crop[1] + Vec3::splat(0.001)).all()
                    })
                    .min_by(|(a, _), (b, _)| a.total_cmp(b))
                    .map(|(_, point)| point)
            }
            _ => None,
        }
    }
}

fn intersect_triangle(
    origin: Vec3,
    direction: Vec3,
    a: Vec3,
    b: Vec3,
    c: Vec3,
) -> Option<(f32, Vec3)> {
    let ab = b - a;
    let ac = c - a;
    let p = direction.cross(ac);
    let determinant = ab.dot(p);
    if determinant.abs() < 1.0e-6 {
        return None;
    }
    let offset = origin - a;
    let u = offset.dot(p) / determinant;
    let q = offset.cross(ab);
    let v = direction.dot(q) / determinant;
    if u < 0.0 || v < 0.0 || u + v > 1.0 {
        return None;
    }
    let distance = ac.dot(q) / determinant;
    Some((distance, origin + direction * distance))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ruler_picks_the_rendered_triangle_in_patient_coordinates() {
        let vertices = [
            Vec3::new(10.0, 20.0, 30.0),
            Vec3::new(16.0, 20.0, 30.0),
            Vec3::new(10.0, 20.0, 38.0),
        ];
        let [a, b, c] = vertices;
        let pick = |x, z| intersect_triangle(Vec3::new(x, 30.0, z), Vec3::Y, a, b, c);
        let (near, first) = pick(11.0, 31.0).unwrap();
        let (_, second) = pick(14.0, 32.0).unwrap();
        assert_eq!(near, -10.0);
        assert_eq!(first, Vec3::new(11.0, 20.0, 31.0));
        assert!((first.distance(second) - 10.0_f32.sqrt()).abs() < 1.0e-6);
        assert!(pick(15.0, 37.0).is_none());
    }
}
