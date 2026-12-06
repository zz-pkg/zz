$ErrorActionPreference = "Stop"

$Repo = if ($env:ZZ_REPO) { $env:ZZ_REPO } else { "zz-pkg/zz" }
$InstallDir = if ($env:ZZ_INSTALL_DIR) { $env:ZZ_INSTALL_DIR } else { Join-Path $env:USERPROFILE ".zz\bin" }
$ArchTag = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "arm64" } else { "x64" }
$Asset = "zz-windows-$ArchTag.zip"
$Url = "https://github.com/$Repo/releases/latest/download/$Asset"

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
$TmpZip = Join-Path $env:TEMP $Asset

Write-Host "Downloading zz from $Url..."
Invoke-WebRequest -Uri $Url -OutFile $TmpZip
Expand-Archive -Path $TmpZip -DestinationPath $InstallDir -Force
Remove-Item $TmpZip -Force

$UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
if ($UserPath -notlike "*$InstallDir*") {
    [Environment]::SetEnvironmentVariable("Path", "$UserPath;$InstallDir", "User")
    Write-Host "Added $InstallDir to User PATH. Restart your terminal to use zz."
}

Write-Host "Installed zz to $(Join-Path $InstallDir 'zz.exe')"
