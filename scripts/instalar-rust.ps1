$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'entorno.ps1')

$descargas = Join-Path $raiz 'herramientas\descargas'
New-Item -ItemType Directory -Force $descargas | Out-Null
$instalador = Join-Path $descargas 'rustup-init.exe'
$origen = 'https://static.rust-lang.org/rustup/dist/x86_64-pc-windows-gnu/rustup-init.exe'
Invoke-WebRequest -UseBasicParsing -Uri $origen -OutFile $instalador

& $instalador -y --no-modify-path --profile minimal --default-host x86_64-pc-windows-gnu --default-toolchain stable
if ($LASTEXITCODE -ne 0) {
    throw "rustup-init.exe terminó con código $LASTEXITCODE."
}
