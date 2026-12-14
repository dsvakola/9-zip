@echo off
rem Builds 9-zip for Windows with pnpm and puts the results in the Release folder:
rem   9-zip_<version>_x64-portable.exe  and  9-zip_<version>_x64-setup.exe
rem Double-click this file. Needs Rust (MSVC), Node.js and pnpm.
setlocal
cd /d "%~dp0"

rem The version number comes from src-tauri\tauri.conf.json (its single source).
set "VERSION="
for /f "usebackq delims=" %%v in (`powershell -NoProfile -Command "(Get-Content -Raw 'src-tauri\tauri.conf.json' | ConvertFrom-Json).version"`) do set "VERSION=%%v"
if "%VERSION%"=="" (
  echo Could not read the version number from src-tauri\tauri.conf.json.
  goto :failed
)
set "PORTABLE=9-zip_%VERSION%_x64-portable.exe"
set "SETUP=9-zip_%VERSION%_x64-setup.exe"
echo Building 9-zip %VERSION%

echo Installing packages...
call pnpm install || goto :failed

echo Building 9-zip (this takes a few minutes)...
call pnpm tauri build --bundles nsis || goto :failed
if not exist "src-tauri\target\release\bundle\nsis\%SETUP%" (
  echo The setup file %SETUP% was not made.
  goto :failed
)

if not exist "Release" mkdir "Release"

rem Older 9-zip program files go to the Recycle Bin (only .exe files;
rem MSIX packages and folders in Release are left alone).
powershell -NoProfile -Command "Add-Type -AssemblyName Microsoft.VisualBasic; Get-ChildItem 'Release' -File -Filter '9-zip*.exe' | Where-Object { $_.Name -ne '%PORTABLE%' -and $_.Name -ne '%SETUP%' } | ForEach-Object { Write-Host ('Old file moved to the Recycle Bin: ' + $_.Name); [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile($_.FullName, 'OnlyErrorDialogs', 'SendToRecycleBin') }" || goto :failed

copy /y "src-tauri\target\release\9-zip.exe" "Release\%PORTABLE%" >nul || goto :failed
copy /y "src-tauri\target\release\bundle\nsis\%SETUP%" "Release\%SETUP%" >nul || goto :failed
rem The portable program opens RAR, ISO, installers and the other 7-Zip
rem formats with 7z.dll, which must stay in the same folder as the .exe.
copy /y "src-tauri\vendor\7-zip\7z.dll" "Release\7z.dll" >nul || goto :failed
copy /y "src-tauri\vendor\7-zip\7z.sfx" "Release\7z.sfx" >nul || goto :failed
copy /y "src-tauri\vendor\7-zip\License.txt" "Release\7-Zip License.txt" >nul || goto :failed

echo.
echo Done. The files are in the Release folder:
echo   %PORTABLE%   (keep 7z.dll next to it)
echo   %SETUP%
echo   7z.dll, 7z.sfx and "7-Zip License.txt" (the 7-Zip engine, GNU LGPL)
pause
exit /b 0

:failed
echo.
echo The build failed. Please read the messages above.
pause
exit /b 1
