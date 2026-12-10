# Si Alejandria ya responde 200, no hace nada; si no, ejecuta iniciar.ps1 y sale con su codigo.
# Lo usa la tarea programada Alejandria (ver instalar-inicio.ps1).
$ErrorActionPreference = 'Stop'
$raiz = Split-Path -Parent $PSScriptRoot
$direccion = '127.0.0.1:8090'

try {
    $configuracion = Join-Path $raiz 'alejandria.toml'
    if (Test-Path -LiteralPath $configuracion -PathType Leaf) {
        $enServidor = $false
        foreach ($linea in Get-Content -LiteralPath $configuracion) {
            $texto = $linea.Trim()
            if ($texto -match '^\[\s*([^\]]+?)\s*\]') {
                $enServidor = ($Matches[1].Trim() -eq 'servidor')
                continue
            }
            if ($enServidor -and $texto -match '^direccion\s*=\s*(?<valor>.+)$') {
                $valor = ($Matches['valor'].Trim() -replace '\s+#.*$', '').Trim()
                $direccion = $valor.Trim([char[]]@('"', "'"))
                if (-not [string]::IsNullOrWhiteSpace($direccion)) {
                    break
                }
            }
        }
    }
}
catch {
    $direccion = '127.0.0.1:8090'
}
if ([string]::IsNullOrWhiteSpace($direccion)) {
    $direccion = '127.0.0.1:8090'
}

try {
    $respuesta = Invoke-WebRequest -UseBasicParsing -Uri "http://$direccion/" -TimeoutSec 5
    if ($respuesta.StatusCode -eq 200) {
        exit 0
    }
}
catch {
    # Todavia no responde: se arranca el servidor mas abajo.
}

$iniciar = Join-Path $PSScriptRoot 'iniciar.ps1'
& powershell.exe -NoProfile -ExecutionPolicy Bypass -File $iniciar
exit $LASTEXITCODE
