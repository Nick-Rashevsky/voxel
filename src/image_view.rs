use eframe::egui::{Pos2, Rect, Vec2, emath::Rot2, pos2, vec2};

#[derive(Clone, Copy)]
pub struct ImageView {
    pub rect: Rect,
    pub rotation: Rot2,
}

impl From<Rect> for ImageView {
    fn from(rect: Rect) -> Self {
        Self {
            rect,
            rotation: Rot2::IDENTITY,
        }
    }
}

impl ImageView {
    pub fn new(rect: Rect, angle: f32) -> Self {
        Self {
            rect,
            rotation: Rot2::from_angle(angle),
        }
    }

    pub fn to_screen(self, uv: Pos2) -> Pos2 {
        self.rect.center() + self.rotation * ((uv - pos2(0.5, 0.5)) * self.rect.size())
    }

    pub fn unrotate(self, point: Pos2) -> Pos2 {
        self.rect.center() + self.rotation.inverse() * (point - self.rect.center())
    }

    pub fn uv(self, point: Pos2) -> Pos2 {
        ((self.unrotate(point) - self.rect.min) / self.rect.size()).to_pos2()
    }

    pub fn normalized(self, point: Pos2) -> Pos2 {
        self.uv(point).clamp(Pos2::ZERO, pos2(1.0, 1.0))
    }

    pub fn contains(self, point: Pos2) -> bool {
        self.rect.expand(0.001).contains(self.unrotate(point))
    }
}

pub fn fit_size(available: Vec2, aspect: f32, angle: f32) -> Vec2 {
    let (sin, cos) = angle.sin_cos();
    let (sin, cos) = (sin.abs(), cos.abs());
    let rotated = vec2(cos * aspect + sin, sin * aspect + cos);
    vec2(aspect, 1.0) * (available / rotated).min_elem().max(1.0)
}

pub fn turn(previous: Vec2, current: Vec2) -> Option<f32> {
    (previous.length_sq() > 100.0 && current.length_sq() > 100.0)
        .then(|| (previous.x * current.y - previous.y * current.x).atan2(previous.dot(current)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotated_display_preserves_image_coordinates_and_anisotropic_aspect() {
        let size = fit_size(vec2(320.0, 240.0), 2.0, std::f32::consts::FRAC_PI_2);
        assert!((size - vec2(240.0, 120.0)).length() < 0.001);
        let image = ImageView::new(
            Rect::from_center_size(pos2(100.0, 200.0), size),
            std::f32::consts::FRAC_PI_2,
        );
        let uv = pos2(0.25, 0.75);
        let screen = image.to_screen(uv);
        assert!(image.contains(screen));
        assert!((screen - pos2(70.0, 140.0)).length() < 0.001);
        assert!((image.normalized(screen) - uv).length() < 1e-6);
    }
}
