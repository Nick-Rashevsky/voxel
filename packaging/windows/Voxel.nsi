Unicode true
!include "MUI2.nsh"
!include "x64.nsh"

!define NAME "Voxel"
!include "FileFunc.nsh"
Var Backup
Var UpgradeDir
!define PRODUCT_KEY "Software\Voxel"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Voxel"

Name "${NAME} ${VERSION}"
OutFile "${OUTPUT}"
InstallDir "$LOCALAPPDATA\Programs\Voxel"
InstallDirRegKey HKCU "${PRODUCT_KEY}" "InstallDir"
RequestExecutionLevel user
SetCompressor /SOLID lzma

VIProductVersion "${NUMERIC}.0"
VIAddVersionKey "ProductName" "${NAME}"
VIAddVersionKey "LegalCopyright" "Copyright 2026 Nick Rashevsky"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileDescription" "Voxel DICOM Viewer Setup"
VIAddVersionKey "FileVersion" "${VERSION}"
!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_FINISHPAGE_RUN_NOTCHECKED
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
  ReadRegStr $0 HKCU "${PRODUCT_KEY}" "InstallDir"
  StrCmp $0 "" +2
    StrCpy $INSTDIR "$0"
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/WAITPID=" $1
  IfErrors ready
  StrCpy $UpgradeDir "$INSTDIR"
  System::Call 'kernel32::OpenProcess(i 0x100000, i 0, i r1) p.r2 ?e'
  Pop $3
  StrCmp $2 0 0 waitForExit
  ; ERROR_INVALID_PARAMETER for an already exited PID.
  StrCmp $3 87 ready
  Abort
  waitForExit:
  System::Call 'kernel32::WaitForSingleObject(p r2, i 30000) i.r3'
  System::Call 'kernel32::CloseHandle(p r2)'
  StrCmp $3 0 ready
  Abort
  ready:
FunctionEnd

!macro Save file
  IfFileExists "$INSTDIR\${file}" 0 +4
  ClearErrors
  Rename "$INSTDIR\${file}" "$Backup\${file}"
  IfErrors restore
!macroend
!macro Restore file
  IfFileExists "$Backup\${file}" 0 +3
  Delete "$INSTDIR\${file}"
  Rename "$Backup\${file}" "$INSTDIR\${file}"
!macroend

Section "Voxel"
  StrCmp $UpgradeDir "" checkDir
  StrCmp $UpgradeDir "$INSTDIR" checkDir
    MessageBox MB_ICONSTOP "Use the existing installation directory for updates."
    Abort
  checkDir:
  IfFileExists "$INSTDIR\Uninstall.exe" 0 inspect
  IfFileExists "$INSTDIR\Voxel.exe" install
  inspect:
  FindFirst $0 $1 "$INSTDIR\*.*"
  checkEntry:
  StrCmp $1 "" empty
  StrCmp $1 "." next
  StrCmp $1 ".." next
  FindClose $0
  MessageBox MB_ICONSTOP "Choose an empty directory or an existing Voxel installation."
  Abort
  next:
  FindNext $0 $1
  Goto checkEntry
  empty:
  FindClose $0
  install:
  SetOutPath "$INSTDIR"
  ClearErrors
  GetTempFileName $Backup "$INSTDIR"
  IfErrors failed
  Delete "$Backup"
  CreateDirectory "$Backup"
  IfErrors failed
  !insertmacro Save "Voxel.exe"
  !insertmacro Save "libc++.dll"
  !insertmacro Save "libunwind.dll"
  !insertmacro Save "libwinpthread-1.dll"
  ClearErrors
  SetOverwrite try
  File "${PAYLOAD}\Voxel.exe"
  File "${PAYLOAD}\*.dll"
  IfErrors restore
  ExecWait '"$INSTDIR\Voxel.exe" --voxel-check=${VERSION}' $0
  IfErrors restore
  StrCmp $0 0 +2
    Goto restore
  File "${PAYLOAD}\README.md"
  File "${PAYLOAD}\README_RU.md"
  File "${PAYLOAD}\CHANGELOG.md"
  File "${PAYLOAD}\LICENSE"
  File "${PAYLOAD}\THIRD_PARTY_LICENSES"
  File "${PAYLOAD}\Voxel.md"
  File /r "${PAYLOAD}\docs"
  SetOutPath "$INSTDIR\licenses"
  File "${PAYLOAD}\licenses\third-party.zip"
  SetOutPath "$INSTDIR"
  IfErrors restore
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateDirectory "$SMPROGRAMS\Voxel"
  CreateShortCut "$SMPROGRAMS\Voxel\Voxel.lnk" "$INSTDIR\Voxel.exe"
  WriteRegStr HKCU "${PRODUCT_KEY}" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "Voxel ${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\Voxel.exe"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
  IfErrors restore
  RMDir "$Backup"
  Goto done
  restore:
  !insertmacro Restore "Voxel.exe"
  !insertmacro Restore "libc++.dll"
  !insertmacro Restore "libunwind.dll"
  !insertmacro Restore "libwinpthread-1.dll"
  failed:
  MessageBox MB_ICONSTOP "Installation failed. Check the previous files in $Backup."
  Abort
  done:
SectionEnd

Section "Uninstall"
  SetRegView 64
  Delete "$SMPROGRAMS\Voxel\Voxel.lnk"
  RMDir "$SMPROGRAMS\Voxel"
  Delete "$INSTDIR\Voxel.exe"
  Delete "$INSTDIR\README_RU.md"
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
