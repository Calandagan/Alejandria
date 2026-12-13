use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Utc};
use serde::{Serialize, de::DeserializeOwned};
use toml::Value;

use crate::documento::{parsear, serializar};
use crate::modelo::{Acta, Cambio, Decision, Idea, PaginaComponente, Revision, nuevo_id};
use crate::secretos::{Filtro, recortar};

const EDAD_MAXIMA_INDEX_LOCK: Duration = Duration::from_secs(10 * 60);
static CONTADOR_TEMPORALES: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
pub struct Biblioteca {
    raiz: PathBuf,
    filtro: Arc<Filtro>,
    escritura: Arc<Mutex<()>>,
}

struct TurnoBiblioteca<'a> {
    // Al cerrar el archivo se libera primero el candado entre procesos.
    _archivo: File,
    _mutex: MutexGuard<'a, ()>,
}

impl Biblioteca {
    pub fn abrir(raiz: &Path, filtro: Arc<Filtro>) -> Result<Biblioteca> {
        fs::create_dir_all(raiz).context("crear la raíz de la biblioteca")?;
        let raiz = std::path::absolute(raiz)?;
        if !raiz.join(".git").try_exists()? {
            ejecutar(git(&raiz).args(["init", "-b", "main"]))?;
        }
        Ok(Self {
            raiz,
            filtro,
            escritura: Arc::new(Mutex::new(())),
        })
    }

    pub fn raiz(&self) -> &Path {
        &self.raiz
    }

    fn bloquear(&self) -> Result<TurnoBiblioteca<'_>> {
        let mutex = self.escritura.lock().unwrap_or_else(|error| {
            tracing::error!("Se recuperó el mutex envenenado de la biblioteca");
            error.into_inner()
        });
        let archivo = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.raiz.join(".git/alejandria.lock"))
            .context("abrir el archivo de bloqueo de la biblioteca")?;
        archivo.lock().context("bloquear la biblioteca")?;
        Ok(TurnoBiblioteca {
            _archivo: archivo,
            _mutex: mutex,
        })
    }

    pub fn guardar_acta(&self, acta: Acta) -> Result<Acta> {
        let (mut acta, eliminados) = self.filtrar_encabezado(&acta, Some(8000))?;
        acta.secretos_eliminados = eliminados;
        let carpeta = carpeta_mes(&acta.proyecto, "actas", acta.fecha)?;
        let _turno = self.bloquear()?;
        let ruta = if acta.id.is_empty() {
            loop {
                acta.id = nuevo_id('A', acta.fecha);
                let ruta = carpeta.join(format!("{}.md", acta.id));
                if !self.raiz.join(&ruta).try_exists()? {
                    break ruta;
                }
            }
        } else {
            ensure!(
                self.buscar(&acta.proyecto, "actas", &acta.id)?.is_none(),
                "el acta ya existe"
            );
            carpeta.join(format!("{}.md", acta.id))
        };
        ensure!(!self.raiz.join(&ruta).try_exists()?, "el acta ya existe");
        let modelo = acta.agente.modelo.as_deref().unwrap_or("desconocido");
        let nombre = format!("{} ({modelo})", acta.agente.herramienta);
        let autor = format!("{} <agente@alejandria.local>", nombre_git(&nombre));
        self.escribir(&ruta, &serializar(&acta, "")?, &autor, "Guardar acta")?;
        Ok(acta)
    }

    pub fn guardar_cambio(&self, c: &Cambio, cuerpo: &str, proveedor: &str) -> Result<()> {
        let (c, _) = self.filtrar_encabezado(c, None)?;
        componente(&c.id)?;
        let ruta = carpeta_mes(&c.proyecto, "cambios", c.fecha)?.join(format!("{}.md", c.id));
        let cuerpo = self.filtro.filtrar(cuerpo).texto;
        let proveedor = nombre_git(&self.filtro.filtrar(proveedor).texto);
        let autor = format!("escriba ({proveedor}) <escriba@alejandria.local>");
        let _turno = self.bloquear()?;
        self.escribir(&ruta, &serializar(&c, &cuerpo)?, &autor, "Guardar cambio")
    }

    pub fn guardar_ficha(&self, proyecto: &str, texto: &str, autor: &str) -> Result<()> {
        let proyecto = self.filtro.filtrar(proyecto).texto;
        let ruta = componente(&proyecto)?.join("FICHA.md");
        let texto = self.filtro.filtrar(texto).texto;
        let autor = self.autor_git(autor);
        let _turno = self.bloquear()?;
        self.escribir(&ruta, &texto, &autor, "Guardar ficha")
    }

    pub fn guardar_idea(&self, idea: &Idea, cuerpo: &str, autor: &str) -> Result<()> {
        let (idea, _) = self.filtrar_encabezado(idea, None)?;
        let ruta = ruta_plana(&idea.proyecto, "ideas", &idea.id)?;
        self.guardar_documento(&idea, &ruta, cuerpo, autor, "Guardar idea")
    }

    pub fn guardar_decision(&self, decision: &Decision, cuerpo: &str, autor: &str) -> Result<()> {
        let (decision, _) = self.filtrar_encabezado(decision, None)?;
        let ruta = ruta_plana(&decision.proyecto, "decisiones", &decision.id)?;
        self.guardar_documento(&decision, &ruta, cuerpo, autor, "Guardar decisión")
    }

    pub fn guardar_componente(&self, pagina: &PaginaComponente, cuerpo: &str, autor: &str) -> Result<()> {
        let (pagina, _) = self.filtrar_encabezado(pagina, None)?;
        let ruta = ruta_plana(&pagina.proyecto, "componentes", &pagina.componente)?;
        self.guardar_documento(&pagina, &ruta, cuerpo, autor, "Guardar componente")
    }

    pub fn guardar_revision(&self, proyecto: &str, revision: &Revision, autor: &str) -> Result<()> {
        let (revision, _) = self.filtrar_encabezado(revision, None)?;
        let ruta = componente(proyecto)?.join("revision.toml");
        let texto = toml::to_string(&revision).context("serializar la revisión")?;
        let autor = self.autor_git(autor);
        let _turno = self.bloquear()?;
        self.escribir(&ruta, &texto, &autor, "Guardar revisión")
    }

    /// Escribe un documento con encabezado TOML; el encabezado ya viene filtrado.
    fn guardar_documento<T: Serialize>(
        &self,
        encabezado: &T,
        ruta: &Path,
        cuerpo: &str,
        autor: &str,
        mensaje: &str,
    ) -> Result<()> {
        let cuerpo = self.filtro.filtrar(cuerpo).texto;
        let autor = self.autor_git(autor);
        let _turno = self.bloquear()?;
        self.escribir(ruta, &serializar(encabezado, &cuerpo)?, &autor, mensaje)
    }

    /// Un autor sin correo recibe el de los agentes de la biblioteca.
    fn autor_git(&self, autor: &str) -> String {
        let autor = self.filtro.filtrar(autor).texto;
        if autor.contains('<') {
            autor
        } else {
            format!("{} <agente@alejandria.local>", nombre_git(&autor))
        }
    }

    pub fn borrar_cambio(&self, proyecto: &str, id: &str, autor: &str) -> Result<()> {
        let autor = self.autor_git(autor);
        let _turno = self.bloquear()?;
        let Some(ruta) = self.buscar(proyecto, "cambios", id)? else {
            return Ok(());
        };
        let relativa = ruta
            .strip_prefix(&self.raiz)
            .context("el cambio quedó fuera de la biblioteca")?;
        self.quitar(relativa, &autor, "Borrar cambio")
    }

    pub fn borrar_idea(&self, proyecto: &str, id: &str, autor: &str) -> Result<()> {
        let ruta = ruta_plana(proyecto, "ideas", id)?;
        let autor = self.autor_git(autor);
        let _turno = self.bloquear()?;
        self.quitar(&ruta, &autor, "Borrar idea")
    }

    pub fn borrar_decision(&self, proyecto: &str, id: &str, autor: &str) -> Result<()> {
        let ruta = ruta_plana(proyecto, "decisiones", id)?;
        let autor = self.autor_git(autor);
        let _turno = self.bloquear()?;
        self.quitar(&ruta, &autor, "Borrar decisión")
    }

    pub fn borrar_componente(&self, proyecto: &str, componente: &str, autor: &str) -> Result<()> {
        let ruta = ruta_plana(proyecto, "componentes", componente)?;
        let autor = self.autor_git(autor);
        let _turno = self.bloquear()?;
        self.quitar(&ruta, &autor, "Borrar componente")
    }

    pub fn borrar_ficha(&self, proyecto: &str, autor: &str) -> Result<()> {
        let ruta = componente(proyecto)?.join("FICHA.md");
        let autor = self.autor_git(autor);
        let _turno = self.bloquear()?;
        self.quitar(&ruta, &autor, "Borrar ficha")
    }

    // Igual que `escribir`: el llamador conserva ambos candados hasta que termina el commit o la
    // restauración. Un archivo que no existe ya está borrado.
    fn quitar(&self, relativa: &Path, autor: &str, mensaje: &str) -> Result<()> {
        let ruta = self.ruta_interna(relativa)?;
        let Some(anterior) = opcional(fs::read(&ruta))? else {
            return Ok(());
        };
        limpiar_index_lock(&self.raiz)?;
        let en_indice = ejecutar(self.comando_git()?.args(["ls-files", "-z", "--"]).arg(relativa))?;
        if en_indice.is_empty() {
            // Nunca llegó a Git, así que no hay nada que registrar.
            return fs::remove_file(&ruta).context("borrar el documento");
        }
        let resultado = (|| -> Result<()> {
            ejecutar(self.comando_git()?.args(["rm", "--force", "--quiet", "--"]).arg(relativa))?;
            let mut commit = self.comando_git()?;
            commit.args(["commit", "--no-verify", "--author", autor, "-m", mensaje, "--"]);
            ejecutar(commit.arg(relativa))?;
            Ok(())
        })();
        if let Err(error) = resultado {
            // `git rm` también retira la carpeta si queda vacía.
            let restaurado = ruta
                .parent()
                .context("falta la carpeta del documento")
                .and_then(|carpeta| Ok(fs::create_dir_all(carpeta)?))
                .and_then(|()| escribir_atomico(&ruta, &anterior));
            restaurado.with_context(|| format!("{error:#}; tampoco se pudo restaurar el documento"))?;
            ejecutar(self.comando_git()?.args(["reset", "--quiet", "HEAD", "--"]).arg(relativa))
                .with_context(|| format!("{error:#}; tampoco se pudo restaurar el índice"))?;
            return Err(error);
        }
        Ok(())
    }

    // El recorrido incluye listas, opcionales y estructuras anidadas antes de escribir.
    fn filtrar_encabezado<T: Serialize + DeserializeOwned>(
        &self,
        enc: &T,
        limite: Option<usize>,
    ) -> Result<(T, u32)> {
        let mut valor = Value::try_from(enc)?;
        let mut eliminados = 0;
        filtrar_valores(&mut valor, &self.filtro, limite, &mut eliminados);
        Ok((valor.try_into()?, eliminados))
    }

    fn comando_git(&self) -> Result<Command> {
        ensure!(self.raiz.join(".git").try_exists()?, "falta el git de la biblioteca");
        let mut comando = git(&self.raiz);
        comando.args(["--git-dir=.git", "--work-tree=.", "--literal-pathspecs"]);
        Ok(comando)
    }

    // El llamador conserva ambos candados hasta que terminan el commit o la restauración.
    fn escribir(&self, relativa: &Path, texto: &str, autor: &str, mensaje: &str) -> Result<()> {
        let ruta = self.ruta_interna(relativa)?;
        limpiar_index_lock(&self.raiz)?;
        let en_indice = ejecutar(self.comando_git()?.args(["ls-files", "-z", "--"]).arg(relativa))?;
        fs::create_dir_all(ruta.parent().context("falta la carpeta del documento")?)?;
        let anterior = opcional(fs::read(&ruta))?;
        let mut agregado = false;
        let resultado = (|| -> Result<()> {
            escribir_atomico(&ruta, texto.as_bytes()).context("escribir el documento")?;
            // Un archivo nuevo debe figurar en el índice para el commit por ruta.
            if en_indice.is_empty() {
                ejecutar(self.comando_git()?.args(["add", "--force", "--intent-to-add", "--"]).arg(relativa))?;
                agregado = true;
            }
            let mut commit = self.comando_git()?;
            commit.args(["commit", "--no-verify", "--allow-empty", "--author", autor, "-m", mensaje, "--"]);
            ejecutar(commit.arg(relativa))?;
            Ok(())
        })();
        if let Err(error) = resultado {
            let restaurado = match anterior {
                Some(bytes) => escribir_atomico(&ruta, &bytes).map_err(|error| {
                    std::io::Error::other(format!("restaurar el documento: {error:#}"))
                }),
                None => opcional(fs::remove_file(&ruta)).map(|_| ()),
            };
            restaurado.with_context(|| format!("{error:#}; tampoco se pudo restaurar el documento"))?;
            if agregado {
                ejecutar(self.comando_git()?.args(["rm", "--cached", "-f", "--"]).arg(relativa))
                    .with_context(|| format!("{error:#}; tampoco se pudo restaurar el índice"))?;
            }
            return Err(error);
        }
        Ok(())
    }

    fn ruta_interna(&self, relativa: &Path) -> Result<PathBuf> {
        let mut ruta = self.raiz.clone();
        for parte in relativa {
            ruta.push(parte);
            if let Some(meta) = opcional(fs::symlink_metadata(&ruta))? {
                ensure!(!meta.file_type().is_symlink(), "la ruta contiene un enlace simbólico");
            }
        }
        Ok(ruta)
    }

    pub fn leer_ficha(&self, proyecto: &str) -> Result<Option<String>> {
        let _turno = self.bloquear()?;
        let ruta = self.ruta_interna(&componente(proyecto)?.join("FICHA.md"))?;
        Ok(opcional(fs::read_to_string(ruta))?)
    }

    pub fn leer_acta(&self, proyecto: &str, id: &str) -> Result<Acta> {
        let _turno = self.bloquear()?;
        Ok(self.leer_documento::<Acta>(proyecto, "actas", id)?.0)
    }

    pub fn leer_cambio(&self, proyecto: &str, id: &str) -> Result<(Cambio, String)> {
        let _turno = self.bloquear()?;
        self.leer_documento(proyecto, "cambios", id)
    }

    pub fn leer_idea(&self, proyecto: &str, id: &str) -> Result<(Idea, String)> {
        let _turno = self.bloquear()?;
        self.leer_plano(proyecto, "ideas", id)?.context("no se encontró la idea")
    }

    pub fn leer_decision(&self, proyecto: &str, id: &str) -> Result<(Decision, String)> {
        let _turno = self.bloquear()?;
        self.leer_plano(proyecto, "decisiones", id)?.context("no se encontró la decisión")
    }

    pub fn leer_componente(
        &self,
        proyecto: &str,
        componente: &str,
    ) -> Result<Option<(PaginaComponente, String)>> {
        let _turno = self.bloquear()?;
        self.leer_plano(proyecto, "componentes", componente)
    }

    /// Sin `revision.toml` no hay nada revisado todavía.
    pub fn leer_revision(&self, proyecto: &str) -> Result<Revision> {
        let _turno = self.bloquear()?;
        let ruta = self.ruta_interna(&componente(proyecto)?.join("revision.toml"))?;
        match opcional(fs::read_to_string(&ruta))? {
            Some(texto) => toml::from_str(&texto).with_context(|| format!("leer {}", ruta.display())),
            None => Ok(Revision::default()),
        }
    }

    fn leer_documento<T: DeserializeOwned>(
        &self,
        proyecto: &str,
        clase: &str,
        id: &str,
    ) -> Result<(T, String)> {
        let ruta = self.buscar(proyecto, clase, id)?.context("no se encontró el documento")?;
        leer(&ruta)
    }

    fn buscar(&self, proyecto: &str, clase: &str, id: &str) -> Result<Option<PathBuf>> {
        componente(id)?;
        Ok(self.documentos(proyecto, clase)?.into_iter()
            .find(|p| p.file_stem() == Some(OsStr::new(id))))
    }

    pub fn listar_actas(&self, proyecto: &str) -> Result<Vec<Acta>> {
        let _turno = self.bloquear()?;
        let mut actas = Vec::new();
        for ruta in self.documentos(proyecto, "actas")? {
            match leer(&ruta) {
                Ok((acta, _)) => actas.push(acta),
                Err(error) => tracing::warn!(ruta = %ruta.display(), %error, "Se omitió un acta ilegible"),
            }
        }
        Ok(actas)
    }

    pub fn listar_cambios(&self, proyecto: &str) -> Result<Vec<(Cambio, String)>> {
        let _turno = self.bloquear()?;
        let mut cambios = Vec::new();
        for ruta in self.documentos(proyecto, "cambios")? {
            match leer(&ruta) {
                Ok(cambio) => cambios.push(cambio),
                Err(error) => tracing::warn!(ruta = %ruta.display(), %error, "Se omitió un cambio ilegible"),
            }
        }
        Ok(cambios)
    }

    pub fn listar_ideas(&self, proyecto: &str) -> Result<Vec<(Idea, String)>> {
        let _turno = self.bloquear()?;
        self.listar_planos(proyecto, "ideas")
    }

    pub fn listar_decisiones(&self, proyecto: &str) -> Result<Vec<(Decision, String)>> {
        let _turno = self.bloquear()?;
        self.listar_planos(proyecto, "decisiones")
    }

    pub fn listar_componentes(&self, proyecto: &str) -> Result<Vec<(PaginaComponente, String)>> {
        let _turno = self.bloquear()?;
        self.listar_planos(proyecto, "componentes")
    }

    /// Lee un documento de una carpeta sin subcarpetas por fecha. Sin archivo, devuelve `None`.
    fn leer_plano<T: DeserializeOwned>(
        &self,
        proyecto: &str,
        clase: &str,
        nombre: &str,
    ) -> Result<Option<(T, String)>> {
        let ruta = self.ruta_interna(&ruta_plana(proyecto, clase, nombre)?)?;
        if !ruta.try_exists()? {
            return Ok(None);
        }
        leer(&ruta).map(Some)
    }

    /// Los documentos legibles de una carpeta sin subcarpetas por fecha, en orden de nombre.
    fn listar_planos<T: DeserializeOwned>(&self, proyecto: &str, clase: &str) -> Result<Vec<(T, String)>> {
        let carpeta = self.ruta_interna(&componente(proyecto)?.join(clase))?;
        let mut rutas = Vec::new();
        let Some(archivos) = opcional(fs::read_dir(carpeta))? else { return Ok(Vec::new()) };
        for archivo in archivos {
            let archivo = archivo?;
            let ruta = archivo.path();
            if archivo.file_type()?.is_file() && ruta.extension() == Some(OsStr::new("md")) {
                rutas.push(ruta);
            }
        }
        rutas.sort_unstable();
        let mut documentos = Vec::new();
        for ruta in rutas {
            match leer(&ruta) {
                Ok(documento) => documentos.push(documento),
                Err(error) => tracing::warn!(ruta = %ruta.display(), %error, "Se omitió un documento ilegible"),
            }
        }
        Ok(documentos)
    }

    fn documentos(&self, proyecto: &str, clase: &str) -> Result<Vec<PathBuf>> {
        let carpeta = self.ruta_interna(&componente(proyecto)?.join(clase))?;
        let mut rutas = Vec::new();
        let Some(anios) = opcional(fs::read_dir(carpeta))? else { return Ok(rutas) };
        for anio in anios {
            let anio = anio?;
            if !anio.file_type()?.is_dir() {
                continue;
            }
            for mes in fs::read_dir(anio.path())? {
                let mes = mes?;
                if !mes.file_type()?.is_dir() {
                    continue;
                }
                for archivo in fs::read_dir(mes.path())? {
                    let archivo = archivo?;
                    let ruta = archivo.path();
                    if archivo.file_type()?.is_file() && ruta.extension() == Some(OsStr::new("md")) {
                        rutas.push(ruta);
                    }
                }
            }
        }
        rutas.sort_unstable();
        Ok(rutas)
    }
}

fn carpeta_mes(proyecto: &str, clase: &str, fecha: DateTime<Utc>) -> Result<PathBuf> {
    Ok(componente(proyecto)?.join(clase).join(fecha.format("%Y/%m").to_string()))
}

/// `<proyecto>/<clase>/<nombre>.md`, para lo que se guarda sin subcarpetas por fecha.
fn ruta_plana(proyecto: &str, clase: &str, nombre: &str) -> Result<PathBuf> {
    Ok(componente(proyecto)?.join(clase).join(format!("{}.md", componente(nombre)?.display())))
}

fn componente(nombre: &str) -> Result<&Path> {
    let ruta = Path::new(nombre);
    ensure!(ruta.file_name() == Some(OsStr::new(nombre)) && !nombre.is_empty()
        && !nombre.eq_ignore_ascii_case(".git") && !nombre.ends_with(['.', ' '])
        && !nombre.contains(['/', '\\', ':', '\0']), "nombre de proyecto o documento inválido");
    Ok(ruta)
}

fn leer<T: DeserializeOwned>(ruta: &Path) -> Result<(T, String)> {
    parsear(&fs::read_to_string(ruta)?).with_context(|| format!("leer {}", ruta.display()))
}

pub(crate) fn escribir_atomico(ruta: &Path, bytes: &[u8]) -> Result<()> {
    let carpeta = ruta.parent().context("falta la carpeta del documento")?;
    let nombre = ruta.file_name().context("falta el nombre del documento")?.to_string_lossy();
    for _ in 0..100 {
        let numero = CONTADOR_TEMPORALES.fetch_add(1, Ordering::Relaxed);
        let temporal = carpeta.join(format!(".{nombre}.{}.{}.tmp", std::process::id(), numero));
        let archivo = match OpenOptions::new().write(true).create_new(true).open(&temporal) {
            Ok(archivo) => archivo,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).with_context(|| format!("crear temporal junto a {}", ruta.display())),
        };
        let resultado = (|| -> Result<()> {
            let mut archivo = archivo;
            archivo.write_all(bytes).context("escribir el temporal")?;
            archivo.sync_all().context("vaciar el temporal")?;
            drop(archivo);
            fs::rename(&temporal, ruta).with_context(|| format!("reemplazar {}", ruta.display()))?;
            Ok(())
        })();
        if resultado.is_err() {
            let _ = fs::remove_file(&temporal);
        }
        return resultado;
    }
    bail!("no se pudo reservar un archivo temporal junto a {}", ruta.display())
}

/// Solo se retira un `index.lock` tras superar diez minutos y con el candado de biblioteca tomado.
fn limpiar_index_lock(raiz: &Path) -> Result<()> {
    let ruta = raiz.join(".git/index.lock");
    let metadatos = match fs::metadata(&ruta) {
        Ok(metadatos) => metadatos,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("consultar {}", ruta.display())),
    };
    let edad = metadatos
        .modified()
        .ok()
        .and_then(|modificado| SystemTime::now().duration_since(modificado).ok())
        .unwrap_or_default();
    if edad > EDAD_MAXIMA_INDEX_LOCK {
        fs::remove_file(&ruta).with_context(|| format!("eliminar el bloqueo obsoleto {}", ruta.display()))?;
        tracing::warn!(ruta = %ruta.display(), antiguedad_seg = edad.as_secs(), "Se eliminó un index.lock obsoleto de la biblioteca");
        return Ok(());
    }
    bail!(
        "El archivo {} tiene menos de 10 minutos; no se eliminó porque Git podría seguir activo.",
        ruta.display()
    )
}

fn opcional<T>(resultado: std::io::Result<T>) -> std::io::Result<Option<T>> {
    match resultado {
        Ok(valor) => Ok(Some(valor)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn filtrar_valores(valor: &mut Value, filtro: &Filtro, limite: Option<usize>, eliminados: &mut u32) {
    match valor {
        Value::String(texto) => {
            let filtrado = filtro.filtrar(texto);
            *eliminados = eliminados.saturating_add(filtrado.eliminados.len().try_into().unwrap_or(u32::MAX));
            *texto = match limite {
                Some(max) => recortar(&filtrado.texto, max),
                None => filtrado.texto,
            };
        }
        Value::Array(lista) => {
            for hijo in lista {
                filtrar_valores(hijo, filtro, limite, eliminados);
            }
        }
        Value::Table(tabla) => {
            for (_, hijo) in tabla.iter_mut() {
                filtrar_valores(hijo, filtro, limite, eliminados);
            }
        }
        _ => {}
    }
}

fn nombre_git(nombre: &str) -> String {
    nombre.replace(['<', '>', '\r', '\n'], " ")
}

fn git(raiz: &Path) -> Command {
    let mut cmd = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Los commits de la biblioteca también se ejecutan en segundo plano.
        cmd.creation_flags(0x0800_0000);
    }
    cmd.arg("-C").arg(raiz).args([
        "-c", "user.name=Alejandría",
        "-c", "user.email=alejandria@local",
        "-c", "commit.gpgsign=false",
        "-c", "core.autocrlf=false",
        "-c", "core.hooksPath=",
        "-c", "core.excludesFile=",
        "-c", "gc.auto=0",
    ]);
    for variable in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY"] {
        cmd.env_remove(variable);
    }
    cmd
}

fn ejecutar(comando: &mut Command) -> Result<Vec<u8>> {
    let salida = comando.output().context("ejecutar git en la biblioteca")?;
    if !salida.status.success() {
        bail!("git falló ({}): {}", salida.status, String::from_utf8_lossy(&salida.stderr).trim());
    }
    Ok(salida.stdout)
}

#[cfg(test)]
mod pruebas_atomicas {
    use super::*;

    #[test]
    fn escribir_atomico_reemplaza_el_archivo_y_limpia_temporales() {
        let dir = tempfile::tempdir().unwrap();
        let ruta = dir.path().join("FICHA.md");
        fs::write(&ruta, "contenido anterior").unwrap();

        escribir_atomico(&ruta, b"contenido nuevo").unwrap();

        assert_eq!(fs::read(&ruta).unwrap(), b"contenido nuevo");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn biblioteca_se_recupera_de_un_mutex_envenenado() {
        let dir = tempfile::tempdir().unwrap();
        let biblioteca = Biblioteca::abrir(dir.path(), Arc::new(Filtro::nuevo())).unwrap();
        let mutex = Arc::clone(&biblioteca.escritura);
        let _ = std::thread::spawn(move || {
            let _guardia = mutex.lock().unwrap();
            panic!("envenenar mutex de prueba");
        })
        .join();

        assert!(biblioteca.bloquear().is_ok());
    }
}
