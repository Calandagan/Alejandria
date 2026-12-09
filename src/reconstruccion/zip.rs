//! Lectura de zips con el `tar.exe` de Windows (bsdtar). Nada se extrae a disco: el contenido
//! de un miembro llega por la salida estándar (`-O`).

use std::env;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

/// Miembros del zip, en el orden en que los lista `tar.exe -tf`. Las carpetas terminan en `/`.
pub fn listar_miembros(zip: &Path) -> Result<Vec<String>> {
    let salida = tar()?
        .arg("-tf")
        .arg(zip)
        .output()
        .with_context(|| format!("ejecutar tar.exe sobre {}", zip.display()))?;
    if !salida.status.success() {
        bail!(
            "tar.exe no pudo listar {} ({}): {}",
            zip.display(),
            salida.status,
            String::from_utf8_lossy(&salida.stderr).trim()
        );
    }
    Ok(salida
        .stdout
        .split(|byte| *byte == b'\n')
        .map(|linea| nombre_de_miembro(linea.strip_suffix(b"\r").unwrap_or(linea)))
        .filter(|miembro| !miembro.is_empty())
        .collect())
}

/// Texto de un miembro del zip, o `None` si pasa de `maximo` bytes. Se leen a lo sumo
/// `maximo + 1` bytes: un miembro enorme no llega entero a memoria.
pub fn leer_miembro(zip: &Path, miembro: &str, maximo: u64) -> Result<Option<String>> {
    let mut proceso = tar()?
        .arg("-xOf")
        .arg(zip)
        // Tras `--`, un miembro que empiece con `-` no se toma como opción.
        .arg("--")
        .arg(miembro)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("ejecutar tar.exe sobre {}", zip.display()))?;
    let mut bytes = Vec::new();
    let lectura = proceso
        .stdout
        .take()
        .context("tar.exe no entregó su salida")?
        .take(maximo.saturating_add(1))
        .read_to_end(&mut bytes);
    if let Err(error) = lectura {
        let _ = proceso.kill();
        let _ = proceso.wait();
        return Err(error).with_context(|| format!("leer {miembro} de {}", zip.display()));
    }
    if bytes.len() as u64 > maximo {
        let _ = proceso.kill();
        let _ = proceso.wait();
        return Ok(None);
    }
    let salida = proceso
        .wait_with_output()
        .with_context(|| format!("esperar a tar.exe sobre {}", zip.display()))?;
    if !salida.status.success() {
        bail!(
            "tar.exe no pudo leer {miembro} de {} ({}): {}",
            zip.display(),
            salida.status,
            String::from_utf8_lossy(&salida.stderr).trim()
        );
    }
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// `%SystemRoot%\System32\tar.exe`, siempre por ruta completa: el `tar` del PATH puede ser
/// otro (el de MSYS, por ejemplo) y no leer zips.
fn tar() -> Result<Command> {
    let sistema = env::var_os("SystemRoot")
        .context("falta SystemRoot: los zips se leen con el tar.exe de Windows")?;
    let mut comando = Command::new(PathBuf::from(sistema).join("System32").join("tar.exe"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // El servicio no tiene consola: tar no debe abrir una ventana por cada zip.
        comando.creation_flags(0x0800_0000);
    }
    comando.stdin(Stdio::null());
    Ok(comando)
}

/// `tar.exe` escribe los nombres en la página de códigos ANSI del sistema, no en UTF-8. Si la
/// línea no es UTF-8 válido se lee como Latin-1, que coincide con la página 1252 en las letras
/// acentuadas: así `decisión.md` vuelve a nombrarse igual al pedirlo con `leer_miembro`.
fn nombre_de_miembro(linea: &[u8]) -> String {
    match std::str::from_utf8(linea) {
        Ok(nombre) => nombre.to_owned(),
        Err(_) => linea.iter().map(|&byte| char::from(byte)).collect(),
    }
}
