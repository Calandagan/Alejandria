use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use anyhow::{Context, Result, bail};

use super::http::ProveedorHttp;
use super::proveedor::{Proveedor, ProveedorComando, Respuesta};
use crate::config::{Config, ConfigEscriba, ConfigPerfilEscriba, Idioma};
use crate::secretos::Filtro;

const ARCHIVO_PERFIL_ACTIVO: &str = "perfil_activo.txt";
const ARCHIVO_IDIOMA_ESCRIBA: &str = "idioma_escriba.txt";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PerfilDisponible {
    pub id: String,
    pub etiqueta: String,
    pub tipo: &'static str,
    pub detalle: String,
    pub api_key_env: Option<String>,
    pub api_key_lista: bool,
    pub activo: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultadoPruebaModelo {
    pub perfil_id: String,
    pub ok: bool,
    pub duracion_ms: u64,
    pub tokens_entrada: u64,
    pub tokens_salida: u64,
    pub detalle: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumenSelector {
    pub configurado: bool,
    pub perfil_activo: Option<String>,
    pub perfiles: Vec<PerfilDisponible>,
    pub tope_tokens_diario: u64,
    pub trabajos_simultaneos: usize,
    pub idioma_escriba: Idioma,
    pub ultima_prueba: Option<ResultadoPruebaModelo>,
}

struct EntradaPerfil {
    id: String,
    etiqueta: String,
    tipo: &'static str,
    detalle: String,
    api_key_env: Option<String>,
    proveedor: Arc<dyn Proveedor>,
}

pub struct SelectorProveedor {
    perfiles: Vec<EntradaPerfil>,
    activo: RwLock<String>,
    archivo_estado: Option<PathBuf>,
    idioma_escriba: RwLock<Idioma>,
    archivo_idioma: Option<PathBuf>,
    tope_tokens_diario: u64,
    trabajos_simultaneos: usize,
    ultima_prueba: RwLock<Option<ResultadoPruebaModelo>>,
}

impl SelectorProveedor {
    pub fn sin_configurar() -> Self {
        Self {
            perfiles: Vec::new(),
            activo: RwLock::new(String::new()),
            archivo_estado: None,
            idioma_escriba: RwLock::new(Idioma::Es),
            archivo_idioma: None,
            tope_tokens_diario: 0,
            trabajos_simultaneos: 0,
            ultima_prueba: RwLock::new(None),
        }
    }

    pub fn desde_config(config: &Config, raiz: &Path, hogar: &Path) -> Result<Self> {
        let Some(escriba) = &config.escriba else {
            return Ok(Self::sin_configurar());
        };
        let (activo_config, mapa) = escriba.perfiles_efectivos()?;
        let mut entradas = Vec::with_capacity(mapa.len());
        for (id, perfil) in &mapa {
            entradas.push(entrada_desde_config(id, perfil, escriba, config, raiz));
        }

        let datos = config.resolver(raiz, hogar, &config.rutas.datos);
        let carpeta_escriba = datos.join("escriba");
        let archivo_estado = carpeta_escriba.join(ARCHIVO_PERFIL_ACTIVO);
        let activo = leer_archivo_recortado(&archivo_estado)
            .filter(|guardado| entradas.iter().any(|p| p.id == *guardado))
            .unwrap_or(activo_config);

        let archivo_idioma = carpeta_escriba.join(ARCHIVO_IDIOMA_ESCRIBA);
        let idioma_inicial = leer_archivo_recortado(&archivo_idioma)
            .and_then(|codigo| Idioma::desde_codigo(&codigo))
            .unwrap_or(config.idioma);

        Ok(Self {
            perfiles: entradas,
            activo: RwLock::new(activo),
            archivo_estado: Some(archivo_estado),
            idioma_escriba: RwLock::new(idioma_inicial),
            archivo_idioma: Some(archivo_idioma),
            tope_tokens_diario: escriba.tope_tokens_diario,
            trabajos_simultaneos: escriba.trabajos_simultaneos,
            ultima_prueba: RwLock::new(None),
        })
    }

    pub fn esta_configurado(&self) -> bool {
        !self.perfiles.is_empty()
    }

    pub fn perfil_activo(&self) -> Option<String> {
        if self.perfiles.is_empty() {
            return None;
        }
        let guard = self
            .activo
            .read()
            .unwrap_or_else(|envenenado| envenenado.into_inner());
        Some(guard.clone())
    }

    pub fn resumen(&self) -> ResumenSelector {
        let activo_actual = self.perfil_activo();
        let perfiles = self
            .perfiles
            .iter()
            .map(|entrada| PerfilDisponible {
                id: entrada.id.clone(),
                etiqueta: entrada.etiqueta.clone(),
                tipo: entrada.tipo,
                detalle: entrada.detalle.clone(),
                api_key_env: entrada.api_key_env.clone(),
                api_key_lista: variable_lista(entrada.api_key_env.as_deref()),
                activo: activo_actual.as_deref() == Some(entrada.id.as_str()),
            })
            .collect();
        let ultima_prueba = self
            .ultima_prueba
            .read()
            .unwrap_or_else(|envenenado| envenenado.into_inner())
            .clone();
        ResumenSelector {
            configurado: self.esta_configurado(),
            perfil_activo: activo_actual,
            perfiles,
            tope_tokens_diario: self.tope_tokens_diario,
            trabajos_simultaneos: self.trabajos_simultaneos,
            idioma_escriba: self.idioma_escriba(),
            ultima_prueba,
        }
    }

    pub fn idioma_escriba(&self) -> Idioma {
        *self
            .idioma_escriba
            .read()
            .unwrap_or_else(|envenenado| envenenado.into_inner())
    }

    pub fn cambiar_idioma_escriba(&self, idioma: Idioma) -> Result<()> {
        if let Some(ruta) = &self.archivo_idioma {
            escribir_atomico(ruta, ARCHIVO_IDIOMA_ESCRIBA, idioma.codigo())?;
        }
        let mut guard = self
            .idioma_escriba
            .write()
            .unwrap_or_else(|envenenado| envenenado.into_inner());
        *guard = idioma;
        tracing::info!(idioma = idioma.codigo(), "Idioma de salida del escriba actualizado");
        Ok(())
    }

    pub fn seleccionar(&self, id: &str) -> Result<()> {
        if self.perfiles.is_empty() {
            bail!("El escriba no está configurado.");
        }
        if !self.perfiles.iter().any(|entrada| entrada.id == id) {
            bail!("No existe ningún perfil de escriba llamado `{id}`.");
        }
        if let Some(ruta) = &self.archivo_estado {
            escribir_atomico(ruta, ARCHIVO_PERFIL_ACTIVO, id)?;
        }
        let mut guard = self
            .activo
            .write()
            .unwrap_or_else(|envenenado| envenenado.into_inner());
        *guard = id.to_owned();
        tracing::info!(perfil = id, "Perfil activo del escriba actualizado");
        Ok(())
    }

    pub fn probar_perfil(&self, id: &str) -> Result<ResultadoPruebaModelo> {
        let Some(entrada) = self.perfiles.iter().find(|entrada| entrada.id == id) else {
            bail!("No existe ningún perfil de escriba llamado `{id}`.");
        };
        let proveedor = Arc::clone(&entrada.proveedor);
        let inicio = Instant::now();
        let outcome = proveedor.completar("Reply with OK.");
        let duracion_ms = u64::try_from(inicio.elapsed().as_millis()).unwrap_or(u64::MAX);
        let resultado = match outcome {
            Ok(resp) => {
                let detalle = recorte_filtrado(&resp.texto, 240);
                ResultadoPruebaModelo {
                    perfil_id: id.to_owned(),
                    ok: true,
                    duracion_ms,
                    tokens_entrada: resp.uso.tokens_entrada,
                    tokens_salida: resp.uso.tokens_salida,
                    detalle: if detalle.is_empty() {
                        "OK".to_owned()
                    } else {
                        detalle
                    },
                }
            }
            Err(error) => ResultadoPruebaModelo {
                perfil_id: id.to_owned(),
                ok: false,
                duracion_ms,
                tokens_entrada: 0,
                tokens_salida: 0,
                detalle: recorte_filtrado(&format!("{error:#}"), 240),
            },
        };
        let mut guard = self
            .ultima_prueba
            .write()
            .unwrap_or_else(|envenenado| envenenado.into_inner());
        *guard = Some(resultado.clone());
        Ok(resultado)
    }

    pub fn ultima_prueba(&self) -> Option<ResultadoPruebaModelo> {
        self.ultima_prueba
            .read()
            .unwrap_or_else(|envenenado| envenenado.into_inner())
            .clone()
    }

    fn proveedor_activo(&self) -> Option<Arc<dyn Proveedor>> {
        let id_activo = self.perfil_activo()?;
        self.perfiles
            .iter()
            .find(|entrada| entrada.id == id_activo)
            .or_else(|| self.perfiles.first())
            .map(|entrada| Arc::clone(&entrada.proveedor))
    }
}

impl Proveedor for SelectorProveedor {
    fn nombre(&self) -> String {
        match self.proveedor_activo() {
            Some(proveedor) => proveedor.nombre(),
            None => "sin configurar".into(),
        }
    }

    fn completar(&self, instrucciones: &str) -> Result<Respuesta> {
        let Some(proveedor) = self.proveedor_activo() else {
            bail!("El escriba no está configurado");
        };
        proveedor.completar(instrucciones)
    }

    fn borrar_llamadas_huerfanas(&self) -> Result<usize> {
        let mut total = 0;
        for entrada in &self.perfiles {
            total += entrada.proveedor.borrar_llamadas_huerfanas()?;
        }
        Ok(total)
    }

    fn idioma_override(&self) -> Option<Idioma> {
        Some(self.idioma_escriba())
    }
}

fn entrada_desde_config(
    id: &str,
    perfil: &ConfigPerfilEscriba,
    escriba: &ConfigEscriba,
    config: &Config,
    raiz: &Path,
) -> EntradaPerfil {
    match perfil {
        ConfigPerfilEscriba::Comando {
            etiqueta,
            programa,
            argumentos,
            formato,
            entorno,
            carpeta_trabajo,
            limite_seg,
        } => {
            let carpeta = carpeta_trabajo
                .as_deref()
                .unwrap_or(&escriba.carpeta_trabajo);
            let proveedor = ProveedorComando::desde_campos(
                programa,
                argumentos,
                entorno,
                carpeta,
                *formato,
                limite_seg.unwrap_or(escriba.limite_seg),
                config,
                raiz,
            );
            let detalle = if argumentos.is_empty() {
                programa.clone()
            } else {
                format!("{programa} {}", argumentos.join(" "))
            };
            EntradaPerfil {
                id: id.to_owned(),
                etiqueta: etiqueta.clone().unwrap_or_else(|| id.to_owned()),
                tipo: "comando",
                detalle,
                api_key_env: None,
                proveedor: Arc::new(proveedor),
            }
        }
        ConfigPerfilEscriba::Openai {
            etiqueta,
            modelo,
            url_base,
            api_key_env,
            limite_seg,
            max_tokens,
            precio_entrada_1m,
            precio_salida_1m,
        } => {
            let proveedor = ProveedorHttp::desde_openai(
                modelo.clone(),
                url_base.clone(),
                api_key_env.clone(),
                limite_seg.unwrap_or(escriba.limite_seg),
                *max_tokens,
            )
            .con_precios(*precio_entrada_1m, *precio_salida_1m);
            EntradaPerfil {
                id: id.to_owned(),
                etiqueta: etiqueta.clone().unwrap_or_else(|| modelo.clone()),
                tipo: "openai",
                detalle: format!("{modelo} · {}", proveedor.url_base),
                api_key_env: proveedor.api_key_env.clone(),
                proveedor: Arc::new(proveedor),
            }
        }
        ConfigPerfilEscriba::Anthropic {
            etiqueta,
            modelo,
            url_base,
            api_key_env,
            limite_seg,
            max_tokens,
            precio_entrada_1m,
            precio_salida_1m,
        } => {
            let proveedor = ProveedorHttp::desde_anthropic(
                modelo.clone(),
                url_base.clone(),
                api_key_env.clone(),
                limite_seg.unwrap_or(escriba.limite_seg),
                *max_tokens,
            )
            .con_precios(*precio_entrada_1m, *precio_salida_1m);
            EntradaPerfil {
                id: id.to_owned(),
                etiqueta: etiqueta.clone().unwrap_or_else(|| modelo.clone()),
                tipo: "anthropic",
                detalle: format!("{modelo} · {}", proveedor.url_base),
                api_key_env: proveedor.api_key_env.clone(),
                proveedor: Arc::new(proveedor),
            }
        }
        ConfigPerfilEscriba::Gemini {
            etiqueta,
            modelo,
            url_base,
            api_key_env,
            limite_seg,
            max_tokens,
            precio_entrada_1m,
            precio_salida_1m,
        } => {
            let proveedor = ProveedorHttp::desde_gemini(
                modelo.clone(),
                url_base.clone(),
                api_key_env.clone(),
                limite_seg.unwrap_or(escriba.limite_seg),
                *max_tokens,
            )
            .con_precios(*precio_entrada_1m, *precio_salida_1m);
            EntradaPerfil {
                id: id.to_owned(),
                etiqueta: etiqueta.clone().unwrap_or_else(|| modelo.clone()),
                tipo: "gemini",
                detalle: format!("{modelo} · {}", proveedor.url_base),
                api_key_env: proveedor.api_key_env.clone(),
                proveedor: Arc::new(proveedor),
            }
        }
    }
}

fn recorte_filtrado(texto: &str, tope: usize) -> String {
    let filtrada = Filtro::nuevo().filtrar(texto).texto;
    let limpia = filtrada.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut recorte: String = limpia.chars().take(tope).collect();
    if limpia.chars().count() > tope {
        recorte.push('…');
    }
    recorte
}

fn variable_lista(nombre: Option<&str>) -> bool {
    match nombre {
        None => true,
        Some(var) => env::var(var).is_ok_and(|valor| !valor.trim().is_empty()),
    }
}

fn leer_archivo_recortado(ruta: &Path) -> Option<String> {
    fs::read_to_string(ruta)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn escribir_atomico(ruta: &Path, prefijo: &str, contenido: &str) -> Result<()> {
    if let Some(padre) = ruta.parent() {
        fs::create_dir_all(padre)
            .with_context(|| format!("crear carpeta del selector de escriba {}", padre.display()))?;
    }
    let nombre = format!(
        ".{prefijo}.{}.{}.tmp",
        std::process::id(),
        fastrand::u64(..)
    );
    let temporal = ruta.with_file_name(nombre);
    fs::write(&temporal, contenido)
        .with_context(|| format!("escribir archivo temporal {}", temporal.display()))?;
    if let Err(error) = fs::rename(&temporal, ruta) {
        let _ = fs::remove_file(&temporal);
        return Err(error).with_context(|| format!("guardar estado en {}", ruta.display()));
    }
    Ok(())
}
