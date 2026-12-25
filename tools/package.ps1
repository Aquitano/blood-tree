# Builds target\blood-tree-windows-x64.zip, which runs on any PC with 64-bit Windows 10 or 11.
# It has its own target folder, because leaving the user's name out of the programs changes how everything is compiled.
$ErrorActionPreference = 'Stop'
Set-Location "$PSScriptRoot\.."
$env:PATH = "$(Split-Path (mise which blood));$env:PATH"
$env:CARGO_TARGET_DIR = "$PWD\target\package"
$env:RUSTFLAGS = "--remap-path-prefix=$HOME=home --remap-path-prefix=$HOME\.cargo=cargo --remap-path-prefix=$PWD=blood-tree"
cargo build --release --locked
if ($LASTEXITCODE) { exit $LASTEXITCODE }

$runtime = Get-ChildItem "$env:ProgramFiles\Microsoft Visual Studio\*\*\VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT\vcruntime140.dll" |
    Sort-Object { [version]$_.VersionInfo.FileVersion } | Select-Object -Last 1
if (-not $runtime) { throw 'Install the MSVC toolchain: vcruntime140.dll is missing.' }

$folder = "$env:CARGO_TARGET_DIR\blood-tree"
New-Item -ItemType Directory -Force $folder | Out-Null
Copy-Item "$env:CARGO_TARGET_DIR\release\blood-tree.exe", "$env:CARGO_TARGET_DIR\release\bt.exe", "$env:CARGO_TARGET_DIR\release\bloodtree.dll", $runtime $folder
Copy-Item README.md, LICENSE $folder
New-Item -ItemType Directory -Force "$folder\assets" | Out-Null
Copy-Item assets\tree.png, assets\readme-screenshot.png "$folder\assets"
Copy-Item cli\README.md "$folder\bt-README.md"
foreach ($file in Get-ChildItem $folder | Where-Object Extension -in '.exe', '.dll') {
    $text = [Text.Encoding]::Latin1.GetString([IO.File]::ReadAllBytes($file.FullName)).Replace("`0", '')
    if ($text.Contains($env:USERNAME)) { throw "$($file.Name) contains the user name." }
}
Compress-Archive $folder target\blood-tree-windows-x64.zip -Force
Get-Item target\blood-tree-windows-x64.zip
