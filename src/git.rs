use std::path::Path;
use std::process::{Command, Output};

use anyhow::{Context, Result, bail};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EstadoGit {
    pub rama: String,
    pub commit: String,
    pub sucios: Vec<String>,
    pub en_remoto: bool,
}

/// Devuelve la raíz del repositorio que contiene `carpeta`.
pub fn raiz(carpeta: &Path) -> Result<std::path::PathBuf> {
    let salida = ejecutar(comando(carpeta).args(["rev-parse", "--show-toplevel"]))?;
    Ok(std::path::PathBuf::from(texto(salida)))
}

pub fn estado(carpeta: &Path) -> Result<EstadoGit> {
    let rama = texto(ejecutar(comando(carpeta).args(["rev-parse", "--abbrev-ref", "HEAD"]))?);
    let commit = texto(ejecutar(comando(carpeta).args(["rev-parse", "HEAD"]))?);
    // Con `--untracked-files=all` git lista cada archivo nuevo; sin ello, una carpeta sin
    // seguimiento aparece como `nuevo/` y sus archivos no coinciden con ninguna ruta del cambio.
    let salida = ejecutar(comando(carpeta).args([
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
    ]))?;
    let sucios = analizar_status(&salida);
    let remotos = ejecutar(comando(carpeta).args(["branch", "-r", "--contains", "HEAD"]))?;
    let en_remoto = !texto(remotos).trim().is_empty();
    Ok(EstadoGit {
        rama,
        commit,
        sucios,
        en_remoto,
    })
}

pub fn diff(carpeta: &Path, archivos: &[String]) -> Result<String> {
    if archivos.is_empty() {
        return Ok(String::new());
    }
    let mut comando = comando(carpeta);
    // Las rutas vienen de registros de agentes: se toman al pie de la letra (sin comodines ni
    // magia de pathspec) y no se ejecuta ningún programa externo configurado en el repo.
    // `diff.autoRefreshIndex=false` hace falta aunque ya haya `--no-optional-locks`: `git diff`
    // reescribe el índice (con `index.lock`) para refrescar las fechas de los archivos, y
    // `--no-optional-locks` no lo evita.
    comando
        .arg("--literal-pathspecs")
        .args(["-c", "diff.autoRefreshIndex=false"])
        .args(["diff", "--no-ext-diff", "--no-textconv", "HEAD", "--"])
        .args(archivos);
    Ok(texto(ejecutar(&mut comando)?))
}

/// Archivos que git considera parte de la carpeta: los seguidos más los nuevos que no ignora
/// (`.gitignore`, `.git/info/exclude` y la exclusión global), con rutas relativas y `/`.
///
/// Git no entra en repositorios ni worktrees anidados: los deja fuera de la lista, así que
/// las copias de trabajo de los agentes que ignora el repo no se cuelan como documentos.
pub fn archivos(carpeta: &Path) -> Result<Vec<String>> {
    let salida = ejecutar(comando(carpeta).args([
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
    ]))?;
    let mut archivos: Vec<String> = salida
        .split(|byte| *byte == 0)
        .filter(|registro| !registro.is_empty())
        .map(|registro| String::from_utf8_lossy(registro).replace('\\', "/"))
        // Un repo anidado o un submódulo se lista como carpeta (`nombre/`): no es un archivo.
        .filter(|ruta| !ruta.ends_with('/'))
        .collect();
    archivos.sort();
    archivos.dedup();
    Ok(archivos)
}

fn comando(carpeta: &Path) -> Command {
    let mut comando = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // El servicio no tiene consola: git no debe abrir una ventana por cada consulta.
        comando.creation_flags(0x0800_0000);
    }
    // `--no-optional-locks` evita que git cree `index.lock` o refresque el índice en repos
    // ajenos mientras el usuario trabaja en ellos: todo lo de aquí es de solo lectura.
    comando
        .args(["-c", "core.quotepath=false", "-C"])
        .arg(carpeta)
        .arg("--no-optional-locks");
    for variable in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
    ] {
        comando.env_remove(variable);
    }
    comando
}

fn ejecutar(comando: &mut Command) -> Result<Vec<u8>> {
    let salida = comando.output().context("ejecutar git en el proyecto")?;
    comprobar(salida).map(|salida| salida.stdout)
}

fn comprobar(salida: Output) -> Result<Output> {
    if !salida.status.success() {
        bail!(
            "git falló ({}): {}",
            salida.status,
            String::from_utf8_lossy(&salida.stderr).trim()
        );
    }
    Ok(salida)
}

fn texto(salida: Vec<u8>) -> String {
    String::from_utf8_lossy(&salida).trim_end_matches(['\r', '\n']).to_owned()
}

fn analizar_status(salida: &[u8]) -> Vec<String> {
    let mut registros = salida.split(|byte| *byte == 0);
    let mut sucios = Vec::new();
    while let Some(registro) = registros.next() {
        if registro.len() < 4 {
            continue;
        }
        sucios.push(String::from_utf8_lossy(&registro[3..]).replace('\\', "/"));
        if registro[0] == b'R' || registro[0] == b'C' || registro[1] == b'R' || registro[1] == b'C' {
            if let Some(origen) = registros.next().filter(|origen| !origen.is_empty()) {
                sucios.push(String::from_utf8_lossy(origen).replace('\\', "/"));
            }
        }
    }
    sucios
}
