param(
    [switch]$Purge
)

$ErrorActionPreference = "Stop"
$InstallDir = if ($env:ZZ_INSTALL_DIR) { $env:ZZ_INSTALL_DIR } else { Join-Path $env:USERPROFILE ".zz\bin" }
$BinPath = Join-Path $InstallDir "zz.exe"

if (Test-Path $BinPath) {
    Remove-Item $BinPath -Force
    Write-Host "Removed $BinPath"
} else {
    Write-Host "zz.exe not found at $BinPath"
}

if ($Purge) {
    $ZzHome = Join-Path $env:USERPROFILE ".zz"
    if (Test-Path $ZzHome) {
        Remove-Item $ZzHome -Recurse -Force
        Write-Host "Removed $ZzHome"
    }
}
