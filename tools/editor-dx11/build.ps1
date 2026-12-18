# Requires the Windows SDK (fxc) and Rust MSVC. Keep the registry sources untouched.
$ErrorActionPreference = 'Stop'
Push-Location $PSScriptRoot
$previousTarget = $env:CARGO_TARGET_DIR
$lock = [IO.File]::ReadAllBytes("$PSScriptRoot/Cargo.lock")
try {
    $env:CARGO_TARGET_DIR = Join-Path $PSScriptRoot target
    $metadata = cargo metadata --locked --format-version 1 --filter-platform x86_64-pc-windows-msvc
    if ($LASTEXITCODE) {throw 'Failed to resolve pinned dependencies'}
    $package = ($metadata | ConvertFrom-Json).packages | Where-Object name -eq 'egui-directx11'
    $src = Split-Path $package.manifest_path
    $fxc = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\fxc.exe" | Sort-Object FullName -Descending | Select-Object -First 1
    if (!$fxc) {throw 'Install Windows SDK with fxc.exe'}
    New-Item -ItemType Directory -Force target/sm4 | Out-Null
    Copy-Item -Recurse -Force "$src/*" target/sm4
    foreach ($stage in 'vs','ps') {
        & $fxc.FullName /T "${stage}_4_0" /E "${stage}_main" /Fo "target/sm4/shaders/egui_${stage}.bin" target/sm4/shaders/egui.hlsl
        if ($LASTEXITCODE) {throw "SM4 shader compilation failed for $stage"}
    }
    cargo build --offline --release --config 'patch.crates-io.egui-directx11.path="target/sm4"'
    if ($LASTEXITCODE) {throw 'Failed to build DX11 editor'}
} finally {
    [IO.File]::WriteAllBytes("$PSScriptRoot/Cargo.lock", $lock)
    $env:CARGO_TARGET_DIR = $previousTarget
    Pop-Location
}
