# Registra (o reemplaza) la tarea programada Alejandria del usuario actual, sin administrador.
# Ejecutar: powershell -ExecutionPolicy Bypass -File scripts\instalar-inicio.ps1
$ErrorActionPreference = 'Stop'
$raiz = Split-Path -Parent $PSScriptRoot
$servirSiempre = Join-Path $PSScriptRoot 'servir-siempre.ps1'
$usuario = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name

# Sin ventana visible y propagando el codigo de salida a la tarea (para que "reiniciar si falla" funcione):
# conhost.exe --headless devuelve siempre 0 aunque el hijo salga con error (medido), asi que no serviria.
$accion = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File `"$servirSiempre`"" -WorkingDirectory $raiz

# Al iniciar sesion y, como vigilante, cada 5 minutos sin fin (sin RepetitionDuration).
$inicioSesion = New-ScheduledTaskTrigger -AtLogOn -User $usuario
$vigilante = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(1) -RepetitionInterval (New-TimeSpan -Minutes 5)

# ExecutionTimeLimit 0: sin limite de tiempo de ejecucion.
$ajustes = New-ScheduledTaskSettingsSet `
    -MultipleInstances IgnoreNew `
    -ExecutionTimeLimit 0 `
    -RestartCount 3 `
    -RestartInterval (New-TimeSpan -Minutes 1) `
    -AllowStartIfOnBatteries `
    -DontStopIfGoingOnBatteries `
    -StartWhenAvailable `
    -DontStopOnIdleEnd

$principal = New-ScheduledTaskPrincipal -UserId $usuario -LogonType Interactive -RunLevel Limited

Register-ScheduledTask -TaskName 'Alejandria' -Action $accion -Trigger $inicioSesion, $vigilante -Settings $ajustes -Principal $principal -Description 'Start Alejandria at logon and keep it running (5-minute watchdog).' -Force | Out-Null
