# Ejecutar aunque PowerShell bloquee scripts: powershell -ExecutionPolicy Bypass -File scripts\instalar-escriba.ps1
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'entorno.ps1')
Set-Location $raiz

if (-not (Get-Command npm.cmd -ErrorAction SilentlyContinue)) {
    throw 'npm no está instalado. Instala Node.js y vuelve a ejecutar este script.'
}

$env:npm_config_update_notifier = 'false'
$env:npm_config_fund = 'false'
$env:npm_config_audit = 'false'
npm.cmd install --prefix 'herramientas\claude-code' '@anthropic-ai/claude-code'
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

$configClaude = (Join-Path $raiz 'herramientas\claude-config').Replace("'", "''")
$ejecutableClaude = (Join-Path $raiz 'herramientas\claude-code\node_modules\@anthropic-ai\claude-code\bin\claude.exe').Replace("'", "''")
Write-Output 'Para iniciar sesión en Claude Code, ejecuta estas dos líneas en PowerShell.'
Write-Output ('$env:CLAUDE_CONFIG_DIR = ''{0}''' -f $configClaude)
Write-Output ('& ''{0}''' -f $ejecutableClaude)
