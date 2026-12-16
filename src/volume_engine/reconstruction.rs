use crate::i18n::tr;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Slab {
    #[default]
    Average,
    Maximum,
    Minimum,
}

impl Slab {
    pub const ALL: [Self; 3] = [Self::Average, Self::Maximum, Self::Minimum];

    pub fn label(self) -> &'static str {
        match self {
            Self::Average => tr("Среднее (AIP)", "Average (AIP)"),
            Self::Maximum => "MIP",
            Self::Minimum => "MinIP",
        }
    }

    pub fn reduce(self, values: impl Iterator<Item = f32>) -> Option<f32> {
        let mut count = 0;
        let mut total = 0.0_f64;
        let mut minimum = f32::INFINITY;
        let mut maximum = f32::NEG_INFINITY;
        for value in values.filter(|value| value.is_finite()) {
            count += 1;
            total += f64::from(value);
            minimum = minimum.min(value);
            maximum = maximum.max(value);
        }
        (count > 0).then(|| match self {
            Self::Average => (total / f64::from(count)) as f32,
            Self::Minimum => minimum,
            Self::Maximum => maximum,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slabs_ignore_invalid_and_distinguish_projection_modes() {
        let samples = [-900.0, f32::NAN, 100.0, 500.0];
        assert_eq!(Slab::Maximum.reduce(samples.into_iter()), Some(500.0));
        assert_eq!(Slab::Minimum.reduce(samples.into_iter()), Some(-900.0));
        assert_eq!(Slab::Average.reduce(samples.into_iter()), Some(-100.0));
        assert_eq!(Slab::Maximum.reduce([f32::NAN].into_iter()), None);
    }
}
