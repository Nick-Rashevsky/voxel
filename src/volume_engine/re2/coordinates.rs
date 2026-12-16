use glam::{Mat3, Vec3};

use crate::volume::Volume;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GridError {
    InvalidDimensions,
    NonFiniteTransform,
    InvalidVoxelSpacing,
    SingularTransform,
    IllConditionedTransform,
    ResamplingGeometryMismatch,
}

pub(crate) fn resampling_stride(source: [usize; 3], stored: [usize; 3]) -> Result<Vec3, GridError> {
    const MAX_EXACT_SIZE: usize = 1 << 23;
    if source.into_iter().any(|n| n == 0 || n > MAX_EXACT_SIZE) || stored.contains(&0) {
        return Err(GridError::InvalidDimensions);
    }
    if (0..3).any(|axis| stored[axis] > source[axis] || (stored[axis] == 1 && source[axis] != 1)) {
        return Err(GridError::ResamplingGeometryMismatch);
    }
    Ok(Vec3::from_array(std::array::from_fn(|axis| {
        if stored[axis] == 1 {
            1.0
        } else {
            (source[axis] - 1) as f32 / (stored[axis] - 1) as f32
        }
    })))
}

/// Patient-aligned millimetres relative to the centre of GPU texel (0, 0, 0).
pub(crate) struct Grid {
    pub origin: Vec3,
    pub index_to_mm: Mat3,
    pub mm_to_index: Mat3,
    pub size: [usize; 3],
    pub spacing: Vec3,
    pub source_bounds: [Vec3; 2],
}

impl Grid {
    pub fn from_volume(volume: &Volume, texture_size: [usize; 3]) -> Result<Self, GridError> {
        let (basis, origin) = volume.voxel_affine();
        Self::new(origin, basis, volume.size, texture_size)
    }

    pub fn new(
        origin: Vec3,
        source_basis: Mat3,
        source_size: [usize; 3],
        size: [usize; 3],
    ) -> Result<Self, GridError> {
        let stride = resampling_stride(source_size, size)?;
        if !origin.is_finite() {
            return Err(GridError::NonFiniteTransform);
        }
        // Validate the source independently. Reducing the grid cannot repair its geometry.
        let (source_spacing, source_inverse) = Self::validated_basis(source_basis)?;
        let index_to_mm = source_basis * Mat3::from_diagonal(stride);
        let (spacing, mm_to_index) = if size == source_size {
            (source_spacing, source_inverse)
        } else {
            Self::validated_basis(index_to_mm)?
        };

        // Trilinear resampling preserves both extreme centres. Express each
        // original half-cell in units of the new texel and clip the larger GPU cells.
        let half_source_cell = Vec3::splat(0.5) / stride;
        let last = Vec3::from_array(size.map(|n| (n - 1) as f32));
        Ok(Self {
            origin,
            index_to_mm,
            mm_to_index,
            size,
            spacing,
            source_bounds: [-half_source_cell, last + half_source_cell],
        })
    }

    pub fn pooled(volume: &Volume, plan: crate::volume_engine::lod::Plan) -> Result<Self, GridError> {
        let (source_basis, origin) = volume.voxel_affine();
        Self::new_pooled(origin, source_basis, volume.size, plan)
    }

    fn new_pooled(
        origin: Vec3, source_basis: Mat3, mut size: [usize; 3],
        plan: crate::volume_engine::lod::Plan,
    ) -> Result<Self, GridError> {
        resampling_stride(size, size)?;
        if size[2] != plan.source_layers || !origin.is_finite() {
            return Err(GridError::ResamplingGeometryMismatch);
        }
        Self::validated_basis(source_basis)?;
        size[2] = plan.layers;
        let mut index_to_mm = source_basis;
        let ratio = plan.ratio() as f32;
        index_to_mm.z_axis *= ratio;
        let origin = origin + source_basis.z_axis * ((ratio - 1.0) * 0.5);
        let (spacing, mm_to_index) = Self::validated_basis(index_to_mm)?;
        let last = Vec3::from_array(size.map(|n| n as f32 - 0.5));
        Ok(Self {
            origin, index_to_mm, mm_to_index, size, spacing,
            source_bounds: [Vec3::splat(-0.5), last],
        })
    }

    fn validated_basis(basis: Mat3) -> Result<(Vec3, Mat3), GridError> {
        if !basis.is_finite() {
            return Err(GridError::NonFiniteTransform);
        }
        let spacing = Vec3::new(
            basis.x_axis.length(),
            basis.y_axis.length(),
            basis.z_axis.length(),
        );
        if !spacing.is_finite() || spacing.min_element() <= 0.0 {
            return Err(GridError::InvalidVoxelSpacing);
        }
        let unit_basis = basis * Mat3::from_diagonal(spacing.recip());
        let determinant = unit_basis.determinant().abs();
        if !determinant.is_finite() || determinant < 1e-5 {
            return Err(GridError::SingularTransform);
        }
        let inverse = basis.as_dmat3().inverse().as_mat3();
        let inverse_scale = inverse
            .to_cols_array()
            .into_iter()
            .map(f32::abs)
            .fold(0.0, f32::max);
        if !inverse.is_finite() || spacing.max_element() * inverse_scale > 1e6 {
            return Err(GridError::IllConditionedTransform);
        }
        Ok((spacing, inverse))
    }

    pub fn dimensions(&self) -> Vec3 {
        Vec3::from_array(self.size.map(|n| n as f32))
    }

    /// Axis-aligned bounds of the acquisition footprint, in patient-aligned mm
    /// relative to IPP. The exact oblique bounds are intersected in index space.
    pub fn physical_bounds(&self) -> [Vec3; 2] {
        let [lo, hi] = self.source_bounds;
        let mut low = Vec3::splat(f32::INFINITY);
        let mut high = Vec3::splat(f32::NEG_INFINITY);
        for corner in 0..8 {
            let index = Vec3::new(
                if corner & 1 == 0 { lo.x } else { hi.x },
                if corner & 2 == 0 { lo.y } else { hi.y },
                if corner & 4 == 0 { lo.z } else { hi.z },
            );
            let point = self.index_to_mm * index;
            low = low.min(point);
            high = high.max(point);
        }
        [low, high]
    }
}


#[cfg(test)]
mod lod_tests {
    use super::*;
    use crate::volume_engine::lod::{Mode, Plan, Settings};

    #[test]
    fn pooled_grid_preserves_patient_boundaries_in_sheared_volume() {
        let origin = Vec3::new(23.0, -7.0, 40.0);
        let basis = Mat3::from_cols(Vec3::Y, -Vec3::X, Vec3::new(0.13, 0.41, -0.5));
        let spacing = Vec3::new(1.0, 1.0, basis.z_axis.length());
        let plan = Plan::new(7, spacing, Settings { mode: Mode::Median3, ..Settings::default() }).unwrap();
        let grid = Grid::new_pooled(origin, basis, [4, 9, 7], plan).unwrap();
        assert_eq!(grid.size, [4, 9, 2]);
        for (source_z, dest_z) in [(-0.5, -0.5), (6.5, 1.5)] {
            let at = Vec3::new(0.1, 3.2, dest_z);
            let world = grid.origin + grid.index_to_mm * at;
            let source = origin + basis * Vec3::new(at.x, at.y, source_z);
            assert!((source - world).length() < 1e-5);
            assert!((grid.mm_to_index * (world - grid.origin) - at).length() < 1e-5);
        }
    }
}
