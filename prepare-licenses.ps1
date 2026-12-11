param([string]$Cargo = 'cargo')
$ErrorActionPreference = 'Stop'
$manifest = Join-Path $PSScriptRoot 'Cargo.toml'
$options = @('--locked', '--offline', '--manifest-path', $manifest)
$metadata = & $Cargo metadata @options --format-version 1 --filter-platform x86_64-pc-windows-msvc | ConvertFrom-Json
if ($LASTEXITCODE) { throw 'Cannot read local crate metadata.' }
$tree = & $Cargo tree @options --edges normal --prefix none --format '{p}'
if ($LASTEXITCODE) { throw 'Cannot list Rust dependencies.' }
$dependencies = $tree | ForEach-Object { $_ -replace ' \(.*$', '' } | Sort-Object -Unique
$packages = $metadata.packages | Where-Object { $_.source -and "$($_.name) v$($_.version)" -in $dependencies }
if (!$packages -or $packages.Count -ne $dependencies.Count - 1) { throw 'Incomplete dependency inventory.' }

# Group identical texts, retaining the names of all crates to which each applies.
$texts = [Collections.Generic.Dictionary[string,object]]::new()
$lines = foreach ($package in $packages) {
    $id = "$($package.name) $($package.version)"
    "$id | $($package.license) | https://crates.io/crates/$($package.name)/$($package.version)"
    $directory = Split-Path -Parent $package.manifest_path
    foreach ($file in Get-ChildItem -LiteralPath $directory -File -Filter '*') {
        if ($file.Name -notmatch '^(LICENSE|LICENCE|COPYING|NOTICE)([-_.]|$)') { continue }
        $body = [IO.File]::ReadAllText($file.FullName).Trim()
        if (!$body) { continue }
        if (!$texts.ContainsKey($body)) { $texts[$body] = [Collections.Generic.List[string]]::new() }
        $texts[$body].Add("$id / $($file.Name)")
    }
}
$output = Join-Path $PSScriptRoot 'bundle\rust-licenses.txt'
@(
    'Rust dependencies - versions, declared licenses and source packages'
    $lines
    'License and notice files included at the root of the source packages'
    foreach ($item in $texts.GetEnumerator()) {
        ''
        '--------------------------------------------------------------------------------'
        $item.Value
        ''
        $item.Key
    }
) | Set-Content -LiteralPath $output -Encoding UTF8
Write-Host "Rust license inventory: $($packages.Count) packages, $($texts.Count) distinct texts."
