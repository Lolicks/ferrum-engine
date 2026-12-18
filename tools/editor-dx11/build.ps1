$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$env:CARGO_TARGET_DIR = Join-Path $PSScriptRoot target
cargo fetch --target x86_64-pc-windows-msvc
if ($LASTEXITCODE) {throw 'fetch'}
$fxc = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\fxc.exe" | Sort-Object FullName -Descending | Select-Object -First 1
$src = Get-Item "$env:USERPROFILE\.cargo\registry\src\*\egui-directx11-0.8.0" | Select-Object -First 1
New-Item -Type Directory -Force target/sm4 | Out-Null
Copy-Item -Recurse -Force "$($src.FullName)/*" target/sm4
foreach ($stage in 'vs','ps') {
    & $fxc.FullName /T "${stage}_4_0" /E "${stage}_main" /Fo "target/sm4/shaders/egui_${stage}.bin" target/sm4/shaders/egui.hlsl
    if ($LASTEXITCODE) {throw 'shader'}
}
cargo build --release --config 'patch.crates-io.egui-directx11.path="target/sm4"'
if ($LASTEXITCODE) {throw 'editor'}
