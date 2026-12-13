use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use crate::config::{Config, Idioma};
use crate::git;
use crate::proyectos::cargar_proyectos;

const CANDIDATOS_DOCUMENTOS_FICHA: &[&str] = &["README.md", "CLAUDE.md", "AGENTS.md", "GEMINI.md"];

#[derive(Clone, Debug)]
pub struct OpcionesProyectoInit {
    pub ruta: PathBuf,
    pub nombre: Option<String>,
    pub slug: Option<String>,
    pub componentes: Vec<String>,
    pub rama_principal: Option<String>,
}

#[derive(Clone, Debug)]
pub struct OpcionesInit {
    pub raiz: PathBuf,
    pub hogar: Option<PathBuf>,
    pub idioma: Idioma,
    pub direccion: String,
    pub datos: String,
    pub forzar: bool,
    pub proyecto: Option<OpcionesProyectoInit>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FuentesDetectadas {
    pub claude_code: bool,
    pub codex: bool,
    pub opencode: bool,
    pub antigravity: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultadoProyectoInit {
    pub slug: String,
    pub nombre: String,
    pub ruta_archivo: PathBuf,
    pub tipo: String,
    pub rama_principal: Option<String>,
    pub documentos_ficha: Vec<String>,
    pub sobrescrito: bool,
}

#[derive(Clone, Debug)]
pub struct ResultadoInit {
    pub ruta_config: PathBuf,
    pub config_creada: bool,
    pub config_sobrescrita: bool,
    pub fuentes: FuentesDetectadas,
    pub proyecto: Option<ResultadoProyectoInit>,
}

/// Convierte un texto libre en un slug válido en minúsculas separado por guiones.
pub fn slugificar(texto: &str) -> String {
    let mut salida = String::new();
    let mut guion_pendiente = false;
    for ch in texto.chars() {
        let ch = match ch {
            'á' | 'à' | 'ä' | 'â' | 'Á' | 'À' | 'Ä' | 'Â' => 'a',
            'é' | 'è' | 'ë' | 'ê' | 'É' | 'È' | 'Ë' | 'Ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' | 'Í' | 'Ì' | 'Ï' | 'Î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' | 'Ó' | 'Ò' | 'Ö' | 'Ô' => 'o',
            'ú' | 'ù' | 'ü' | 'û' | 'Ú' | 'Ù' | 'Ü' | 'Û' => 'u',
            'ñ' | 'Ñ' => 'n',
            c if c.is_ascii_alphanumeric() => c.to_ascii_lowercase(),
            '_' => '_',
            _ => {
                if !salida.is_empty() {
                    guion_pendiente = true;
                }
                continue;
            }
        };
        if guion_pendiente && !salida.ends_with('-') && !salida.ends_with('_') {
            salida.push('-');
        }
        guion_pendiente = false;
        salida.push(ch);
    }
    let limpio = salida.trim_matches(|c| c == '-' || c == '_').to_owned();
    if limpio.is_empty() {
        "proyecto".to_owned()
    } else {
        limpio
    }
}

/// Genera `alejandria.toml` y opcionalmente un `proyecto.toml`, detectando fuentes locales y
/// validando el resultado con los cargadores reales.
pub fn inicializar(opts: &OpcionesInit) -> Result<ResultadoInit> {
    ensure!(
        !opts.direccion.trim().is_empty(),
        "la dirección del servidor no puede estar vacía"
    );
    ensure!(
        !opts.datos.trim().is_empty(),
        "la carpeta de datos no puede estar vacía"
    );

    let ruta_config = opts.raiz.join("alejandria.toml");
    let config_existia = ruta_config.exists();
    let fuentes = detectar_fuentes(opts.hogar.as_deref());

    let (config, config_creada, config_sobrescrita) = if !config_existia || opts.forzar {
        let contenido = construir_config_toml(opts, &fuentes);
        fs::write(&ruta_config, contenido)
            .with_context(|| format!("escribir {}", ruta_config.display()))?;
        let cargada = Config::cargar(&ruta_config)
            .with_context(|| format!("validar la configuración generada en {}", ruta_config.display()))?;
        (cargada, !config_existia, config_existia && opts.forzar)
    } else if opts.proyecto.is_some() {
        let cargada = Config::cargar(&ruta_config)
            .with_context(|| format!("leer la configuración existente en {}", ruta_config.display()))?;
        (cargada, false, false)
    } else {
        bail!(
            "alejandria.toml ya existe en {} (usa --forzar/--force para sobrescribir o --proyecto/--project <ruta> para registrar un proyecto)",
            ruta_config.display()
        );
    };

    let hogar_ruta = opts.hogar.as_deref().unwrap_or_else(|| Path::new(""));
    let datos = config.resolver(&opts.raiz, hogar_ruta, &config.rutas.datos);
    let biblioteca = datos.join("biblioteca");
    fs::create_dir_all(&biblioteca)
        .with_context(|| format!("crear la carpeta de biblioteca {}", biblioteca.display()))?;

    let proyecto = match opts.proyecto.as_ref() {
        Some(proyecto_opts) => Some(inicializar_proyecto(
            &opts.raiz,
            &biblioteca,
            proyecto_opts,
            opts.forzar,
        )?),
        None => None,
    };

    Ok(ResultadoInit {
        ruta_config,
        config_creada,
        config_sobrescrita,
        fuentes,
        proyecto,
    })
}

fn detectar_fuentes(hogar: Option<&Path>) -> FuentesDetectadas {
    let Some(hogar) = hogar else {
        return FuentesDetectadas {
            claude_code: false,
            codex: false,
            opencode: false,
            antigravity: false,
        };
    };
    FuentesDetectadas {
        claude_code: hogar.join(".claude").join("projects").is_dir(),
        codex: hogar.join(".codex").join("sessions").is_dir(),
        opencode: hogar
            .join(".local")
            .join("share")
            .join("opencode")
            .join("opencode.db")
            .is_file(),
        antigravity: hogar.join(".gemini").join("antigravity").is_dir(),
    }
}

fn inicializar_proyecto(
    raiz: &Path,
    biblioteca: &Path,
    opts: &OpcionesProyectoInit,
    forzar: bool,
) -> Result<ResultadoProyectoInit> {
    let resuelta = if opts.ruta.is_absolute() {
        opts.ruta.clone()
    } else {
        raiz.join(&opts.ruta)
    };
    ensure!(
        resuelta.is_dir(),
        "la carpeta del proyecto no existe o no es un directorio: {}",
        resuelta.display()
    );
    let canon = fs::canonicalize(&resuelta)
        .with_context(|| format!("resolver la ruta del proyecto {}", resuelta.display()))?;
    let ruta_limpia = ruta_para_toml(&canon);

    let nombre_carpeta = canon
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Proyecto");
    let nombre = opts
        .nombre
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(nombre_carpeta)
        .to_owned();

    let slug = match opts.slug.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicito) => {
            ensure!(
                es_slug_valido(explicito),
                "el slug '{explicito}' solo puede usar letras minúsculas, dígitos, '-' y '_'"
            );
            explicito.to_owned()
        }
        None => slugificar(&nombre),
    };

    let carpeta_proyecto = biblioteca.join(&slug);
    let ruta_archivo = carpeta_proyecto.join("proyecto.toml");
    let existia = ruta_archivo.exists();
    if existia && !forzar {
        bail!(
            "el proyecto '{slug}' ya existe en {} (usa --forzar/--force para sobrescribir)",
            ruta_archivo.display()
        );
    }

    let es_git = canon.join(".git").exists() || git::raiz(&canon).is_ok();
    let tipo = if es_git { "git" } else { "carpeta" }.to_owned();
    let rama_principal = opts
        .rama_principal
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| es_git.then(|| rama_git(&canon)));

    let documentos_ficha: Vec<String> = CANDIDATOS_DOCUMENTOS_FICHA
        .iter()
        .filter(|archivo| canon.join(archivo).is_file())
        .map(|archivo| (*archivo).to_owned())
        .collect();

    let componentes: Vec<String> = opts
        .componentes
        .iter()
        .map(|c| c.trim())
        .filter(|c| !c.is_empty())
        .map(str::to_owned)
        .collect();

    let mut contenido = String::new();
    let _ = writeln!(contenido, "nombre = {}", toml_cadena(&nombre));
    let _ = writeln!(contenido, "slug = {}", toml_cadena(&slug));
    if !documentos_ficha.is_empty() {
        let lista = lista_toml(&documentos_ficha);
        let _ = writeln!(contenido, "documentos_ficha = [{lista}]");
    }
    if !componentes.is_empty() {
        let lista = lista_toml(&componentes);
        let _ = writeln!(contenido, "componentes = [{lista}]");
    }
    let _ = writeln!(contenido);
    let _ = writeln!(contenido, "[[ubicaciones]]");
    let _ = writeln!(contenido, "ruta = {}", toml_cadena(&ruta_limpia));
    let _ = writeln!(contenido, "tipo = {}", toml_cadena(&tipo));
    if let Some(rama) = rama_principal.as_deref() {
        let _ = writeln!(contenido, "rama_principal = {}", toml_cadena(rama));
    }

    fs::create_dir_all(&carpeta_proyecto)
        .with_context(|| format!("crear carpeta del proyecto {}", carpeta_proyecto.display()))?;
    fs::write(&ruta_archivo, contenido)
        .with_context(|| format!("escribir {}", ruta_archivo.display()))?;

    let cargados = cargar_proyectos(biblioteca)
        .with_context(|| format!("validar proyecto '{slug}' tras escribir proyecto.toml"))?;
    ensure!(
        cargados.iter().any(|p| p.slug == slug),
        "el proyecto '{slug}' no pasó la validación al recargar {}",
        ruta_archivo.display()
    );

    Ok(ResultadoProyectoInit {
        slug,
        nombre,
        ruta_archivo,
        tipo,
        rama_principal,
        documentos_ficha,
        sobrescrito: existia && forzar,
    })
}

fn construir_config_toml(opts: &OpcionesInit, fuentes: &FuentesDetectadas) -> String {
    let opencode_linea = if fuentes.opencode {
        "opencode = \"~/.local/share/opencode/opencode.db\""
    } else {
        "# opencode = \"~/.local/share/opencode/opencode.db\""
    };
    let antigravity_linea = if fuentes.antigravity {
        "antigravity = \"~/.gemini/antigravity\""
    } else {
        "# antigravity = \"~/.gemini/antigravity\""
    };

    format!(
        r#"# Alejandría configuration.
# Generated by `alejandria init`. Relative paths resolve against this file's folder and `~/` means home.

# Default language for generated scribe docs (`en` or `es`) and initial web UI.
idioma = {idioma}

[servidor]
# The server only listens on loopback. Agents connect to http://{direccion}/mcp.
direccion = {direccion_toml}

[rutas]
# Where the library (Markdown + git), the SQLite index, the scribe's work folder and the logs live.
datos = {datos_toml}

[vigilante]
# How often the watcher copies agent conversations and re-reads project documents.
intervalo_conversaciones_seg = 60
intervalo_documentos_min = 360
# The watcher reads Codex sessions modified in the last N days (any date folder, including
# resumed and archived ones). `alejandria importar` ignores this limit.
dias_codex = 3

[fuentes]
# Conversation transcripts that the watcher copies (read-only).
claude_code = "~/.claude/projects"
codex = "~/.codex/sessions"
{opencode_linea}
{antigravity_linea}

[exclusiones]
# Files that are never read, copied or indexed. Add your own secret folders here.
patrones = [
    "**/.env*",
    "**/.dev.vars",
    "**/*.key",
    "**/*.pem",
    "**/*.pfx",
    "**/*.snk",
    "**/*private*key*",
    "**/runtime/**",
    "**/.git/**",
    "**/node_modules/**",
    "**/.venv*/**",
    "**/site-packages/**",
    "**/target/**",
    "**/bin/**",
    "**/obj/**",
    "~/.local/share/opencode/auth.json",
    "~/.local/share/opencode/mcp-auth.json",
    "~/.codex/auth.json",
    "~/.claude/.credentials.json",
]
# Commands that count as test runs when the watcher reads a conversation. A pattern that starts
# with `^` must match at the command position.
patrones_pruebas = ["cargo test", "unittest", "npm test", "dotnet test", "Invoke-Pester", "go test", "bun test", 'node\s+--test', 'npm\s+run\s+test', 'npm\s+--prefix(?:\s+\S+)?\s+test', 'pnpm\s+test', '^(?:(?:npx|pnpm(?:\s+(?:exec|dlx))?|yarn|bunx|(?:uv|poetry)\s+run|(?:python3?(?:\.exe)?|py(?:\s+-3(?:\.\d+)?)?)\s+-m)\s+)?(?:vitest|jest|pytest)(?:\s|$)']

# The scribe: turns each session record into a cited change entry.
# Switch models or add OpenAI / Anthropic / Gemini / Ollama profiles at `/escriba` or via `alejandria modelo`.
[escriba]
programa = "claude"
argumentos = ["-p", "--model", "haiku", "--output-format", "json", "--no-session-persistence", "--strict-mcp-config", "--tools", ""]
formato = "claude_json"
carpeta_trabajo = "datos/escriba/trabajo"
limite_seg = 300
tope_tokens_diario = 2000000
trabajos_simultaneos = 1
"#,
        idioma = toml_cadena(opts.idioma.codigo()),
        direccion = opts.direccion.trim(),
        direccion_toml = toml_cadena(opts.direccion.trim()),
        datos_toml = toml_cadena(&opts.datos.replace('\\', "/")),
        opencode_linea = opencode_linea,
        antigravity_linea = antigravity_linea,
    )
}

fn rama_git(canon: &Path) -> String {
    if let Ok(estado) = git::estado(canon) {
        let rama = estado.rama.trim();
        if !rama.is_empty() && rama != "HEAD" {
            return rama.to_owned();
        }
    }
    if let Ok(head) = fs::read_to_string(canon.join(".git").join("HEAD"))
        && let Some(nombre) = head.trim().strip_prefix("ref: refs/heads/")
        && !nombre.is_empty()
    {
        return nombre.to_owned();
    }
    "main".to_owned()
}

fn es_slug_valido(slug: &str) -> bool {
    !slug.is_empty()
        && slug
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        && !slug.starts_with('-')
        && !slug.ends_with('-')
}

fn ruta_para_toml(ruta: &Path) -> String {
    let texto = ruta.to_string_lossy();
    let sin_prefijo = texto
        .strip_prefix(r"\\?\UNC\")
        .map(|resto| format!("//{resto}"))
        .or_else(|| texto.strip_prefix(r"\\?\").map(str::to_owned))
        .unwrap_or_else(|| texto.into_owned());
    sin_prefijo.replace('\\', "/")
}

fn toml_cadena(valor: &str) -> String {
    let mut salida = String::with_capacity(valor.len() + 2);
    salida.push('"');
    for ch in valor.chars() {
        match ch {
            '\\' => salida.push_str(r"\\"),
            '"' => salida.push_str(r#"\""#),
            '\n' => salida.push_str(r"\n"),
            '\r' => salida.push_str(r"\r"),
            '\t' => salida.push_str(r"\t"),
            c => salida.push(c),
        }
    }
    salida.push('"');
    salida
}

fn lista_toml(elementos: &[String]) -> String {
    elementos
        .iter()
        .map(|elemento| toml_cadena(elemento))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn slugificar_normaliza_tildes_espacios_y_simbolos() {
        assert_eq!(slugificar("Mi App Web 2026!"), "mi-app-web-2026");
        assert_eq!(slugificar("Árbol_de_Búsqueda"), "arbol_de_busqueda");
        assert_eq!(slugificar("   ---   "), "proyecto");
    }

    #[test]
    fn inicializar_crea_config_valida_y_detecta_fuentes() {
        let temp = tempfile::tempdir().unwrap();
        let raiz = temp.path().join("workspace");
        let hogar = temp.path().join("hogar");
        fs::create_dir_all(&raiz).unwrap();
        fs::create_dir_all(hogar.join(".claude/projects")).unwrap();
        fs::create_dir_all(hogar.join(".gemini/antigravity")).unwrap();
        fs::create_dir_all(hogar.join(".local/share/opencode")).unwrap();
        fs::write(hogar.join(".local/share/opencode/opencode.db"), b"").unwrap();

        let resultado = inicializar(&OpcionesInit {
            raiz: raiz.clone(),
            hogar: Some(hogar),
            idioma: Idioma::Es,
            direccion: "127.0.0.1:8090".to_owned(),
            datos: "datos".to_owned(),
            forzar: false,
            proyecto: None,
        })
        .unwrap();

        assert!(resultado.config_creada);
        assert!(!resultado.config_sobrescrita);
        assert!(resultado.fuentes.claude_code);
        assert!(!resultado.fuentes.codex);
        assert!(resultado.fuentes.opencode);
        assert!(resultado.fuentes.antigravity);

        let config = Config::cargar(&resultado.ruta_config).unwrap();
        assert_eq!(config.idioma, Idioma::Es);
        assert_eq!(config.servidor.direccion, "127.0.0.1:8090");
        assert!(config.fuentes.opencode.is_some());
        assert!(config.fuentes.antigravity.is_some());
        assert!(raiz.join("datos/biblioteca").is_dir());
    }

    #[test]
    fn inicializar_no_sobrescribe_sin_forzar_pero_permite_agregar_proyecto() {
        let temp = tempfile::tempdir().unwrap();
        let raiz = temp.path().join("workspace");
        let repo = temp.path().join("Repos").join("Atlas Core");
        fs::create_dir_all(&raiz).unwrap();
        fs::create_dir_all(&repo).unwrap();
        fs::write(repo.join("README.md"), "# Atlas\n").unwrap();
        fs::write(repo.join("AGENTS.md"), "# Agents\n").unwrap();

        let salida_git = Command::new("git")
            .arg("init")
            .arg("-b")
            .arg("trunk")
            .current_dir(&repo)
            .output();
        let es_git = salida_git.as_ref().is_ok_and(|o| o.status.success());

        inicializar(&OpcionesInit {
            raiz: raiz.clone(),
            hogar: None,
            idioma: Idioma::En,
            direccion: "127.0.0.1:8090".to_owned(),
            datos: "datos".to_owned(),
            forzar: false,
            proyecto: None,
        })
        .unwrap();

        let sin_proyecto = inicializar(&OpcionesInit {
            raiz: raiz.clone(),
            hogar: None,
            idioma: Idioma::Es,
            direccion: "127.0.0.1:9999".to_owned(),
            datos: "otros".to_owned(),
            forzar: false,
            proyecto: None,
        });
        assert!(sin_proyecto.is_err());

        let con_proyecto = inicializar(&OpcionesInit {
            raiz: raiz.clone(),
            hogar: None,
            idioma: Idioma::Es,
            direccion: "127.0.0.1:9999".to_owned(),
            datos: "otros".to_owned(),
            forzar: false,
            proyecto: Some(OpcionesProyectoInit {
                ruta: repo.clone(),
                nombre: None,
                slug: None,
                componentes: vec!["api".to_owned(), "web".to_owned()],
                rama_principal: None,
            }),
        })
        .unwrap();

        assert!(!con_proyecto.config_creada);
        let config = Config::cargar(&raiz.join("alejandria.toml")).unwrap();
        assert_eq!(config.idioma, Idioma::En);

        let p = con_proyecto.proyecto.unwrap();
        assert_eq!(p.slug, "atlas-core");
        assert_eq!(p.documentos_ficha, vec!["README.md", "AGENTS.md"]);
        if es_git {
            assert_eq!(p.tipo, "git");
            assert_eq!(p.rama_principal.as_deref(), Some("trunk"));
        } else {
            assert_eq!(p.tipo, "carpeta");
        }

        let proyectos = cargar_proyectos(&raiz.join("datos/biblioteca")).unwrap();
        assert_eq!(proyectos.len(), 1);
        assert_eq!(proyectos[0].slug, "atlas-core");
        assert_eq!(proyectos[0].componentes, vec!["api", "web"]);
        assert_eq!(proyectos[0].documentos_ficha, vec!["README.md", "AGENTS.md"]);
    }
}
