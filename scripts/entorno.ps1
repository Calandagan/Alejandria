$raiz = Split-Path -Parent $PSScriptRoot
$env:RUSTUP_HOME = Join-Path $raiz 'herramientas\rustup'
$env:CARGO_HOME  = Join-Path $raiz 'herramientas\cargo'
$env:TMP = Join-Path $raiz 'herramientas\tmp'; $env:TEMP = $env:TMP
$env:npm_config_cache = Join-Path $raiz 'herramientas\npm-cache'
$mingwLocal = Join-Path $raiz 'herramientas\mingw64\bin'
$env:Path = "$env:CARGO_HOME\bin;$mingwLocal;C:\msys64\mingw64\bin;$env:Path"
New-Item -ItemType Directory -Force $env:TMP | Out-Null
