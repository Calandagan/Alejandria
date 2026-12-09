use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Local, SecondsFormat, Utc};

use crate::biblioteca::Biblioteca;
use crate::conversaciones::{self, mensajes_de_copia};
use crate::git;
use crate::indice::{Consulta, DocIndexado, Indice, RegistroArchivo, TipoDoc, TipoTrabajo};
use crate::modelo::{
    Acta, Agente, Cambio, Decision, EstadoDecision, EstadoIdea, EstadoIntegracion, FuenteArchivo,
    Idea, Origen, PaginaComponente, Ubicacion, id_cambio_de_acta,
};
use crate::proyectos::{self, ProyectoConfig, UbicacionConfig, cargar_proyectos};
use crate::secretos::{Exclusiones, Filtro};

/// Tope total de `donde_quedamos`: unos 1500 tokens.
const TOPE_DONDE_QUEDAMOS: usize = 6000;
/// Topes por elemento de `donde_quedamos`. Sin ellos, una sola acta larga se come el espacio
/// y el recorte final se llevaría las secciones "Pendiente" y "Avisos", que son la señal.
const TOPE_LINEA_CAMBIO: usize = 450;
const TOPE_LINEA_WEB: usize = 350;
const TOPE_MOTIVO_EN_LINEA: usize = 120;
const TOPE_LINEA_SENAL: usize = 200;
/// Lo que ocupa el texto del resumen de pruebas, antes de añadir la etiqueta.
const TOPE_PRUEBAS_EN_LINEA: usize = 120;
const MAX_REGISTROS: usize = 8;
const MAX_CAMBIOS_MCP: usize = 6;
const MAX_AVISOS: usize = 5;
/// Ideas `a_medias` que muestra `donde_quedamos`: las de `actualizada` más reciente.
const MAX_IDEAS_A_MEDIAS: usize = 3;
/// Largo de la lista de nombres de la línea `Componentes:`; los que no caben se resumen con «…».
const TOPE_COMPONENTES_EN_LINEA: usize = 400;
/// Marca de las entradas que la reconstrucción armó después, sin que nadie las registrara.
const MARCA_RECONSTRUIDO: &str = " (reconstruido)";
/// Respuestas breves: un agente no puede pedir cien mil resultados.
const LIMITE_MAXIMO_BUSCAR: usize = 50;
const TOPE_RESUMEN: usize = 800;
const TOPE_LEER: usize = 40_000;
const TOPE_TITULO_HISTORIAL: usize = 120;
const TOPE_TITULO_ACTA: usize = 120;
const MARCA_RECORTE: &str = "[recortado]";
const MARCA_RECORTE_CONVERSACION: &str =
    r#"[recortado: usa leer("<id>#m<n>") para leer mensajes concretos]"#;
const SIN_FICHA: &str = "(sin ficha todavía)";
/// Prefijos de los ids que `leer` reconoce. Lo que no empiece así es la ruta de un documento.
const PREFIJOS_DE_ID: [&str; 8] = ["A-", "C-", "FICHA:", "conv:", "doc:", "I-", "D-", "COMP:"];

/// Estado compartido por las herramientas MCP.
pub struct Estado {
    pub biblioteca: Biblioteca,
    pub indice: Indice,
    pub filtro: Arc<Filtro>,
    pub exclusiones: Exclusiones,
}

/// Datos que un agente entrega para registrar una sesión de trabajo.
///
/// Sin `Debug` a propósito: guarda el texto del agente antes de filtrarlo, y un `{:?}` en un
/// log lo volcaría sin pasar por el filtro de secretos.
#[derive(Clone)]
pub struct ParamsActa {
    pub proyecto: String,
    pub modelo: String,
    pub carpeta: String,
    pub que_hice: String,
    pub por_que: String,
    pub verificacion: String,
    pub pendiente: String,
    pub archivos: Option<Vec<String>>,
    pub ideas: Option<String>,
    pub sesion: Option<String>,
}

/// Lista los proyectos registrados y la primera línea de su ficha.
pub fn proyectos(estado: &Estado) -> Result<String> {
    let proyectos = proyectos_con_ficha(estado)?;
    if proyectos.is_empty() {
        return Ok("No hay proyectos registrados todavía.".into());
    }

    Ok(proyectos
        .iter()
        .map(|proyecto| {
            format!(
                "{} · {} · {}",
                proyecto.nombre, proyecto.slug, proyecto.primera_linea
            )
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

/// Proyectos registrados con la primera línea de ficha que muestra la herramienta MCP.
pub fn proyectos_con_ficha(estado: &Estado) -> Result<Vec<ProyectoConFicha>> {
    cargar_proyectos_frescos(estado)?
        .iter()
        .map(|proyecto| {
            let ficha = estado
                .biblioteca
                .leer_ficha(&proyecto.slug)
                .with_context(|| format!("No se pudo leer la ficha de {}", proyecto.slug))?;
            let primera_linea = ficha
                .as_deref()
                .and_then(|texto| texto.lines().next())
                .map(str::trim)
                .filter(|linea| !linea.is_empty())
                .unwrap_or(SIN_FICHA)
                .to_owned();
            Ok(ProyectoConFicha {
                nombre: proyecto.nombre.clone(),
                slug: proyecto.slug.clone(),
                primera_linea,
            })
        })
        .collect()
}

#[derive(Clone, Debug)]
pub struct ProyectoConFicha {
    pub nombre: String,
    pub slug: String,
    pub primera_linea: String,
}

/// Resume la ficha, los últimos cambios, pendientes, ideas y errores del escriba.
pub fn donde_quedamos(estado: &Estado, nombre_proyecto: &str) -> Result<String> {
    let proyectos = cargar_proyectos_frescos(estado)?;
    let proyecto = resolver_proyecto(&proyectos, nombre_proyecto)?;
    let mut resumen = resumen_del_proyecto(estado, proyecto)?;
    resumen.cantidad_reciente = resumen.cantidad_reciente.min(MAX_CAMBIOS_MCP);
    resumen.cambios_omitidos = resumen.entradas.len() - resumen.cantidad_reciente;
    // Solo el MCP las muestra: la web tiene su propio tablero y no paga esta lectura.
    (resumen.ideas_a_medias, resumen.ideas_a_medias_omitidas) = ideas_a_medias(estado, &proyecto.slug)?;
    resumen.componentes = estado
        .biblioteca
        .listar_componentes(&proyecto.slug)?
        .into_iter()
        .map(|(pagina, _)| pagina.componente)
        .collect();
    resumen.ajustar(&proyecto.nombre, &proyecto.slug, true);
    let texto = resumen.texto(&proyecto.nombre, &proyecto.slug, true);
    Ok(limitar_caracteres(&texto, TOPE_DONDE_QUEDAMOS))
}

/// Carga el resumen y la línea de tiempo en una sola lectura de actas y cambios.
/// El slug se compara literalmente con los proyectos registrados.
pub fn donde_quedamos_estructurado(
    estado: &Estado,
    slug: &str,
) -> Result<Option<ResumenProyecto>> {
    let Some(proyecto) = proyecto_registrado(estado, slug)? else {
        return Ok(None);
    };
    let mut resumen = resumen_del_proyecto(estado, &proyecto)?;
    resumen.ajustar(&proyecto.nombre, slug, false);
    Ok(Some(resumen))
}

/// Localiza un proyecto registrado sin abrir ninguna ficha.
pub(crate) fn proyecto_registrado(estado: &Estado, slug: &str) -> Result<Option<ProyectoConfig>> {
    Ok(cargar_proyectos_frescos(estado)?
        .into_iter()
        .find(|proyecto| proyecto.slug == slug))
}

fn resumen_del_proyecto(estado: &Estado, proyecto: &ProyectoConfig) -> Result<ResumenProyecto> {
    let slug = &proyecto.slug;
    let ficha = match estado.biblioteca.leer_ficha(slug)? {
        Some(ficha) if !ficha.is_empty() => ficha,
        _ => SIN_FICHA.to_owned(),
    };
    let entradas = entradas_proyecto(estado, slug)?;
    let cantidad_reciente = entradas.len().min(MAX_REGISTROS);
    let recientes = &entradas[..cantidad_reciente];
    let pendientes = senales_recientes(recientes, |entrada| &entrada.pendiente);
    let ideas = senales_recientes(recientes, |entrada| &entrada.ideas);
    let errores = estado
        .indice
        .trabajos_con_error(Some(slug))
        .context("No se pudieron consultar los errores del escriba")?;
    let mut avisos: Vec<_> = errores
        .into_iter()
        .map(|(trabajo, error)| {
            let tipo = match trabajo.tipo {
                TipoTrabajo::ProcesarActa => "procesar acta",
                TipoTrabajo::Ficha => "actualizar ficha",
                TipoTrabajo::ReconstruirLectura => "leer el lote",
                TipoTrabajo::ReconstruirArmado => "armar",
                TipoTrabajo::ActualizarComponente => "actualizar componente",
            };
            SenalProyecto {
                referencia: format!("{tipo} {}", trabajo.objetivo),
                texto: una_linea(&estado.filtro.filtrar(&error).texto),
            }
        })
        .collect();
    for (objetivo, desde, error) in estado.indice.trabajos_esperando_proveedor(slug)? {
        let fecha = DateTime::parse_from_rfc3339(&desde)?.with_timezone(&Local);
        let referencia = format!(
            "El escriba no puede procesar {objetivo} desde {}",
            fecha.format("%Y-%m-%d")
        );
        let cierre = ". Se reintenta cada hora.";
        let espacio = (TOPE_LINEA_SENAL - 4)
            .saturating_sub(referencia.chars().count() + cierre.chars().count());
        let detalle = una_linea(&estado.filtro.filtrar(&error).texto);
        let detalle = limitar_caracteres(detalle.trim_end_matches('.'), espacio);
        avisos.push(SenalProyecto {
            referencia,
            texto: format!("{detalle}{cierre}"),
        });
    }
    // Cada consulta trae primero los avisos más antiguos del grupo.
    let avisos_omitidos = avisos.len().saturating_sub(MAX_AVISOS);
    avisos.drain(..avisos_omitidos);

    Ok(ResumenProyecto {
        nombre: proyecto.nombre.clone(),
        ficha,
        entradas,
        cantidad_reciente,
        cambios_omitidos: 0,
        pendientes,
        ideas,
        ideas_omitidas: 0,
        ideas_a_medias: Vec::new(),
        ideas_a_medias_omitidas: 0,
        componentes: Vec::new(),
        avisos,
        avisos_omitidos,
    })
}

fn senales_recientes(
    entradas: &[EntradaProyecto],
    campo: impl Fn(&EntradaProyecto) -> &str,
) -> Vec<SenalProyecto> {
    entradas
        .iter()
        .filter(|entrada| !campo(entrada).trim().is_empty())
        .map(|entrada| SenalProyecto {
            referencia: entrada.id.clone(),
            texto: una_linea(campo(entrada)),
        })
        .collect()
}

/// Las secciones de «Dónde quedamos» y las entradas completas para la línea de tiempo.
pub struct ResumenProyecto {
    pub nombre: String,
    pub ficha: String,
    entradas: Vec<EntradaProyecto>,
    cantidad_reciente: usize,
    pub cambios_omitidos: usize,
    pub pendientes: Vec<SenalProyecto>,
    pub ideas: Vec<SenalProyecto>,
    pub ideas_omitidas: usize,
    /// Líneas ya formateadas de las ideas `a_medias`; solo las llena `donde_quedamos`.
    ideas_a_medias: Vec<String>,
    ideas_a_medias_omitidas: usize,
    /// Nombres de los componentes con página; solo los llena `donde_quedamos`.
    componentes: Vec<String>,
    pub avisos: Vec<SenalProyecto>,
    pub avisos_omitidos: usize,
}

pub struct SenalProyecto {
    pub referencia: String,
    pub texto: String,
}

impl SenalProyecto {
    pub(crate) fn resumen(&self) -> String {
        // Se reserva el espacio del marcador de lista, que en la web lo aporta HTML.
        limitar_caracteres(
            &format!("{}: {}", self.referencia, self.texto),
            TOPE_LINEA_SENAL - 2,
        )
    }
}

impl ResumenProyecto {
    pub fn entradas(&self) -> &[EntradaProyecto] {
        &self.entradas
    }

    pub fn ultimos_cambios(&self) -> &[EntradaProyecto] {
        &self.entradas[..self.cantidad_reciente]
    }

    fn texto(&self, nombre: &str, slug: &str, mcp: bool) -> String {
        let mut salida = format!("# {nombre} ({slug})\n\n## Ficha\n{}\n", self.ficha);
        if !self.componentes.is_empty() {
            salida.push_str(&format!("\n{}\n", linea_componentes(slug, &self.componentes)));
        }
        salida.push_str("\n## Últimos cambios\n");
        let formatear: fn(&EntradaProyecto) -> String = if mcp {
            salida.push_str("(detalle completo de cada uno: leer(\"<id>\"))\n");
            EntradaProyecto::linea_mcp
        } else {
            EntradaProyecto::linea_para_presupuesto_web
        };
        agregar_lista(
            &mut salida,
            self.ultimos_cambios().iter().map(formatear),
            "(sin cambios registrados)",
        );
        if self.cambios_omitidos > 0 {
            salida.push_str(&format!(
                "(+{} cambios más antiguos omitidos por el tamaño)\n",
                self.cambios_omitidos
            ));
        }
        salida.push_str("\n## Pendiente\n");
        agregar_lista(
            &mut salida,
            self.pendientes.iter().map(linea_senal),
            "(nada pendiente en los últimos cambios)",
        );
        salida.push_str("\n## Ideas\n");
        agregar_lista(
            &mut salida,
            self.ideas.iter().map(linea_senal),
            "(sin ideas en los últimos cambios)",
        );
        if self.ideas_omitidas > 0 {
            salida.push_str(&format!(
                "(+{} ideas más antiguas omitidas por el tamaño)\n",
                self.ideas_omitidas
            ));
        }
        if !self.ideas_a_medias.is_empty() {
            salida.push_str("\n## Ideas a medias\n");
            for linea in &self.ideas_a_medias {
                salida.push_str(linea);
                salida.push('\n');
            }
            if self.ideas_a_medias_omitidas > 0 {
                salida.push_str(&format!(
                    "(+{} ideas a medias más antiguas sin mostrar)\n",
                    self.ideas_a_medias_omitidas
                ));
            }
        }
        salida.push_str("\n## Avisos\n");
        if self.avisos_omitidos > 0 {
            salida.push_str(&format!(
                "(+{} avisos más antiguos omitidos)\n",
                self.avisos_omitidos
            ));
        }
        agregar_lista(
            &mut salida,
            self.avisos.iter().map(linea_senal),
            "(sin errores del escriba)",
        );
        salida
    }

    /// Calcula el recorte total según la presentación. Pendiente y Avisos se conservan.
    fn ajustar(&mut self, nombre: &str, slug: &str, mcp: bool) {
        let ficha = std::mem::take(&mut self.ficha);
        let hay_ficha = !ficha.is_empty() && ficha != SIN_FICHA;
        let marca = format!("[recortado: leer(\"FICHA:{slug}\")]");
        let reserva = if hay_ficha { marca.chars().count() + 2 } else { 0 };
        while self.texto(nombre, slug, mcp).chars().count() + reserva > TOPE_DONDE_QUEDAMOS {
            if self.cantidad_reciente > 1 {
                self.cantidad_reciente -= 1;
                self.cambios_omitidos += 1;
            } else if self.ideas.pop().is_some() {
                self.ideas_omitidas += 1;
            } else if self.ideas_a_medias.pop().is_some() {
                self.ideas_a_medias_omitidas += 1;
            } else {
                break;
            }
        }
        if hay_ficha {
            let presupuesto = TOPE_DONDE_QUEDAMOS
                .saturating_sub(self.texto(nombre, slug, mcp).chars().count());
            self.ficha = recortar_ficha(&ficha, presupuesto, slug);
        } else {
            self.ficha = ficha;
        }
    }
}

/// Recorta la ficha en un límite de párrafo y deja una referencia recuperable.
fn recortar_ficha(ficha: &str, presupuesto: usize, slug: &str) -> String {
    let ficha = estado_y_reglas_primero(ficha);
    if ficha.chars().count() <= presupuesto {
        return ficha;
    }
    let marca = format!("[recortado: leer(\"FICHA:{slug}\")]");
    let contenido_maximo = presupuesto.saturating_sub(marca.chars().count() + 2);
    let mut contenido = String::new();
    for parrafo in ficha.split("\n\n") {
        let separador = if contenido.is_empty() { 0 } else { 2 };
        if contenido.chars().count() + separador + parrafo.chars().count() > contenido_maximo {
            break;
        }
        if separador > 0 {
            contenido.push_str("\n\n");
        }
        contenido.push_str(parrafo);
    }
    if contenido.is_empty() {
        marca
    } else {
        format!("{contenido}\n\n{marca}")
    }
}

/// Pone la sección de reglas primero para que sobreviva cuando la ficha excede el espacio.
fn estado_y_reglas_primero(ficha: &str) -> String {
    let lineas: Vec<_> = ficha.split_inclusive('\n').collect();
    let mut desplazamiento = 0;
    let mut inicio = None;
    let mut fin = ficha.len();
    for linea in &lineas {
        let texto = linea.trim();
        if inicio.is_none()
            && texto.trim_start_matches('#').trim() == "Estado y reglas clave"
        {
            inicio = Some(desplazamiento);
        } else if inicio.is_some() && texto.starts_with('#') {
            fin = desplazamiento;
            break;
        }
        desplazamiento += linea.len();
    }
    let Some(inicio) = inicio else {
        return ficha.to_owned();
    };
    let estado = ficha[inicio..fin].trim();
    let resto = format!("{}{}", &ficha[..inicio], &ficha[fin..]);
    let resto = resto.trim();
    if resto.is_empty() {
        estado.to_owned()
    } else {
        format!("{estado}\n\n{resto}")
    }
}

fn linea_senal(senal: &SenalProyecto) -> String {
    format!("- {}", senal.resumen())
}

/// Las ideas `a_medias` más recientes (por `actualizada`) ya formateadas, y cuántas quedaron fuera.
fn ideas_a_medias(estado: &Estado, slug: &str) -> Result<(Vec<String>, usize)> {
    let mut ideas: Vec<Idea> = estado
        .biblioteca
        .listar_ideas(slug)?
        .into_iter()
        .map(|(idea, _)| idea)
        .filter(|idea| idea.estado == EstadoIdea::AMedias)
        .collect();
    ideas.sort_by(|a, b| b.actualizada.cmp(&a.actualizada).then_with(|| a.id.cmp(&b.id)));
    let omitidas = ideas.len().saturating_sub(MAX_IDEAS_A_MEDIAS);
    ideas.truncate(MAX_IDEAS_A_MEDIAS);
    Ok((ideas.iter().map(linea_idea_a_medias).collect(), omitidas))
}

/// `- <id> · <título>`, con la marca de reconstruida, dentro del tope de una señal.
fn linea_idea_a_medias(idea: &Idea) -> String {
    let marca = if idea.origen == Origen::Reconstruido { MARCA_RECONSTRUIDO } else { "" };
    let cabecera = format!("- {} · ", idea.id);
    let espacio = TOPE_LINEA_SENAL.saturating_sub(cabecera.chars().count() + marca.chars().count());
    format!("{cabecera}{}{marca}", limitar_caracteres(&una_linea(&idea.titulo), espacio))
}

/// `Componentes: a, b, … (leer COMP:<slug>:<c>)`: los nombres que caben en el tope y una elipsis
/// si faltan.
fn linea_componentes(slug: &str, nombres: &[String]) -> String {
    let mut lista = String::new();
    for nombre in nombres {
        let separador = if lista.is_empty() { "" } else { ", " };
        let largo = lista.chars().count() + separador.len() + nombre.chars().count();
        if largo > TOPE_COMPONENTES_EN_LINEA {
            lista.push_str(if lista.is_empty() { "…" } else { ", …" });
            break;
        }
        lista.push_str(separador);
        lista.push_str(nombre);
    }
    format!("Componentes: {lista} (leer COMP:{slug}:<c>)")
}

/// El origen de una entrada, tal como se muestra en la línea de tiempo.
pub(crate) fn origen_texto(origen: &Origen) -> &'static str {
    match origen {
        Origen::Acta => "acta",
        Origen::SinActa => "sin_acta",
        Origen::Reconstruido => "reconstruido",
    }
}

fn agregar_lista(salida: &mut String, lineas: impl Iterator<Item = String>, vacio: &str) {
    let mut lineas = lineas.peekable();
    if lineas.peek().is_none() {
        salida.push_str(vacio);
        salida.push('\n');
    }
    for linea in lineas {
        salida.push_str(&linea);
        salida.push('\n');
    }
}

/// Devuelve las entradas completas del proyecto, con actas reemplazadas por sus cambios.
/// Este es el núcleo compartido por la línea de tiempo web y `donde_quedamos`.
pub fn entradas_proyecto(estado: &Estado, slug: &str) -> Result<Vec<EntradaProyecto>> {
    let actas = estado
        .biblioteca
        .listar_actas(slug)
        .with_context(|| format!("No se pudieron leer las actas de {slug}"))?;
    let cambios = estado
        .biblioteca
        .listar_cambios(slug)
        .with_context(|| format!("No se pudieron leer los cambios de {slug}"))?;
    let mut cambios_por_acta = HashMap::<String, &Cambio>::new();
    for (cambio, _) in &cambios {
        if let Some(acta_id) = &cambio.acta_id {
            cambios_por_acta.insert(acta_id.clone(), cambio);
        }
    }

    let mut registros = Vec::new();
    let mut cambios_usados = HashSet::new();
    for acta in &actas {
        let cambio = cambios_por_acta.get(&acta.id).copied().or_else(|| {
            cambios
                .iter()
                .map(|(cambio, _)| cambio)
                .find(|cambio| cambio.id == id_cambio_de_acta(&acta.id))
        });
        if let Some(cambio) = cambio {
            cambios_usados.insert(cambio.id.clone());
            registros.push(registro_de_cambio(cambio, Some(acta)));
        } else {
            registros.push(registro_de_acta(acta));
        }
    }
    for (cambio, _) in &cambios {
        if !cambios_usados.contains(&cambio.id) {
            registros.push(registro_de_cambio(cambio, None));
        }
    }
    registros.sort_by(|a, b| b.fecha.cmp(&a.fecha).then_with(|| a.id.cmp(&b.id)));
    Ok(registros)
}

/// Busca documentos ya indexados y devuelve fragmentos compactos.
pub fn buscar(estado: &Estado, mut consulta: Consulta) -> Result<String> {
    // El tope vale aquí y no solo en el servidor MCP: cualquier llamador queda cubierto.
    consulta.limite = consulta.limite.min(LIMITE_MAXIMO_BUSCAR);
    // Un agente que no quiere filtrar un campo suele mandarlo vacío: es lo mismo que omitirlo.
    consulta.agente = sin_vacio(consulta.agente);
    consulta.desde = sin_vacio(consulta.desde);
    consulta.hasta = sin_vacio(consulta.hasta);
    consulta.proyecto = match sin_vacio(consulta.proyecto) {
        Some(nombre) => {
            // Igual que en las otras herramientas, acepta el nombre o el slug.
            let proyectos = cargar_proyectos_frescos(estado)?;
            Some(resolver_proyecto(&proyectos, &nombre)?.slug.clone())
        }
        None => None,
    };

    let resultados = estado
        .indice
        .buscar(&consulta)
        .context("No se pudo buscar en el índice")?;
    if resultados.is_empty() {
        return Ok("No encontré resultados para esa búsqueda.".into());
    }
    // Un resultado, una línea: el título y el fragmento de FTS5 traen saltos de línea, y un
    // agente que lee línea por línea perdería la asociación entre el id y el fragmento.
    Ok(resultados
        .into_iter()
        .map(|resultado| {
            format!(
                "{} · {} · {} · {} — {}",
                resultado.id,
                nombre_tipo(resultado.tipo),
                resultado.fecha,
                una_linea(&resultado.titulo),
                una_linea(&resultado.fragmento)
            )
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

#[derive(Clone, Copy)]
enum Nivel {
    Resumen,
    Completo,
    Fuentes,
}

/// Lee un documento indexado en el nivel solicitado. `id_o_ruta` es un id (`A-…`, `C-…`,
/// `I-…`, `D-…`, `COMP:<slug>:<componente>`, `FICHA:<slug>`, `conv:<h>:<s>` con `#m<n>`
/// opcional, `doc:<ruta>`) o la ruta absoluta de un documento. `nivel` vacío es `resumen`, el
/// valor por defecto.
pub fn leer(estado: &Estado, id_o_ruta: &str, nivel: &str) -> Result<String> {
    let nivel = match nivel.trim() {
        "" | "resumen" => Nivel::Resumen,
        "completo" => Nivel::Completo,
        "fuentes" => Nivel::Fuentes,
        _ => bail!("Nivel inválido: usa resumen, completo o fuentes."),
    };
    let valor = id_o_ruta.trim();
    let (id_documento, numero_mensaje) = separar_mensaje(valor)?;
    let documento = match id_documento.strip_prefix("FICHA:") {
        Some(slug) => match documento_de_ficha(estado, &id_documento, slug)? {
            Some(documento) => documento,
            // Un proyecto sin ficha no es un error: es el mismo texto de `donde_quedamos`.
            None => return Ok(SIN_FICHA.into()),
        },
        None => obtener_documento(&estado.indice, &id_documento)?
            .ok_or_else(|| anyhow!(no_encontrado(valor)))?,
    };
    let cuerpo = if let Some(numero) = numero_mensaje {
        if documento.tipo != TipoDoc::Conversacion {
            bail!("El identificador con #m<n> no corresponde a una conversación.");
        }
        mensajes_de_copia(&documento.cuerpo, numero, 2)
            .ok_or_else(|| anyhow!("No encontré el mensaje m{numero} en esa conversación."))?
    } else {
        documento.cuerpo.clone()
    };

    let mut encabezado = format!(
        "{} · {} · {} · {} · {}",
        documento.id,
        nombre_tipo(documento.tipo),
        documento.proyecto,
        documento.fecha,
        documento.ruta
    );
    // El cuerpo de estas páginas no repite su título, y es lo primero que se quiere saber.
    if matches!(
        documento.tipo,
        TipoDoc::Idea | TipoDoc::Decision | TipoDoc::Componente
    ) {
        encabezado.push_str(&format!(" · {}", una_linea(&documento.titulo)));
    }
    encabezado.push('\n');
    let contenido = match nivel {
        Nivel::Resumen => limitar_caracteres(&cuerpo, TOPE_RESUMEN),
        Nivel::Completo => cuerpo,
        Nivel::Fuentes => fuentes_de(estado, &documento, &cuerpo),
    };
    // Una conversación entera puede pesar cientos de miles de caracteres: tiene tope, y el
    // cierre dice cómo leer solo los mensajes que interesan.
    let marca = if documento.tipo == TipoDoc::Conversacion {
        MARCA_RECORTE_CONVERSACION
    } else {
        MARCA_RECORTE
    };
    Ok(limitar_con_marca(
        &format!("{encabezado}{contenido}"),
        TOPE_LEER,
        marca,
    ))
}

/// Devuelve el historial indexado de un archivo relativo o absoluto: quién lo tocó (agente),
/// cuándo y por qué (título del cambio), del más reciente al más antiguo.
pub fn historial_archivo(
    estado: &Estado,
    nombre_proyecto: &str,
    ruta: &str,
) -> Result<String> {
    let proyectos = cargar_proyectos_frescos(estado)?;
    let proyecto = resolver_proyecto(&proyectos, nombre_proyecto)?;
    let ruta = ruta.trim();
    let ruta_consulta = if Path::new(ruta).is_absolute() {
        let Some(ubicacion) = ubicacion_del_proyecto(proyecto, ruta) else {
            bail!(
                "La ruta no cae dentro de una ubicación de {}. Ubicaciones: {}",
                proyecto.slug,
                lista_ubicaciones(proyecto)
            );
        };
        proyectos::relativa(ubicacion, ruta)
    } else {
        sin_prefijo_actual(&ruta.replace('\\', "/")).to_owned()
    };
    let historial = estado
        .indice
        .historial_archivo(&proyecto.slug, &ruta_consulta)
        .context("No se pudo consultar el historial del archivo")?;
    formato_historial(estado, &historial, &ruta_consulta)
}

/// Guarda, filtra, encola e indexa un acta para el escriba.
pub fn registrar_acta(
    estado: &Estado,
    cliente_mcp: &str,
    parametros: ParamsActa,
) -> Result<String> {
    // Un `..` pasaría la comparación de prefijos (`proyecto/../otro` empieza con `proyecto`) y
    // `git::estado` correría fuera del proyecto.
    if parametros.carpeta.split(['/', '\\']).any(|parte| parte == "..") {
        bail!(
            "La carpeta no puede contener «..». Usa la ruta absoluta de la carpeta de trabajo, sin «..»."
        );
    }
    let proyectos = cargar_proyectos_frescos(estado)?;
    let proyecto = resolver_proyecto(&proyectos, &parametros.proyecto)?;
    let ubicacion = ubicacion_del_proyecto(proyecto, &parametros.carpeta).ok_or_else(|| {
        anyhow!(
            "La carpeta no pertenece al proyecto {}. Ubicaciones permitidas: {}",
            proyecto.slug,
            lista_ubicaciones(proyecto)
        )
    })?;

    let cliente_mcp = estado.filtro.filtrar(cliente_mcp).texto;
    let nombre_herramienta = herramienta_de_cliente(&cliente_mcp);
    let carpeta_trabajo = Path::new(&parametros.carpeta);
    let raiz_git = git::raiz(carpeta_trabajo).ok();
    let base_rutas = raiz_git.as_deref().unwrap_or_else(|| Path::new(&ubicacion.ruta));
    let base_rutas_texto = proyectos::con_barras(&base_rutas.to_string_lossy());
    let ubicacion_rutas = UbicacionConfig {
        ruta: base_rutas_texto.clone(),
        ..ubicacion.clone()
    };
    let mut ubicacion_acta = ubicacion.clone();
    if raiz_git.as_ref().is_some_and(|raiz| {
        proyectos::esta_dentro_de(&ubicacion.ruta, &proyectos::con_barras(&raiz.to_string_lossy()))
            && proyectos::normalizar(&ubicacion.ruta) != proyectos::normalizar(&raiz.to_string_lossy())
    }) {
        ubicacion_acta.ruta = base_rutas_texto;
    }
    let estado_git = git::estado(carpeta_trabajo).ok();
    let archivos_repositorio = raiz_git
        .as_deref()
        .and_then(|raiz| git::archivos(raiz).ok())
        .unwrap_or_default();
    let archivos_declarados = parametros
        .archivos
        .unwrap_or_default()
        .iter()
        .map(|ruta| ruta_declarada(&ubicacion_rutas, base_rutas, ruta))
        .collect::<Vec<_>>();
    let mut archivos_git: Vec<String> = Vec::new();
    for declarado in &archivos_declarados {
        if estado_git
            .as_ref()
            .is_some_and(|git| proyectos::esta_sucio(&git.sucios, declarado))
            && !archivos_git.iter().any(|ruta| proyectos::normalizar(ruta) == proyectos::normalizar(declarado))
        {
            archivos_git.push(declarado.clone());
        }
    }
    let integracion = proyectos::estado_integracion_comprobada(
        &ubicacion_acta,
        estado_git.as_ref(),
        &archivos_declarados,
        &archivos_repositorio,
    );
    let archivos_sin_commit = estado_git
        .as_ref()
        .map(|estado_git| estado_git.sucios.len().try_into().unwrap_or(u32::MAX))
        .unwrap_or(0);
    let acta = Acta {
        id: String::new(),
        proyecto: proyecto.slug.clone(),
        fecha: Utc::now(),
        agente: Agente {
            herramienta: nombre_herramienta,
            modelo: Some(parametros.modelo),
        },
        cliente_mcp,
        // Rutas absolutas, como las espera el escriba: `ubicacion.carpeta` es la raíz de la
        // ubicación y `carpeta`, la carpeta de trabajo. Con rutas relativas (`""` en la raíz) el
        // escriba no encuentra ni los archivos, ni el diff, ni la conversación.
        carpeta: proyectos::con_barras(&parametros.carpeta),
        que_hice: parametros.que_hice,
        por_que: parametros.por_que,
        verificacion_declarada: parametros.verificacion,
        pendiente: parametros.pendiente,
        archivos_declarados,
        ideas: parametros.ideas.unwrap_or_default(),
        sesion: parametros.sesion,
        ubicacion: Ubicacion {
            carpeta: proyectos::con_barras(&ubicacion_acta.ruta),
            rama: estado_git.as_ref().map(|estado_git| estado_git.rama.clone()),
            commit: estado_git.as_ref().map(|estado_git| estado_git.commit.clone()),
            integracion,
        },
        archivos_git,
        archivos_sin_commit,
        secretos_eliminados: 0,
    };
    let acta = estado
        .biblioteca
        .guardar_acta(acta)
        .context("No se pudo guardar el acta")?;
    // Primero la cola y después el índice: el índice se puede reconstruir desde los Markdown y la
    // cola no. Si indexar falla, el escriba igual procesa el acta.
    estado
        .indice
        .encolar(TipoTrabajo::ProcesarActa, &acta.proyecto, &acta.id)
        .with_context(|| {
            format!(
                "El acta {} se guardó, pero no se pudo encolar para el escriba. No la registres de nuevo",
                acta.id
            )
        })?;
    estado.indice.indexar(&doc_de_acta(&acta)).with_context(|| {
        format!(
            "El acta {} se guardó y quedó en la cola del escriba, pero no se pudo indexar. No la registres de nuevo: aparecerá en las búsquedas cuando se reconstruya el índice",
            acta.id
        )
    })?;
    Ok(format!(
        "Acta {} guardada. Pendiente de procesar.",
        acta.id
    ))
}

/// Convierte un acta ya filtrada al formato que usa el índice.
pub fn doc_de_acta(acta: &Acta) -> DocIndexado {
    let filtro = Filtro::nuevo();
    let titulo = limitar_caracteres(&filtro.filtrar(&acta.que_hice).texto, 120);
    let cuerpo = format!(
        concat!(
            "Qué hice: {}\n\n",
            "Por qué: {}\n\n",
            "Verificación: {}\n\n",
            "Pendiente: {}\n\n",
            "Archivos: {}\n\n",
            "Ideas: {}"
        ),
        filtro.filtrar(&acta.que_hice).texto,
        filtro.filtrar(&acta.por_que).texto,
        filtro.filtrar(&acta.verificacion_declarada).texto,
        filtro.filtrar(&acta.pendiente).texto,
        filtro.filtrar(&acta.archivos_declarados.join(", ")).texto,
        filtro.filtrar(&acta.ideas).texto,
    );
    DocIndexado {
        id: acta.id.clone(),
        proyecto: acta.proyecto.clone(),
        tipo: TipoDoc::Acta,
        titulo,
        cuerpo,
        ruta: format!(
            "actas/{}/{}.md",
            acta.fecha.format("%Y/%m"),
            acta.id
        ),
        fecha: acta.fecha.to_rfc3339_opts(SecondsFormat::Secs, true),
        agente: Some(acta.agente.herramienta.clone()),
    }
}

/// Convierte un cambio ya guardado al formato reconstruible del índice.
pub fn doc_de_cambio(cambio: &Cambio, texto: &str) -> DocIndexado {
    let filtro = Filtro::nuevo();
    DocIndexado {
        id: cambio.id.clone(),
        proyecto: cambio.proyecto.clone(),
        tipo: TipoDoc::Cambio,
        titulo: filtro.filtrar(&cambio.titulo).texto,
        cuerpo: filtro.filtrar(texto).texto,
        ruta: format!(
            "cambios/{}/{}.md",
            cambio.fecha.format("%Y/%m"),
            cambio.id
        ),
        fecha: cambio.fecha.to_rfc3339(),
        agente: Some(cambio.agente.herramienta.clone()),
    }
}

/// Convierte una idea ya guardada al formato reconstruible del índice.
pub fn doc_de_idea(idea: &Idea, cuerpo: &str) -> DocIndexado {
    let filtro = Filtro::nuevo();
    DocIndexado {
        id: idea.id.clone(),
        proyecto: idea.proyecto.clone(),
        tipo: TipoDoc::Idea,
        titulo: filtro.filtrar(&idea.titulo).texto,
        cuerpo: cuerpo_con_estado(&filtro, estado_idea(idea.estado), cuerpo),
        ruta: format!("ideas/{}.md", idea.id),
        fecha: idea.fecha.to_rfc3339(),
        agente: None,
    }
}

/// Convierte una decisión ya guardada al formato reconstruible del índice.
pub fn doc_de_decision(decision: &Decision, cuerpo: &str) -> DocIndexado {
    let filtro = Filtro::nuevo();
    DocIndexado {
        id: decision.id.clone(),
        proyecto: decision.proyecto.clone(),
        tipo: TipoDoc::Decision,
        titulo: filtro.filtrar(&decision.titulo).texto,
        cuerpo: cuerpo_con_estado(&filtro, estado_decision(decision.estado), cuerpo),
        ruta: format!("decisiones/{}.md", decision.id),
        fecha: decision.fecha.to_rfc3339(),
        agente: None,
    }
}

/// Convierte la página de un componente ya guardada al formato reconstruible del índice.
/// Su id es `COMP:<slug>:<componente>`.
pub fn doc_de_componente(pagina: &PaginaComponente, cuerpo: &str) -> DocIndexado {
    let filtro = Filtro::nuevo();
    DocIndexado {
        id: format!("COMP:{}:{}", pagina.proyecto, pagina.componente),
        proyecto: pagina.proyecto.clone(),
        tipo: TipoDoc::Componente,
        titulo: filtro.filtrar(&pagina.componente).texto,
        cuerpo: filtro.filtrar(cuerpo).texto,
        ruta: format!("componentes/{}.md", pagina.componente),
        fecha: pagina.actualizada.to_rfc3339(),
        agente: None,
    }
}

/// El estado va primero para que la búsqueda y el resumen lo muestren sin abrir el documento.
fn cuerpo_con_estado(filtro: &Filtro, estado: &str, cuerpo: &str) -> String {
    format!("Estado: {estado}\n\n{}", filtro.filtrar(cuerpo).texto)
}

fn estado_idea(estado: EstadoIdea) -> &'static str {
    match estado {
        EstadoIdea::Hecha => "hecha",
        EstadoIdea::AMedias => "a medias",
        EstadoIdea::Abandonada => "abandonada",
        EstadoIdea::Enterrada => "enterrada",
    }
}

fn estado_decision(estado: EstadoDecision) -> &'static str {
    match estado {
        EstadoDecision::Vigente => "vigente",
        EstadoDecision::Descartada => "descartada",
    }
}

/// Convierte una ficha ya guardada en un documento indexable.
pub fn doc_de_ficha(proyecto: &str, texto: &str) -> DocIndexado {
    let filtro = Filtro::nuevo();
    let cuerpo = filtro.filtrar(texto).texto;
    let titulo = cuerpo
        .lines()
        .next()
        .map(str::trim)
        .filter(|linea| !linea.is_empty())
        .unwrap_or("Ficha del proyecto");
    DocIndexado {
        id: format!("FICHA:{proyecto}"),
        proyecto: proyecto.to_owned(),
        tipo: TipoDoc::Ficha,
        titulo: titulo.to_owned(),
        cuerpo,
        ruta: "FICHA.md".into(),
        fecha: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
        agente: None,
    }
}

/// Datos de una entrada, compartidos por el resumen MCP y las vistas web.
pub struct EntradaProyecto {
    pub fecha: DateTime<Utc>,
    pub id: String,
    pub titulo: String,
    pub que_hice: String,
    pub por_que: String,
    pub pendiente: String,
    pub ideas: String,
    pub agente: String,
    pub componentes: Vec<String>,
    pub origen: String,
    pub verificacion: String,
    pub pendiente_de_procesar: bool,
    pub ubicacion: String,
    pub conversacion_no_identificada: bool,
    pub conversacion_pudo_quedar_incompleta: bool,
}

impl EntradaProyecto {
    fn verificacion_breve(&self) -> String {
        let etiqueta = if self.pendiente_de_procesar {
            "pruebas (declaradas)"
        } else {
            "pruebas"
        };
        format!(
            "{etiqueta}: {}",
            limitar_caracteres(&una_linea(&self.verificacion), TOPE_PRUEBAS_EN_LINEA)
        )
    }

    /// Campos del resumen web dentro del tope de una entrada. El título del enlace se conserva.
    pub(crate) fn detalle_breve(&self) -> Vec<(&'static str, String)> {
        let mut espacio = TOPE_LINEA_WEB.saturating_sub(self.titulo.chars().count());
        let estado = if self.pendiente_de_procesar {
            "Pendiente de procesar"
        } else {
            ""
        };
        let campos = [
            ("Estado", estado.to_owned()),
            ("Fecha", self.fecha.format("%Y-%m-%d").to_string()),
            ("Agente", una_linea(&self.agente)),
            ("Verificación", self.verificacion_breve()),
            (
                "Conversación",
                estado_conversacion(
                    self.conversacion_no_identificada,
                    self.conversacion_pudo_quedar_incompleta,
                ).into(),
            ),
            ("Ubicación", una_linea(&self.ubicacion)),
            ("Por qué", una_linea(&self.por_que)),
        ];
        let mut detalle = Vec::new();
        for (nombre, valor) in campos {
            let separador = nombre.chars().count() + 3;
            let disponible = espacio.saturating_sub(separador);
            if valor.is_empty() || disponible <= MARCA_RECORTE.len() {
                continue;
            }
            let valor = limitar_caracteres(&valor, disponible);
            espacio -= separador + valor.chars().count();
            detalle.push((nombre, valor));
        }
        detalle
    }

    fn cabecera_y_verificacion(&self) -> (String, String) {
        let estado = if self.pendiente_de_procesar {
            " [pendiente de procesar]"
        } else {
            ""
        };
        let conversacion = if self.conversacion_no_identificada {
            " [conversación no identificada]"
        } else if self.conversacion_pudo_quedar_incompleta {
            " [la conversación pudo quedar incompleta]"
        } else {
            ""
        };
        let reconstruido = if self.origen == origen_texto(&Origen::Reconstruido) {
            MARCA_RECONSTRUIDO
        } else {
            ""
        };
        let cabecera = format!(
            "- {}{estado} · {}{reconstruido}",
            self.id,
            self.fecha.format("%Y-%m-%d")
        );
        let verificacion = format!(" · {}{conversacion}", self.verificacion_breve());
        (cabecera, verificacion)
    }

    fn linea_mcp(&self) -> String {
        let (mut linea, verificacion) = self.cabecera_y_verificacion();
        let titulo = una_linea(&self.titulo);
        let agente = una_linea(&self.agente);
        let ubicacion = una_linea(&self.ubicacion);
        let motivo = una_linea(&self.por_que);
        let mut tope_titulo = titulo.chars().count().min(TOPE_TITULO_ACTA);
        let mut tope_agente = agente.chars().count().min(50);
        let mut tope_ubicacion = ubicacion.chars().count().min(90);
        let separador = " · ";
        let etiqueta_motivo = " · por qué: ";
        let espacio_marca = MARCA_RECORTE.chars().count() + 1;
        let reserva_motivo = if motivo.is_empty() {
            0
        } else {
            etiqueta_motivo.chars().count() + motivo.chars().count().min(60 + espacio_marca)
        };
        let longitud = linea.chars().count()
            + verificacion.chars().count()
            + separador.chars().count() * 3
            + tope_titulo
            + tope_agente
            + tope_ubicacion
            + reserva_motivo;
        let mut exceso = longitud.saturating_sub(TOPE_LINEA_CAMBIO);
        // Aun al recortar, quedan al menos el comienzo de la carpeta y del agente,
        // y 60 caracteres del título si es largo.
        for (tope, minimo) in [
            (&mut tope_ubicacion, 9 + espacio_marca),
            (&mut tope_agente, 4 + espacio_marca),
            (&mut tope_titulo, 60 + espacio_marca),
        ] {
            let reduccion = exceso.min(tope.saturating_sub(minimo));
            *tope -= reduccion;
            exceso -= reduccion;
        }
        for (valor, tope) in [
            (&titulo, tope_titulo),
            (&agente, tope_agente),
            (&ubicacion, tope_ubicacion),
        ] {
            linea.push_str(separador);
            linea.push_str(&limitar_caracteres(valor, tope));
        }
        linea.push_str(&verificacion);
        agregar_a_linea(
            &mut linea, etiqueta_motivo, &motivo, TOPE_LINEA_CAMBIO, TOPE_MOTIVO_EN_LINEA,
        );
        linea
    }

    /// Mantiene la medida con la que la web ajusta la ficha y sus ocho entradas.
    fn linea_para_presupuesto_web(&self) -> String {
        let (mut linea, verificacion) = self.cabecera_y_verificacion();
        let motivo = una_linea(&self.por_que);
        let etiqueta_motivo = " · por qué: ";
        let reserva_motivo = if motivo.is_empty() {
            0
        } else {
            etiqueta_motivo.chars().count() + motivo.chars().count().min(40)
        };
        let tope_metadatos = TOPE_LINEA_WEB
            .saturating_sub(verificacion.chars().count() + reserva_motivo);
        let metadatos = format!("{} · {}", una_linea(&self.agente), una_linea(&self.ubicacion));
        agregar_a_linea(&mut linea, " · ", &metadatos, tope_metadatos, tope_metadatos);
        linea.push_str(&verificacion);
        agregar_a_linea(
            &mut linea, etiqueta_motivo, &motivo, TOPE_LINEA_WEB, TOPE_MOTIVO_EN_LINEA,
        );
        agregar_a_linea(
            &mut linea, " · qué hizo: ", &una_linea(&self.que_hice), TOPE_LINEA_WEB, TOPE_LINEA_WEB,
        );
        linea
    }
}

pub(crate) fn estado_conversacion(no_identificada: bool, pudo_quedar_incompleta: bool) -> &'static str {
    if no_identificada {
        "no identificada"
    } else if pudo_quedar_incompleta {
        "pudo quedar incompleta"
    } else {
        ""
    }
}

fn agregar_a_linea(linea: &mut String, prefijo: &str, valor: &str, tope: usize, tope_valor: usize) {
    let disponible = tope
        .saturating_sub(linea.chars().count() + prefijo.chars().count())
        .min(tope_valor);
    if !valor.is_empty() && (disponible > MARCA_RECORTE.len() || valor.chars().count() <= disponible) {
        linea.push_str(prefijo);
        linea.push_str(&limitar_caracteres(valor, disponible));
    }
}

pub(crate) fn titulo_de_acta(acta: &Acta) -> String {
    limitar_caracteres(&acta.que_hice, TOPE_TITULO_ACTA)
}

fn registro_de_acta(acta: &Acta) -> EntradaProyecto {
    EntradaProyecto {
        fecha: acta.fecha,
        id: acta.id.clone(),
        titulo: titulo_de_acta(acta),
        que_hice: acta.que_hice.clone(),
        por_que: acta.por_que.clone(),
        pendiente: acta.pendiente.clone(),
        ideas: acta.ideas.clone(),
        agente: agente_visible(&acta.agente, Some(&acta.cliente_mcp)),
        componentes: Vec::new(),
        origen: "acta".into(),
        verificacion: acta.verificacion_declarada.clone(),
        pendiente_de_procesar: true,
        ubicacion: formato_ubicacion(&acta.ubicacion, Some(&acta.carpeta)),
        conversacion_no_identificada: false,
        conversacion_pudo_quedar_incompleta: false,
    }
}

/// `acta` es la que originó el cambio, si se conoce: el cambio no guarda las ideas ni la
/// carpeta de trabajo, y viven en el acta.
fn registro_de_cambio(cambio: &Cambio, acta: Option<&Acta>) -> EntradaProyecto {
    EntradaProyecto {
        fecha: cambio.fecha,
        id: cambio.id.clone(),
        titulo: cambio.titulo.clone(),
        que_hice: acta
            .map(|acta| acta.que_hice.clone())
            .unwrap_or_else(|| cambio.titulo.clone()),
        por_que: acta.map(|acta| acta.por_que.clone()).unwrap_or_default(),
        pendiente: cambio.pendiente.clone(),
        ideas: acta.map(|acta| acta.ideas.clone()).unwrap_or_default(),
        agente: {
            let mut agente = cambio.agente.clone();
            if agente.modelo.is_none() {
                agente.modelo = acta.and_then(|acta| acta.agente.modelo.clone());
            }
            agente_visible(&agente, acta.map(|acta| acta.cliente_mcp.as_str()))
        },
        componentes: cambio.componentes.clone(),
        origen: origen_texto(&cambio.origen).into(),
        verificacion: texto_verificacion(cambio),
        pendiente_de_procesar: false,
        ubicacion: formato_ubicacion(&cambio.ubicacion, acta.map(|acta| acta.carpeta.as_str())),
        conversacion_no_identificada: cambio.conversacion_no_identificada,
        conversacion_pudo_quedar_incompleta: cambio.conversacion_pudo_quedar_incompleta,
    }
}

pub(crate) fn texto_verificacion(cambio: &Cambio) -> String {
    if cambio.verificacion.pruebas.is_empty() {
        cambio.verificacion.estado.clone()
    } else {
        cambio
            .verificacion
            .pruebas
            .iter()
            .map(|prueba| {
                let resultado = if matches!(
                    prueba.resultado,
                    crate::modelo::ResultadoPrueba::NoConcluyente
                ) && prueba.evidencia.contains("(declarado, sin evidencia)")
                {
                    "no concluyente (declarado, sin evidencia)"
                } else {
                    resultado_prueba(&prueba.resultado)
                };
                format!(
                    "{resultado}: {} ({})",
                    una_linea(&prueba.que),
                    una_linea(&prueba.evidencia)
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    }
}

pub(crate) fn resultado_prueba(resultado: &crate::modelo::ResultadoPrueba) -> &'static str {
    match resultado {
        crate::modelo::ResultadoPrueba::Paso => "pasó",
        crate::modelo::ResultadoPrueba::Fallo => "falló",
        crate::modelo::ResultadoPrueba::NoConcluyente => "no concluyente",
    }
}

/// `carpeta_trabajo` es la carpeta donde trabajó el agente, si se conoce; sin ella se muestra
/// la raíz de la ubicación.
fn formato_ubicacion(ubicacion: &Ubicacion, carpeta_trabajo: Option<&str>) -> String {
    let carpeta = carpeta_trabajo
        .filter(|carpeta| !carpeta.is_empty())
        .unwrap_or(&ubicacion.carpeta);
    let rama = ubicacion.rama.as_deref().unwrap_or("sin rama");
    let integracion = match ubicacion.integracion {
        EstadoIntegracion::SoloEnCopiaDeTrabajo => "copia de trabajo",
        EstadoIntegracion::EnRama => "en rama",
        EstadoIntegracion::IntegradoEnPrincipal => "integrado en principal",
        EstadoIntegracion::Publicado => "publicado",
        EstadoIntegracion::Desconocido => "desconocido",
    };
    format!("carpeta {carpeta}, rama {rama}, integración {integracion}")
}

/// Los proyectos se releen en cada llamada, como hace el vigilante: uno registrado con
/// Alejandría corriendo se ve sin reiniciar.
fn cargar_proyectos_frescos(estado: &Estado) -> Result<Vec<ProyectoConfig>> {
    cargar_proyectos(estado.biblioteca.raiz())
        .context("No se pudieron cargar los proyectos de la biblioteca")
}

fn resolver_proyecto<'a>(
    proyectos: &'a [ProyectoConfig],
    nombre: &str,
) -> Result<&'a ProyectoConfig> {
    // `to_lowercase` de los dos lados: `eq_ignore_ascii_case` no iguala `ALEJANDRÍA` con
    // `Alejandría`.
    let buscado = nombre.trim().to_lowercase();
    proyectos
        .iter()
        .find(|proyecto| {
            proyecto.slug.to_lowercase() == buscado || proyecto.nombre.to_lowercase() == buscado
        })
        .ok_or_else(|| {
            anyhow!(
                "No encontré el proyecto {nombre}. Usa proyectos para ver los slugs."
            )
        })
}

/// La ubicación del proyecto que contiene `ruta`; si hay varias anidadas, la más profunda.
/// Es la única forma de elegir ubicación: `historial_archivo` y `registrar_acta` la comparten.
fn ubicacion_del_proyecto<'a>(
    proyecto: &'a ProyectoConfig,
    ruta: &str,
) -> Option<&'a UbicacionConfig> {
    proyectos::ubicacion_de(std::slice::from_ref(proyecto), ruta).map(|(_, ubicacion)| ubicacion)
}

fn lista_ubicaciones(proyecto: &ProyectoConfig) -> String {
    if proyecto.ubicaciones.is_empty() {
        "(ninguna configurada)".into()
    } else {
        proyecto
            .ubicaciones
            .iter()
            .map(|ubicacion| ubicacion.ruta.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// La herramienta del acta según el nombre del cliente MCP, con la misma cadena con que su lector
/// guarda las copias: así el escriba busca la conversación solo entre las de esa herramienta.
fn herramienta_de_cliente(cliente: &str) -> String {
    let nombre = cliente.trim().to_lowercase();
    if nombre.starts_with("codex") {
        conversaciones::codex::HERRAMIENTA.into()
    } else if nombre.starts_with("claude-code") {
        conversaciones::claude_code::HERRAMIENTA.into()
    } else if nombre.starts_with("opencode") {
        conversaciones::opencode::HERRAMIENTA.into()
    } else if nombre.contains("antigravity") {
        conversaciones::antigravity::HERRAMIENTA.into()
    } else {
        "desconocido".into()
    }
}

/// Presenta la herramienta y el modelo; conserva el nombre crudo de un cliente desconocido.
pub(crate) fn agente_visible(agente: &Agente, cliente_mcp: Option<&str>) -> String {
    let herramienta = if agente.herramienta == "desconocido" {
        cliente_mcp
            .filter(|cliente| !cliente.trim().is_empty() && *cliente != "desconocido")
            .map(|cliente| format!("desconocido (cliente {cliente})"))
            .unwrap_or_else(|| "desconocido".into())
    } else {
        agente.herramienta.clone()
    };
    agente
        .modelo
        .as_deref()
        .filter(|modelo| !modelo.trim().is_empty())
        .map(|modelo| format!("{herramienta} ({modelo})"))
        .unwrap_or(herramienta)
}

fn separar_mensaje(id: &str) -> Result<(String, Option<usize>)> {
    if !id.starts_with("conv:") {
        return Ok((id.to_owned(), None));
    }
    let Some((documento, mensaje)) = id.rsplit_once("#m") else {
        return Ok((id.to_owned(), None));
    };
    let numero = mensaje
        .parse::<usize>()
        .with_context(|| format!("El sufijo de mensaje de {id} no es válido"))?;
    Ok((documento.to_owned(), Some(numero)))
}

/// Busca por id. Si el valor no empieza con un prefijo de id, es la ruta absoluta de un
/// documento y su id es `doc:` + la ruta normalizada (barras `/` y minúsculas).
fn obtener_documento(indice: &Indice, valor: &str) -> Result<Option<DocIndexado>> {
    if !PREFIJOS_DE_ID.iter().any(|prefijo| valor.starts_with(prefijo)) {
        return indice.obtener(&format!("doc:{}", proyectos::normalizar(valor)));
    }
    if let Some(documento) = indice.obtener(valor)? {
        return Ok(Some(documento));
    }
    // `doc:` con la ruta escrita por el agente, con otras mayúsculas o con `\`.
    match valor.strip_prefix("doc:") {
        Some(ruta) => indice.obtener(&format!("doc:{}", proyectos::normalizar(ruta))),
        None => Ok(None),
    }
}

/// La ficha del proyecto: la del índice o, mientras nadie la indexe, la de la biblioteca.
fn documento_de_ficha(estado: &Estado, id: &str, slug: &str) -> Result<Option<DocIndexado>> {
    if let Some(documento) = estado.indice.obtener(id)? {
        return Ok(Some(documento));
    }
    let ficha = estado
        .biblioteca
        .leer_ficha(slug)
        .with_context(|| format!("No se pudo leer la ficha de {slug}"))?;
    Ok(ficha
        .filter(|texto| !texto.trim().is_empty())
        .map(|texto| doc_de_ficha(slug, &texto)))
}

fn no_encontrado(valor: &str) -> String {
    format!(
        "No encontré «{valor}» en el índice. Acepta un id (A-…, C-…, I-…, D-…, \
         COMP:<slug>:<componente>, FICHA:<slug>, conv:<herramienta>:<sesion> con #m<n> \
         opcional, doc:<ruta>) o la ruta absoluta de un documento."
    )
}

/// El nivel `fuentes`. Para un cambio, una idea, una decisión o la página de un componente es la
/// lista `fuentes` del documento guardado, una por línea; en lo demás, los párrafos que traen
/// una cita o la marca de deducción.
fn fuentes_de(estado: &Estado, documento: &DocIndexado, cuerpo: &str) -> String {
    if let Some(fuentes) = fuentes_guardadas(estado, documento) {
        return if fuentes.is_empty() {
            "(sin fuentes explícitas registradas)".into()
        } else {
            fuentes.join("\n")
        };
    }
    let fuentes: Vec<_> = cuerpo
        .split("\n\n")
        .filter(|parrafo| parrafo.contains("[fuente:") || parrafo.contains("(deducción)"))
        .collect();
    if fuentes.is_empty() {
        "(sin fuentes explícitas registradas)".into()
    } else {
        fuentes.join("\n\n")
    }
}

/// Las fuentes del encabezado del documento guardado en la biblioteca; `None` si el tipo no las
/// guarda o el documento ya no se puede leer.
fn fuentes_guardadas(estado: &Estado, documento: &DocIndexado) -> Option<Vec<String>> {
    let biblioteca = &estado.biblioteca;
    let (proyecto, id) = (documento.proyecto.as_str(), documento.id.as_str());
    match documento.tipo {
        TipoDoc::Cambio => Some(biblioteca.leer_cambio(proyecto, id).ok()?.0.fuentes),
        TipoDoc::Idea => Some(biblioteca.leer_idea(proyecto, id).ok()?.0.fuentes),
        TipoDoc::Decision => Some(biblioteca.leer_decision(proyecto, id).ok()?.0.fuentes),
        TipoDoc::Componente => {
            let nombre = id.strip_prefix(&format!("COMP:{proyecto}:"))?;
            Some(biblioteca.leer_componente(proyecto, nombre).ok()??.0.fuentes)
        }
        _ => None,
    }
}

fn formato_historial(
    estado: &Estado,
    historial: &[RegistroArchivo],
    ruta: &str,
) -> Result<String> {
    if historial.is_empty() {
        return Ok(format!("Sin historial registrado para {ruta}."));
    }
    let mut lineas = Vec::with_capacity(historial.len());
    for registro in historial {
        let fuente = match &registro.fuente {
            FuenteArchivo::Conversacion => "conversación",
            FuenteArchivo::Git => "git",
            FuenteArchivo::Declarado => "declarado",
        };
        let mut partes = vec![registro.cambio_id.clone(), registro.fecha.clone(), fuente.into()];
        // Quién y por qué salen del cambio indexado; si no está indexado, la línea queda corta.
        let cambio = estado
            .indice
            .obtener(&registro.cambio_id)
            .context("No se pudo consultar el cambio del historial")?;
        if let Some(cambio) = cambio {
            partes.push(cambio.agente.unwrap_or_else(|| "desconocido".into()));
            partes.push(limitar_caracteres(
                &una_linea(&cambio.titulo),
                TOPE_TITULO_HISTORIAL,
            ));
        }
        lineas.push(partes.join(" · "));
    }
    Ok(lineas.join("\n"))
}

fn nombre_tipo(tipo: TipoDoc) -> &'static str {
    match tipo {
        TipoDoc::Acta => "acta",
        TipoDoc::Cambio => "cambio",
        TipoDoc::Ficha => "ficha",
        TipoDoc::Conversacion => "conversación",
        TipoDoc::DocProyecto => "documento de proyecto",
        TipoDoc::Idea => "idea",
        TipoDoc::Decision => "decisión",
        TipoDoc::Componente => "componente",
    }
}

/// Un texto vacío (o en blanco) es lo mismo que ningún texto.
fn sin_vacio(valor: Option<String>) -> Option<String> {
    valor
        .map(|texto| texto.trim().to_owned())
        .filter(|texto| !texto.is_empty())
}

/// Quita los `./` iniciales de una ruta relativa: `./src/lib.rs` es `src/lib.rs`.
fn sin_prefijo_actual(ruta: &str) -> &str {
    let mut ruta = ruta;
    while let Some(resto) = ruta.strip_prefix("./") {
        ruta = resto;
    }
    ruta
}

/// Interpreta las rutas relativas desde la raíz Git (o la raíz configurada sin Git).
fn ruta_declarada(ubicacion: &UbicacionConfig, base: &Path, ruta: &str) -> String {
    let ruta = Path::new(ruta);
    let absoluta = if ruta.is_absolute() {
        ruta.to_path_buf()
    } else {
        base.join(ruta)
    };
    proyectos::relativa(ubicacion, &absoluta.to_string_lossy())
}

fn una_linea(texto: &str) -> String {
    texto
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn limitar_caracteres(texto: &str, maximo: usize) -> String {
    limitar_con_marca(texto, maximo, MARCA_RECORTE)
}

/// Recorta `texto` a `maximo` caracteres contando la marca, que va al final.
fn limitar_con_marca(texto: &str, maximo: usize, marca: &str) -> String {
    if texto.chars().count() <= maximo {
        return texto.to_owned();
    }
    let presupuesto = maximo.saturating_sub(marca.chars().count() + 1);
    let prefijo = texto.chars().take(presupuesto).collect::<String>();
    format!("{prefijo} {marca}")
}

#[cfg(test)]
mod pruebas_detalle_breve {
    use super::*;

    #[test]
    fn r2_detalle_breve_prioriza_verificacion_y_conversacion() {
        let entrada = EntradaProyecto {
            fecha: Utc::now(),
            id: "C-1".into(),
            titulo: "Cambio de prueba".into(),
            que_hice: format!("{}x", "acción ".repeat(57)),
            por_que: format!("{}motivo", "motivo ".repeat(42)),
            pendiente: String::new(),
            ideas: String::new(),
            agente: "codex (modelo-prueba)".into(),
            componentes: Vec::new(),
            origen: "acta".into(),
            verificacion: "pasó: cargo test".into(),
            pendiente_de_procesar: false,
            ubicacion: "carpeta D:/proyecto".into(),
            conversacion_no_identificada: true,
            conversacion_pudo_quedar_incompleta: false,
        };
        let detalle = entrada.detalle_breve();
        let etiquetas: Vec<_> = detalle.iter().map(|(nombre, _)| *nombre).collect();
        assert_eq!(etiquetas, ["Fecha", "Agente", "Verificación", "Conversación", "Ubicación", "Por qué"]);
    }
}

#[cfg(test)]
mod pruebas_herramienta_de_cliente {
    use super::*;

    #[test]
    fn cada_cliente_conocido_da_la_herramienta_de_sus_copias() {
        let casos = [
            ("codex-cli", "codex"),
            ("claude-code", "claude_code"),
            ("opencode", "opencode"),
            (" OpenCode/1.0 ", "opencode"),
            ("antigravity", "antigravity"),
            ("Google Antigravity", "antigravity"),
            ("rmcp", "desconocido"),
            ("mi-opencode", "desconocido"),
        ];
        for (cliente, herramienta) in casos {
            assert_eq!(herramienta_de_cliente(cliente), herramienta, "{cliente}");
        }
        // Las cadenas son las mismas con que los lectores guardan las copias.
        for herramienta in ["codex", "claude_code", "opencode", "antigravity"] {
            assert!(conversaciones::HERRAMIENTAS.contains(&herramienta), "{herramienta}");
        }
    }
}
