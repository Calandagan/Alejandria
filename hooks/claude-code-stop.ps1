# Non-blocking Claude Code Stop hook for Alejandria.
# Checks loopback availability and prints a short reminder without failing the hook.

$ErrorActionPreference = "SilentlyContinue"
$baseUrl = if ($env:ALEJANDRIA_URL) { $env:ALEJANDRIA_URL.TrimEnd('/') } else { "http://127.0.0.1:8090" }

try {
    $null = Invoke-WebRequest -Uri "$baseUrl/" -Method Head -TimeoutSec 2 -UseBasicParsing
    Write-Host "[Alejandria] Server reachable at $baseUrl. If you completed work, remember to call registrar_acta."
} catch {
    Write-Host "[Alejandria] Server not reachable at $baseUrl (watcher will still import transcripts when started)."
}

exit 0
