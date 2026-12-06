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

$InstallDir = (Resolve-Path -LiteralPath $InstallDir).ProviderPath
$GlobalHome = if ($env:HOME) { $env:HOME } else { $env:USERPROFILE }
$GlobalBin = Join-Path $GlobalHome ".zz\bin"

function Add-ZzPathEntries([string]$PathValue) {
    $Entries = @($PathValue -split ";" | Where-Object { $_ -ne "" })
    foreach ($Directory in @($InstallDir, $GlobalBin)) {
        $NormalizedEntries = $Entries | ForEach-Object {
            [Environment]::ExpandEnvironmentVariables($_).TrimEnd('\', '/')
        }
        if ($NormalizedEntries -notcontains $Directory.TrimEnd('\', '/')) {
            $Entries += $Directory
        }
    }
    return ($Entries -join ";")
}

$UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
$UpdatedUserPath = Add-ZzPathEntries $UserPath
if ($UpdatedUserPath -ne $UserPath) {
    [Environment]::SetEnvironmentVariable("Path", $UpdatedUserPath, "User")
}
$env:Path = Add-ZzPathEntries $env:Path

Write-Host "Installed zz to $(Join-Path $InstallDir 'zz.exe')"
Write-Host "Open a new terminal if an existing session does not recognize zz or globally installed package commands."
