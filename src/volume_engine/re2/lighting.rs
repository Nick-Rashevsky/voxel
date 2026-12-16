use glam::Vec3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LightingMode {
    #[default]
    Profile,
    Unlit,
    Ambient,
    Diffuse,
    Relief,
    Local,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Lighting {
    pub mode: LightingMode,
    pub direction: Option<Vec3>,
    pub coefficients: [f32; 4],
}

impl Default for Lighting {
    fn default() -> Self {
        Self {
            mode: LightingMode::Profile,
            direction: None,
            coefficients: [0.26, 0.72, 0.065, 24.0],
        }
    }
}

impl Lighting {
    pub(crate) const RELIEF: [f32; 4] = [0.14, 0.86, 0.0, 20.0];

    pub fn from_environment() -> Self {
        let defaults = Self::default();
        let mode = match std::env::var("VOXEL_RE2_LIGHTING").as_deref() {
            Ok("unlit") => LightingMode::Unlit,
            Ok("ambient") => LightingMode::Ambient,
            Ok("diffuse") => LightingMode::Diffuse,
            Ok("relief") => LightingMode::Relief,
            Ok("local") => LightingMode::Local,
            _ => defaults.mode,
        };
        let direction = std::env::var("VOXEL_RE2_LIGHT_DIRECTION")
            .ok()
            .and_then(|value| Self::parse_direction(&value));
        let names = [
            "VOXEL_RE2_LIGHT_AMBIENT",
            "VOXEL_RE2_LIGHT_DIFFUSE",
            "VOXEL_RE2_LIGHT_SPECULAR",
            "VOXEL_RE2_LIGHT_SHININESS",
        ];
        let default_coefficients = if mode == LightingMode::Relief { Self::RELIEF } else { defaults.coefficients };
        let coefficients = std::array::from_fn(|i| {
            std::env::var(names[i])
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(default_coefficients[i])
        });
        Self {
            mode,
            direction,
            coefficients,
        }
    }

    fn parse_direction(value: &str) -> Option<Vec3> {
        let mut fields = value.split(',').map(|part| part.trim().parse::<f32>().ok());
        let vector = Vec3::new(fields.next()??, fields.next()??, fields.next()??);
        if fields.next().is_some() {
            return None;
        }
        Self::unit(vector)
    }

    fn unit(direction: Vec3) -> Option<Vec3> {
        let max = direction.abs().max_element();
        (direction.is_finite() && max >= 1e-20).then(|| (direction / max).normalize())
    }

    pub(super) fn uniform(self, view_direction: Vec3, detailed: bool) -> ([f32; 4], [f32; 4]) {
        let mode = match self.mode {
            LightingMode::Profile if detailed => LightingMode::Local,
            LightingMode::Profile => LightingMode::Diffuse,
            mode => mode,
        };
        let mut coefficients = std::array::from_fn(|i| {
            let value = self.coefficients[i];
            let [low, high] = if i == 3 { [1.0, 128.0] } else { [0.0, 1.0] };
            if value.is_finite() {
                value.clamp(low, high)
            } else {
                Self::default().coefficients[i]
            }
        });
        if mode != LightingMode::Local {
            coefficients[2] = 0.0;
        }
        if matches!(mode, LightingMode::Ambient | LightingMode::Unlit) {
            coefficients[1] = 0.0;
        }
        let direction = self
            .direction
            .and_then(Self::unit)
            .or_else(|| Self::unit(-view_direction))
            .unwrap_or(Vec3::ZERO);
        (
            direction
                .extend(f32::from(u8::from(mode != LightingMode::Unlit)))
                .to_array(),
            coefficients,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directions_coefficients_and_modes_are_finite() {
        let light = Lighting::default();
        assert_eq!(light.uniform(Vec3::X, false).0, [-1.0, 0.0, 0.0, 1.0]);
        assert_eq!(light.uniform(Vec3::Y, true).0, [0.0, -1.0, 0.0, 1.0]);
        assert_eq!(light.uniform(Vec3::X, false).1[2], 0.0);
        assert!(light.uniform(Vec3::X, true).1[2] > 0.0);
        assert_eq!(Lighting::parse_direction("3, 0, 0"), Some(Vec3::X));
        assert_eq!(Lighting::parse_direction("0,0,0"), None);
        assert_eq!(Lighting::parse_direction("inf,0,0"), None);
        assert_eq!(Lighting::parse_direction("nan,0,0"), None);
        assert_eq!(Lighting::parse_direction("1,2,3,4"), None);
        let invalid = Lighting {
            mode: LightingMode::Local,
            direction: Some(Vec3::splat(f32::INFINITY)),
            coefficients: [f32::NAN, -1.0, 2.0, f32::INFINITY],
        };
        assert_eq!(
            invalid.uniform(Vec3::X, true),
            ([-1.0, 0.0, 0.0, 1.0], [0.26, 0.0, 1.0, 24.0])
        );
        let directional = Lighting {
            direction: Some(Vec3::Z),
            ..light
        };
        assert_eq!(
            directional.uniform(Vec3::Y, false).0,
            directional.uniform(Vec3::X, false).0
        );
    }
}
