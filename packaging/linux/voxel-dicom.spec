Name:           voxel-dicom
Version:        0.9.0
Release:        0.3.beta.2
Summary:        Voxel DICOM viewer
License:        GPL-3.0-only
BuildArch:      x86_64
AutoReqProv:    no
Requires:       glibc >= %{voxel_glibc}
Requires:       ca-certificates, libstdc++, /bin/sh, coreutils
Requires:       libGL.so.1()(64bit), libEGL.so.1()(64bit)
Requires:       libX11.so.6()(64bit), libX11-xcb.so.1()(64bit), libxcb.so.1()(64bit)
Requires:       libXcursor.so.1()(64bit), libXi.so.6()(64bit), libXrender.so.1()(64bit)
Requires:       libxkbcommon.so.0()(64bit), libxkbcommon-x11.so.0()(64bit)
Requires:       libwayland-client.so.0()(64bit), libwayland-egl.so.1()(64bit)
Recommends:     dbus-tools, glib2, fontconfig

%description
Voxel provides DICOM and ZIP import, measurements, study comparison, PACS,
multiplanar views and 3D reconstruction.

%install
mkdir -p "%{buildroot}"
cp -a "$VOXEL_PAYLOAD/usr" "%{buildroot}/"

%files
%defattr(-,root,root,-)
/usr/bin/voxel
/usr/lib/voxel
/usr/share/applications/org.voxeldicom.Viewer.desktop
/usr/share/icons/hicolor/*/apps/org.voxeldicom.Viewer.png
%doc /usr/share/doc/voxel-dicom
