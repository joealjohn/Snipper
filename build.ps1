# Builds dist\SnipperSetup.exe (the installer, with the app inside).
$ErrorActionPreference = 'Stop'
Push-Location $PSScriptRoot
try {
    cargo build --release -p snipper
    if ($LASTEXITCODE) { throw 'building the app failed' }
    cargo build --release -p snipper-setup
    if ($LASTEXITCODE) { throw 'building the installer failed' }
    New-Item -ItemType Directory -Force dist | Out-Null
    Copy-Item target\release\snipper-setup.exe dist\SnipperSetup.exe -Force
    Get-Item target\release\snipper.exe, dist\SnipperSetup.exe | ForEach-Object { '{0}  {1:N0} KB' -f $_.Name, ($_.Length / 1KB) }
} finally { Pop-Location }
