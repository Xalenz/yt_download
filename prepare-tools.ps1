$ErrorActionPreference = 'Stop'
$source = Join-Path (Split-Path -Parent $PSScriptRoot) 'Файлы'
$bundle = Join-Path $PSScriptRoot 'bundle\tools'
New-Item -ItemType Directory -Force -Path $bundle | Out-Null
# Pinned to the supplied Windows x64 distribution. Review hashes before replacing any tool.
$hashes = @{
    'yt-dlp.exe' = '622ED48023CAC1DAA52A3BF3A6AC38F03514DE214B5F0FA069389FD0F6D17E5C'
    'ffmpeg.exe' = 'ED8F66CB877087A96F5BBB40A2944F0E764F2AD8870D5CB647360D912E62BC07'
    'ffprobe.exe' = 'DF0199F606FAA88E9AD192732A7C3987ACFB647663534C297772E17730611A08'
    'deno.exe' = '924397800533D3EB0ED0C889B20AD70E18B970D93ACD8135BC043F425E528266'
}
$deno = Join-Path $source 'deno-x86_64-pc-windows-msvc.zip'
if ((Get-FileHash -LiteralPath $deno).Hash -ne 'cba84b26e0df5ae7f74fc66b86a95b866872a86292ebd84fa1e959927edd93bf') {
    throw 'The supplied Deno 2.9.8 archive does not match the pinned checksum.'
}
Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive = [IO.Compression.ZipFile]::OpenRead($deno)
try {
    [IO.Compression.ZipFileExtensions]::ExtractToFile($archive.GetEntry('deno.exe'), (Join-Path $bundle 'deno.exe'), $true)
} finally {
    $archive.Dispose()
}
foreach ($name in $hashes.Keys) {
    $path = Join-Path $bundle $name
    if ($name -ne 'deno.exe') { Copy-Item -LiteralPath (Join-Path $source $name) -Destination $path }
    if ((Get-FileHash -LiteralPath $path).Hash -ne $hashes[$name]) { throw "Unexpected SHA-256 for $name" }
}

& (Join-Path $bundle 'yt-dlp.exe') --ignore-config --no-plugin-dirs --version
if ($LASTEXITCODE -ne 0) { throw 'yt-dlp.exe failed its version check.' }
& (Join-Path $bundle 'deno.exe') --version
if ($LASTEXITCODE -ne 0) { throw 'deno.exe failed its version check.' }
foreach ($program in @('ffmpeg', 'ffprobe')) {
    & (Join-Path $bundle "$program.exe") -version | Select-Object -First 1
    if ($LASTEXITCODE -ne 0) { throw "$program.exe failed its version check." }
}

$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
$installations = & $vswhere -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
$runtime = foreach ($installation in $installations) {
    $redistRoot = Join-Path $installation 'VC\Redist\MSVC'
    if (Test-Path -LiteralPath $redistRoot) {
        Get-ChildItem -LiteralPath $redistRoot -Directory | ForEach-Object {
            Get-Item -Path (Join-Path $_.FullName 'x64\Microsoft.VC*.CRT\vcruntime140.dll') -ErrorAction SilentlyContinue
        }
    }
}
$runtime = $runtime | Sort-Object { [Version]$_.VersionInfo.FileVersionRaw } -Descending | Select-Object -First 1
if (-not $runtime) {
    throw 'The x64 vcruntime140.dll was not found in the Visual Studio redistributable files.'
}
$bundledRuntime = Join-Path $PSScriptRoot 'bundle\vcruntime140.dll'
if (-not (Test-Path -LiteralPath $bundledRuntime) -or
    (Get-FileHash -LiteralPath $bundledRuntime).Hash -ne (Get-FileHash -LiteralPath $runtime.FullName).Hash) {
    Copy-Item -LiteralPath $runtime.FullName -Destination $bundledRuntime
}
