# Voxel 1.1.0 • Clinical Workflow Update

## Study workflow

When PACS provides a series inventory, completed series can open while retrieval continues. Connection, first data and inactivity limits are 30, 300 and 180 seconds. Transient errors allow two retries. Received objects are deduplicated by SOP Instance UID. Incomplete series are blocked from volume reconstruction. Without an inventory the full study may have to finish first.

Remove individual recent studies or confirm clearing the list. Open images remain available until released. Dropping a series preserves 2D, MPR, MPR+3D or 3D mode. Select Caliper on a length or angle to project it onto compatible parallel slices. The measurement remains planar. The keyboard button at the top right shows shortcuts and mouse bindings.

## CT rendering

The active preset opens Universal LUTs and CT Tissue Presets. CT Bone uses Natural Bone colors with unchanged opacity. CT Heart received a positive initial visual review from the owner. GreyLevel, General, Skin, Transparent Skin, Bones + Skin, Bones2, Lungs and Myocardium remain experimental. The curves use physical HU and the 3D window. They do not segment anatomy. Bones + Skin can produce low-density haze. General includes a high-density blue band.

## Installation and upgrades

Use Windows 10/11 or Linux x86-64 with current graphics drivers. Memory requirements depend on volume size. Back up settings and Vault before upgrading. Voxel reuses the 1.0.0 profile and leaves Beta settings separate. Once released, confirm the verified Windows installer, use the built-in updater for eligible Linux Universal installations or use your package manager for DEB/RPM/Arch. Keep the installation method consistent.

GPL-3.0-only. Not intended for independent use as a certified diagnostic device. No medical certification, clinical validation or diagnostic accuracy is claimed. Check for identifiers embedded in pixels before sharing images.
