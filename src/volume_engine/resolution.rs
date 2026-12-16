use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Resolution {
    P256,
    #[default]
    P512,
    P768,
    P1024,
    P1536,
    P2048,
    Native,
}

impl Resolution {
    pub(crate) const OPTIONS: [Self; 7] = [
        Self::P256,
        Self::P512,
        Self::P768,
        Self::P1024,
        Self::P1536,
        Self::P2048,
        Self::Native,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::P256 => "256 × 256",
            Self::P512 => "512 × 512",
            Self::P768 => "768 × 768",
            Self::P1024 => "1024 × 1024",
            Self::P1536 => "1536 × 1536",
            Self::P2048 => "2048 × 2048",
            Self::Native => crate::i18n::tr("Размер окна (Native)", "Native"),
        }
    }

    pub(crate) fn pixels(self, native_side: u32) -> u32 {
        match self {
            Self::P256 => 256,
            Self::P512 => 512,
            Self::P768 => 768,
            Self::P1024 => 1024,
            Self::P1536 => 1536,
            Self::P2048 => 2048,
            Self::Native => native_side.max(1),
        }
    }
}

pub(crate) const FLOOR: u32 = 256;
pub(crate) const MIN_BYTES: usize = (FLOOR * FLOOR * 4) as usize;

pub(crate) fn bytes(side: u32) -> Option<usize> {
    (side as usize).checked_mul(side as usize)?.checked_mul(4)
}

pub(crate) fn maximum_side(requested: u32, limit: u32, budget: usize) -> u32 {
    let mut low = 0;
    let mut high = requested.min(limit);
    if bytes(high).is_some_and(|bytes| bytes <= budget) {
        return high;
    }
    while low < high {
        let middle = low + (high - low).div_ceil(2);
        if bytes(middle).is_some_and(|bytes| bytes <= budget) {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    low
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn viewport_and_target_pixels_are_independent() {
        assert_eq!(Resolution::default().pixels(1500), 512);
        assert_eq!(Resolution::Native.pixels(1500), 1500);
        assert_eq!(Resolution::Native.pixels(180), 180);
        assert_eq!(maximum_side(2048, 1024, usize::MAX), 1024);
        assert_eq!(maximum_side(2048, 2048, MIN_BYTES), 256);
        assert_eq!(maximum_side(u32::MAX, u32::MAX, 0), 0);
    }
}
