# Ejecutar aunque PowerShell bloquee scripts: powershell -ExecutionPolicy Bypass -File scripts\iniciar.ps1
# El ejecutable guarda registros en <datos>\registros (por defecto datos\registros).
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'entorno.ps1')
Set-Location $raiz

$ejecutable = Join-Path $raiz 'target\release\alejandria.exe'
if (-not (Test-Path -LiteralPath $ejecutable -PathType Leaf)) {
    throw "No existe $ejecutable. Compila primero la versión release."
}

$ErrorActionPreference = 'Continue'
& $ejecutable servir
exit $LASTEXITCODE
