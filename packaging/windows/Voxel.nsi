Unicode true
!include "MUI2.nsh"
!include "x64.nsh"

!define NAME "Voxel"
!define VERSION "0.9.0-beta.2"
!define RELEASE "0.9 Public Beta 2"
!define PRODUCT_KEY "Software\Voxel"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Voxel"

Name "${NAME} ${RELEASE}"
OutFile "${OUTPUT}"
InstallDir "$LOCALAPPDATA\Programs\Voxel"
InstallDirRegKey HKCU "${PRODUCT_KEY}" "InstallDir"
RequestExecutionLevel user
SetCompressor /SOLID lzma

VIProductVersion "0.9.0.2"
VIAddVersionKey "ProductName" "${NAME}"
VIAddVersionKey "LegalCopyright" "Copyright 2026 Nick Rashevsky"
VIAddVersionKey "ProductVersion" "${RELEASE}"
VIAddVersionKey "FileDescription" "Voxel DICOM Viewer Setup"
VIAddVersionKey "FileVersion" "${VERSION}"
!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_FINISHPAGE_RUN "$INSTDIR\Voxel.exe"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "Voxel requires a Windows x64 environment."
    Abort
  ${EndIf}
  SetRegView 64
FunctionEnd

Section "Voxel"
  SetOutPath "$INSTDIR"
  File "${PAYLOAD}\Voxel.exe"
  File "${PAYLOAD}\README.md"
  File "${PAYLOAD}\CHANGELOG.md"
  File "${PAYLOAD}\LICENSE"
  File "${PAYLOAD}\THIRD_PARTY_LICENSES"
  File "${PAYLOAD}\Voxel.md"
  File /r "${PAYLOAD}\docs"
  File "${PAYLOAD}\*.dll"
  SetOutPath "$INSTDIR\licenses"
  File "${PAYLOAD}\licenses\third-party.zip"
  SetOutPath "$INSTDIR"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateDirectory "$SMPROGRAMS\Voxel"
  CreateShortCut "$SMPROGRAMS\Voxel\Voxel.lnk" "$INSTDIR\Voxel.exe"
  WriteRegStr HKCU "${PRODUCT_KEY}" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "Voxel ${RELEASE}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\Voxel.exe"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  SetRegView 64
  Delete "$SMPROGRAMS\Voxel\Voxel.lnk"
  RMDir "$SMPROGRAMS\Voxel"
  Delete "$INSTDIR\Voxel.exe"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\CHANGELOG.md"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\THIRD_PARTY_LICENSES"
  Delete "$INSTDIR\docs\ANONYMIZATION.md"
  Delete "$INSTDIR\Voxel.md"
  Delete "$INSTDIR\docs\voxel-vault.md"
  Delete "$INSTDIR\docs\voxel-vault-format.md"
  Delete "$INSTDIR\docs\voxel-vault-verification.md"
  Delete "$INSTDIR\docs\THEMING.md"
  Delete "$INSTDIR\docs\THEMING_RU.md"
  Delete "$INSTDIR\docs\THEME-LICENSES.md"
  Delete "$INSTDIR\docs\custom-theme-example.toml"
  Delete "$INSTDIR\docs\C09K_REVIEW_QA.md"
  Delete "$INSTDIR\docs\C09KF_HARDWARE.md"
  Delete "$INSTDIR\docs\FidelityFX-FSR-MIT.txt"
  RMDir "$INSTDIR\docs"
  Delete "$INSTDIR\libc++.dll"
  Delete "$INSTDIR\libunwind.dll"
  Delete "$INSTDIR\libwinpthread-1.dll"
  Delete "$INSTDIR\licenses\third-party.zip"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR\licenses"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  DeleteRegValue HKCU "${PRODUCT_KEY}" "InstallDir"
  DeleteRegKey /ifempty HKCU "${PRODUCT_KEY}"
SectionEnd
