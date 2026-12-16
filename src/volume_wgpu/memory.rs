use serde::Serialize;
use wgpu::{Backend, DeviceType};

pub(super) const MIB: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Architecture {
    Discrete,
    Integrated,
    Unified,
    Software,
    Virtual,
    Unknown,
}

impl Architecture {
    pub(super) fn detect(kind: DeviceType, backend: Backend) -> Self {
        match kind {
            DeviceType::DiscreteGpu => Self::Discrete,
            DeviceType::IntegratedGpu
                if cfg!(all(target_os = "macos", target_arch = "aarch64"))
                    && backend == Backend::Metal =>
            {
                Self::Unified
            }
            DeviceType::IntegratedGpu => Self::Integrated,
            DeviceType::Cpu => Self::Software,
            DeviceType::VirtualGpu => Self::Virtual,
            DeviceType::Other => Self::Unknown,
        }
    }

    fn shared(self) -> bool {
        matches!(self, Self::Integrated | Self::Unified | Self::Software)
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
pub(super) struct ImageHeap {
    index: u32,
    bytes: usize,
    budget: Option<usize>,
    usage: Option<usize>,
    host_visible: bool,
}

impl ImageHeap {
    fn headroom(self) -> usize {
        self.budget
            .zip(self.usage)
            .map_or(self.bytes, |(budget, usage)| budget.saturating_sub(usage))
    }
}

fn compatible_heap(heaps: impl IntoIterator<Item = ImageHeap>) -> Option<ImageHeap> {
    heaps
        .into_iter()
        .max_by_key(|h| (h.headroom(), !h.host_visible))
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct DriverMemory {
    pub(super) dedicated: Option<usize>,
    pub(super) local_heap: Option<usize>,
    pub(super) shared: Option<usize>,
    pub(super) budget: Option<usize>,
    pub(super) usage: Option<usize>,
    pub(super) reservation: Option<usize>,
    pub(super) available_reservation: Option<usize>,
    pub(super) host_visible: Option<usize>,
    pub(super) host_budget: Option<usize>,
    pub(super) host_usage: Option<usize>,
    pub(super) source: Option<&'static str>,
    pub(super) texture_heap: Option<ImageHeap>,
    pub(super) texture_memory_type_bits: Option<u32>,
    pub(super) texture_requirements_bytes: Option<u64>,
    uma: Option<bool>,
}

impl DriverMemory {
    pub(super) fn query(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Self {
        match adapter.get_info().backend {
            #[cfg(windows)]
            Backend::Dx12 => Self::dxgi(adapter, device),
            #[cfg(any(target_os = "linux", windows))]
            Backend::Vulkan => Self::vulkan(adapter, None),
            #[cfg(target_os = "macos")]
            Backend::Metal => Self::metal(device),
            _ => {
                let _ = device;
                Self::default()
            }
        }
    }

    pub(super) fn query_volume(
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        size: [usize; 3],
        bytes: usize,
    ) -> Self {
        if adapter.get_info().backend == Backend::Vulkan
            && adapter.get_info().device_type == DeviceType::IntegratedGpu
        {
            #[cfg(any(target_os = "linux", windows))]
            {
                return Self::vulkan(adapter, vulkan_image_requirements(device, size, bytes));
            }
        }
        let _ = (size, bytes);
        Self::query(adapter, device)
    }

    #[cfg(windows)]
    fn dxgi(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Self {
        use wgpu::hal::api::Dx12;
        use windows::Win32::Graphics::{Direct3D12 as d3d, Dxgi};
        // Native calls read the actual wgpu adapter and device under HAL guards.
        let (Some(adapter), Some(device)) = (unsafe { adapter.as_hal::<Dx12>() }, unsafe {
            device.as_hal::<Dx12>()
        }) else {
            return Self::default();
        };
        let dxgi = adapter.raw_adapter();
        let description = unsafe { dxgi.GetDesc2() }.ok();
        let local = dxgi
            .query_video_memory_info(Dxgi::DXGI_MEMORY_SEGMENT_GROUP_LOCAL)
            .ok();
        let host = dxgi
            .query_video_memory_info(Dxgi::DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL)
            .ok();
        let mut architecture = d3d::D3D12_FEATURE_DATA_ARCHITECTURE1::default();
        let uma = unsafe {
            device.raw_device().CheckFeatureSupport(
                d3d::D3D12_FEATURE_ARCHITECTURE1,
                (&mut architecture as *mut d3d::D3D12_FEATURE_DATA_ARCHITECTURE1).cast(),
                std::mem::size_of::<d3d::D3D12_FEATURE_DATA_ARCHITECTURE1>() as u32,
            )
        }
        .ok()
        .map(|()| architecture.UMA.as_bool());
        Self {
            dedicated: description.as_ref().map(|d| d.DedicatedVideoMemory),
            shared: description.as_ref().map(|d| d.SharedSystemMemory),
            budget: local.and_then(|m| usize::try_from(m.Budget).ok()),
            usage: local.and_then(|m| usize::try_from(m.CurrentUsage).ok()),
            reservation: local.and_then(|m| usize::try_from(m.CurrentReservation).ok()),
            available_reservation: local
                .and_then(|m| usize::try_from(m.AvailableForReservation).ok()),
            host_budget: host.and_then(|m| usize::try_from(m.Budget).ok()),
            host_usage: host.and_then(|m| usize::try_from(m.CurrentUsage).ok()),
            source: Some("dxgi"),
            uma,
            ..Self::default()
        }
    }

    #[cfg(any(target_os = "linux", windows))]
    fn vulkan(adapter: &wgpu::Adapter, image: Option<ash::vk::MemoryRequirements>) -> Self {
        use ash::vk;
        use wgpu::hal::api::Vulkan;
        let discrete = adapter.get_info().device_type == DeviceType::DiscreteGpu;
        // The instance and physical handle are borrowed from the same
        // adapter. Properties and extension enumeration do not mutate it.
        let Some(adapter) = (unsafe { adapter.as_hal::<Vulkan>() }) else {
            return Self::default();
        };
        let shared = adapter.shared_instance();
        let instance = shared.raw_instance();
        let physical = adapter.raw_physical_device();
        let properties = unsafe { instance.get_physical_device_memory_properties(physical) };
        let device_properties = unsafe { instance.get_physical_device_properties(physical) };
        let has_budget = shared
            .instance_api_version()
            .min(device_properties.api_version)
            >= vk::API_VERSION_1_1
            && unsafe { instance.enumerate_device_extension_properties(physical) }.is_ok_and(
                |extensions| {
                    extensions.iter().any(|e| {
                        e.extension_name_as_c_str()
                            .is_ok_and(|name| name == ash::ext::memory_budget::NAME)
                    })
                },
            );
        let mut reported = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
        if has_budget {
            let mut props = vk::PhysicalDeviceMemoryProperties2::default().push_next(&mut reported);
            unsafe { instance.get_physical_device_memory_properties2(physical, &mut props) };
        }
        let mut host = [false; vk::MAX_MEMORY_HEAPS];
        for kind in &properties.memory_types[..properties.memory_type_count as usize] {
            host[kind.heap_index as usize] |= kind
                .property_flags
                .contains(vk::MemoryPropertyFlags::HOST_VISIBLE);
        }
        let heaps = &properties.memory_heaps[..properties.memory_heap_count as usize];
        let local = |i: usize| heaps[i].flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL);
        let rank = |i: usize| {
            if has_budget && reported.heap_budget[i] > 0 {
                reported.heap_budget[i].saturating_sub(reported.heap_usage[i])
            } else {
                heaps[i].size
            }
        };
        // Choose a compatible heap, never sum separate local heaps as if a
        // single image could span them. Host-visible may overlap device-local.
        let local_heap = (0..heaps.len())
            .filter(|&i| local(i))
            .max_by_key(|&i| rank(i));
        let host_heap = (0..heaps.len())
            .filter(|&i| host[i])
            .max_by_key(|&i| rank(i));
        let capacity = |i: usize| usize::try_from(heaps[i].size).ok();
        let budget = |i: usize| {
            (has_budget && reported.heap_budget[i] > 0)
                .then(|| usize::try_from(reported.heap_budget[i]).ok())
                .flatten()
        };
        let usage = |i: usize| budget(i).and_then(|_| usize::try_from(reported.heap_usage[i]).ok());
        let eligible = image.map(|requirements| {
            let allowed = vk::MemoryPropertyFlags::DEVICE_LOCAL
                | vk::MemoryPropertyFlags::HOST_VISIBLE
                | vk::MemoryPropertyFlags::HOST_COHERENT
                | vk::MemoryPropertyFlags::HOST_CACHED;
            let mut heaps = [false; vk::MAX_MEMORY_HEAPS];
            for (index, kind) in properties.memory_types_as_slice().iter().enumerate() {
                if (requirements.memory_type_bits & (1 << index)) != 0
                    && allowed.contains(kind.property_flags)
                {
                    heaps[kind.heap_index as usize] = true;
                }
            }
            heaps
        });
        let texture_heap = eligible.and_then(|flags| {
            compatible_heap((0..heaps.len()).filter(|&i| flags[i]).filter_map(|i| {
                Some(ImageHeap {
                    index: i as u32,
                    bytes: capacity(i)?,
                    budget: budget(i),
                    usage: usage(i),
                    host_visible: host[i],
                })
            }))
        });
        Self {
            dedicated: discrete.then(|| local_heap.and_then(capacity)).flatten(),
            local_heap: local_heap.and_then(capacity),
            host_visible: host_heap.and_then(capacity),
            budget: local_heap.and_then(budget),
            usage: local_heap.and_then(usage),
            host_budget: host_heap.and_then(budget),
            host_usage: host_heap.and_then(usage),
            texture_heap,
            texture_memory_type_bits: image.map(|r| r.memory_type_bits),
            texture_requirements_bytes: image.map(|r| r.size),
            source: Some(if has_budget {
                "vulkan_memory_budget"
            } else {
                "vulkan_heap_properties"
            }),
            ..Self::default()
        }
    }

    #[cfg(target_os = "macos")]
    fn metal(device: &wgpu::Device) -> Self {
        use wgpu::hal::api::Metal;
        let Some(device) = (unsafe { device.as_hal::<Metal>() }) else {
            return Self::default();
        };
        let raw = device.raw_device().lock();
        Self {
            budget: usize::try_from(raw.recommended_max_working_set_size())
                .ok()
                .filter(|&n| n > 0),
            usage: Some(raw.current_allocated_size() as usize),
            uma: Some(raw.has_unified_memory()),
            source: Some("metal_working_set"),
            ..Self::default()
        }
    }

    pub(super) fn architecture(self, kind: DeviceType, backend: Backend) -> Architecture {
        if self.uma == Some(true)
            && matches!(
                kind,
                DeviceType::IntegratedGpu | DeviceType::DiscreteGpu | DeviceType::Other
            )
        {
            Architecture::Unified
        } else {
            Architecture::detect(kind, backend)
        }
    }
}

#[cfg(any(target_os = "linux", windows))]
fn vulkan_image_requirements(
    device: &wgpu::Device,
    size: [usize; 3],
    bytes: usize,
) -> Option<ash::vk::MemoryRequirements> {
    use ash::vk;
    use wgpu::hal::api::Vulkan;
    let device = unsafe { device.as_hal::<Vulkan>() }?;
    let raw = device.raw_device();
    let [width, height, depth] = size.map(|n| n as u32);
    let descriptor = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_3D)
        .format(if bytes == 4 {
            vk::Format::R16G16_SFLOAT
        } else {
            vk::Format::R16_SFLOAT
        })
        .extent(vk::Extent3D {
            width,
            height,
            depth,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED);
    // Vulkan needs an image for a requirements query on 1.0/1.1. The
    // descriptor is never bound to memory or submitted to any queue.
    let image = unsafe { raw.create_image(&descriptor, None) }.ok()?;
    let requirements = unsafe { raw.get_image_memory_requirements(image) };
    unsafe { raw.destroy_image(image, None) };
    Some(requirements)
}

#[derive(Clone, Copy)]
pub(super) struct BudgetInputs {
    pub(super) architecture: Architecture,
    pub(super) ram: (Option<usize>, Option<usize>),
    pub(super) driver: DriverMemory,
    pub(super) cpu_staging: usize,
    pub(super) resident: usize,
    // Synthetic fault/compatibility scenarios only. No UI or persisted cap.
    pub(super) benchmark_limit: Option<usize>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Budget {
    pub(super) driver: DriverMemory,
    pub(super) architecture: Architecture,
    pub(super) ram_total: Option<usize>,
    pub(super) ram_available: Option<usize>,
    pub(super) effective: usize,
    pub(super) target: Option<usize>,
    pub(super) source: &'static str,
    pub(super) limiting_reason: Option<&'static str>,
}

impl Budget {
    pub(super) fn resolve(inputs: BudgetInputs) -> Self {
        let BudgetInputs {
            architecture,
            ram: (ram_total, ram_available),
            driver,
            cpu_staging,
            resident,
            benchmark_limit,
        } = inputs;
        let selected = driver.texture_heap;
        let native = selected.map_or(driver.budget.zip(driver.usage), |heap| {
            heap.budget.zip(heap.usage)
        });
        let driver_limit = native.map(|(budget, usage)| {
            // Reported free space excludes current allocations. Include only
            // this renderer's accounted live bytes in a total-working-set limit.
            budget
                .saturating_sub(usage)
                .saturating_add(resident.min(usage))
        });
        let driver_limit = driver_limit.or_else(|| selected.map(|heap| heap.bytes));
        let hardware_limit = (!architecture.shared())
            .then_some(driver.dedicated.or(driver.local_heap).filter(|&n| n > 0))
            .flatten();
        let ram_limit = ram_available
            .filter(|_| {
                architecture.shared() || (hardware_limit.is_none() && driver_limit.is_none())
            })
            .map(|available| {
                available
                    .saturating_sub(cpu_staging)
                    .saturating_add(resident)
            });
        let host_staging_fits = ram_available.is_none_or(|available| available >= cpu_staging);
        let (target, source) = [
            (
                driver_limit,
                if selected.is_some() {
                    "vulkan_compatible_image_heap"
                } else {
                    driver.source.unwrap_or("driver_working_set")
                },
            ),
            (hardware_limit, "physical_local_heap"),
            (ram_limit, "available_system_ram"),
            (
                (!host_staging_fits).then_some(0),
                "upload_staging_system_ram",
            ),
            (benchmark_limit, "synthetic_benchmark_limit"),
        ]
        .into_iter()
        .filter_map(|(n, why)| n.map(|n| (n, why)))
        .min_by_key(|(n, _)| *n)
        .map_or((None, "checked_allocation"), |(n, why)| (Some(n), why));
        Self {
            driver,
            architecture,
            ram_total,
            ram_available,
            effective: target.unwrap_or(usize::MAX),
            target,
            source,
            limiting_reason: target.map(|_| source),
        }
    }
}

/// Payload bytes only. Pipeline caches and allocations internal to wgpu, the
/// compositor and device drivers are outside this explicit estimate.
#[derive(Clone, Copy, Debug)]
pub(super) struct Allocation {
    pub(super) budget: Budget,
    pub(super) fixed: usize,
    pub(super) support: usize,
    pub(super) mesh: usize,
    pub(super) staging: usize,
    pub(super) source_cpu: Option<usize>,
}

impl Allocation {
    pub(super) fn reserved(self) -> Option<usize> {
        [self.fixed, self.support, self.mesh, self.staging]
            .into_iter()
            .try_fold(0, usize::checked_add)
    }

    pub(super) fn scalar(self) -> Option<usize> {
        self.budget.effective.checked_sub(self.reserved()?)
    }

    pub(super) fn persistent(self, scalar: usize) -> Option<usize> {
        self.reserved()?
            .checked_sub(self.staging)?
            .checked_add(scalar)
    }

    pub(super) fn peak(self, scalar: usize) -> Option<usize> {
        self.reserved()?.checked_add(scalar)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn compatible_uma_budget_uses_one_proven_heap() {
        let local = ImageHeap {
            index: 0,
            bytes: 256 * MIB,
            budget: Some(243 * MIB),
            usage: Some(43 * MIB),
            host_visible: false,
        };
        let shared = ImageHeap {
            index: 1,
            bytes: 7168 * MIB,
            budget: Some(7000 * MIB),
            usage: Some(2000 * MIB),
            host_visible: true,
        };
        assert_eq!(compatible_heap([local]).unwrap().index, 0);
        let selected = compatible_heap([local, shared]);
        assert_eq!(selected.unwrap().index, 1);
        let budget = Budget::resolve(BudgetInputs {
            architecture: Architecture::Integrated,
            ram: (Some(8192 * MIB), Some(4096 * MIB)),
            driver: DriverMemory {
                budget: local.budget,
                usage: local.usage,
                texture_heap: selected,
                ..Default::default()
            },
            cpu_staging: 128 * MIB,
            resident: 0,
            benchmark_limit: None,
        });
        assert_eq!(budget.effective, (4096 - 128) * MIB);
    }

    use super::*;
    const GIB: usize = 1 << 30;

    fn inputs(architecture: Architecture, driver: DriverMemory) -> BudgetInputs {
        BudgetInputs {
            architecture,
            driver,
            ram: (Some(16 * GIB), Some(3 * GIB)),
            cpu_staging: 32 * MIB,
            resident: 12 * MIB,
            benchmark_limit: None,
        }
    }

    #[test]
    fn p106_windows_api_budgets_fit_full_masked_volume_and_target() {
        for source in ["vulkan_memory_budget", "dxgi", "vulkan_heap_properties"] {
            let telemetry = source != "vulkan_heap_properties";
            let d = DriverMemory {
                dedicated: Some(6 * GIB),
                budget: telemetry.then_some(5 * GIB),
                usage: telemetry.then_some(640 * MIB),
                source: Some(source),
                ..Default::default()
            };
            let b = Budget::resolve(inputs(Architecture::Discrete, d));
            assert_eq!(
                b.effective,
                if telemetry {
                    5 * GIB - 628 * MIB
                } else {
                    6 * GIB
                }
            );
            assert!(b.effective >= 512 * 512 * 551 * 4 + 512 * 512 * 4 + 32 * MIB);
        }
    }

    #[test]
    fn unified_memory_has_one_ceiling_and_discrete_does_not_add_host_heaps() {
        let d = DriverMemory {
            dedicated: Some(128 * MIB),
            shared: Some(8 * GIB),
            budget: Some(6 * GIB),
            usage: Some(GIB),
            ..Default::default()
        };
        let b = Budget::resolve(inputs(Architecture::Unified, d));
        assert_eq!(b.effective, 3 * GIB - 20 * MIB);
        assert_eq!(b.source, "available_system_ram");
        let d = DriverMemory {
            dedicated: Some(4 * GIB),
            ..d
        };
        assert_eq!(
            Budget::resolve(inputs(Architecture::Discrete, d)).effective,
            4 * GIB
        );
    }

    #[test]
    fn missing_telemetry_and_low_ram_are_separate_cases() {
        let mut i = inputs(Architecture::Unknown, DriverMemory::default());
        i.ram = (None, None);
        let unknown = Budget::resolve(i);
        assert_eq!(unknown.target, None);
        assert_eq!(unknown.source, "checked_allocation");
        i.ram = (Some(8 * GIB), Some(10 * MIB));
        assert_eq!(Budget::resolve(i).effective, 0);
    }

    #[test]
    fn payload_accounting_is_checked() {
        let mut i = inputs(Architecture::Unknown, DriverMemory::default());
        i.benchmark_limit = Some(GIB);
        let mut plan = Allocation {
            budget: Budget::resolve(i),
            fixed: 12 * MIB,
            support: 2 * MIB,
            mesh: 4 * MIB,
            staging: 8 * MIB,
            source_cpu: Some(584 * MIB),
        };
        let scalar = plan.scalar().unwrap();
        assert_eq!(scalar, 998 * MIB);
        assert_eq!(plan.peak(scalar), Some(GIB));
        assert_eq!(plan.persistent(scalar), Some(GIB - 8 * MIB));
        assert_eq!(plan.peak(usize::MAX), None);
        plan.mesh = usize::MAX;
        assert_eq!(plan.scalar(), None);
    }
}
