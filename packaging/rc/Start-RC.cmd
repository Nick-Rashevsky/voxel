@echo off
setlocal
set "APPDATA=%~dp0RC-profile\config"
set "LOCALAPPDATA=%~dp0RC-profile\cache"
if not exist "%APPDATA%" mkdir "%APPDATA%" || exit /b 1
if not exist "%LOCALAPPDATA%" mkdir "%LOCALAPPDATA%" || exit /b 1
"%~dp0Voxel.exe" %*
