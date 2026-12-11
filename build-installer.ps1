param(
    [string]$Compiler = (Join-Path $PSScriptRoot 'bundle\inno\ISCC.exe'),
    [switch]$Offline
)

$ErrorActionPreference = 'Stop'
$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if ($cargo) {
    $cargo = $cargo.Source
} else {
    $cargo = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
}

$manifest = Join-Path $PSScriptRoot 'Cargo.toml'
$targetDir = Join-Path $PSScriptRoot 'target'
$buildOptions = @('build', '--locked', '--release', '--manifest-path', $manifest, '--target-dir', $targetDir)
if ($Offline) {
    $buildOptions += '--offline'
}

& $cargo @buildOptions
if ($LASTEXITCODE -ne 0) { throw 'Cargo build failed.' }

& (Join-Path $PSScriptRoot 'prepare-tools.ps1')
$metadata = & $cargo metadata --no-deps --locked --offline --format-version 1 --manifest-path $manifest | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw 'Cargo metadata failed.' }
$version = ($metadata.packages | Where-Object name -eq 'owncast').version
if ($version -notmatch '^\d+\.\d+\.\d+$') { throw 'Unexpected package version.' }
& (Join-Path $PSScriptRoot 'prepare-licenses.ps1') -Cargo $cargo

& $Compiler "/DAppRelease=$version" (Join-Path $PSScriptRoot 'installer.iss')
if ($LASTEXITCODE -ne 0) { throw 'Inno Setup compilation failed.' }
