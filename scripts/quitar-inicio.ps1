# Borra la tarea programada Alejandria. No detiene el servidor en ejecucion.
# Ejecutar: powershell -ExecutionPolicy Bypass -File scripts\quitar-inicio.ps1
$ErrorActionPreference = 'Stop'

$tarea = Get-ScheduledTask -TaskName 'Alejandria' -ErrorAction SilentlyContinue
if ($null -ne $tarea) {
    Unregister-ScheduledTask -TaskName 'Alejandria' -Confirm:$false
}
