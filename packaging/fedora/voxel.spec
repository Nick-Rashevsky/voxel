Name:           voxel
Version:        %{voxel_version}
Release:        1%{?dist}
Summary:        GPU-accelerated cross-platform DICOM viewer
License:        GPL-3.0-only
URL:            https://github.com/Nick-Rashevsky/voxel
BuildArch:      x86_64

Requires:       vulkan-loader
Requires:       libX11
Requires:       libxcb
Requires:       libxkbcommon
Requires:       libxkbcommon-x11
Requires:       libwayland-client
Requires:       fontconfig
Requires:       libglvnd-glx
Requires:       libglvnd-egl

Provides:       voxel-dicom = %{version}-%{release}
Obsoletes:      voxel-dicom < %{version}-%{release}

%description
Voxel is an independent open-source DICOM viewer.
Supports MPR, MIP, PACS and GPU volume rendering.
Experimental software without medical certification.

%global debug_package %{nil}

%prep

%build

%install
bash "%{voxel_project}/packaging/linux/install.sh" \
    "%{voxel_payload}" "%{buildroot}"

%files
%{_bindir}/voxel
%{_datadir}/applications/org.voxeldicom.Viewer.desktop
%{_datadir}/icons/hicolor/256x256/apps/org.voxeldicom.Viewer.png
%license %{_datadir}/licenses/voxel/
%doc %{_datadir}/doc/voxel/
