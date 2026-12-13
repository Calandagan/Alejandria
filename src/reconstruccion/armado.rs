//! Armado de la reconstrucción: con los hechos que dejó la lectura, el modelo escribe la página
//! de cada componente y la ficha del proyecto. Cada texto pasa por el notario antes de guardarse.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Duration, Utc};

use super::{
    EstadoManifiesto, Fase, Hecho, Manifiesto, TOPE_LOTE_CARACTERES, cargar_hechos, esta_armado,
    guardar_manifiesto, hechos_en_texto, objetivos_de_fase,
};
use crate::escriba::notario::{
    LIMITE_FICHA, citas_en, quitar_envoltorio_codigo, validar_ficha, validar_redaccion,
};
use crate::escriba::proveedor::Respuesta;
use crate::escriba::{Escriba, completar_validado, instrucciones, uso_vacio};
use crate::indice::Uso;
use crate::modelo::{Origen, PaginaComponente};
use crate::proyectos::ProyectoConfig;
use crate::servicio::herramientas::{doc_de_componente, doc_de_ficha};

/// Secciones de la página de un componente, en el orden en que deben aparecer.
const SECCIONES_PAGINA: [[&str; 3]; 2] = [
    ["## Qué es", "## Estado actual", "## Historia"],
    ["## What it is", "## Current state", "## History"],
];
/// Hasta cuánto antes de la última actualización de una página sigue contando un cambio como
/// pendiente. Deja fuera la historia vieja (la que armó la reconstrucción) y acota la lista de
/// `incorporados`, que solo guarda ids dentro de esta ventana.
const VENTANA_ACTUALIZACION: Duration = Duration::days(7);

impl Escriba {
    /// Arma la página del componente `componente`: le da al modelo los hechos que
    /// `objetivos_de_fase` le asigna, valida la página contra las referencias de esos hechos, la
    /// guarda con origen `Reconstruido`, la indexa y deja el manifiesto del objetivo en `Hecho`.
    pub(crate) fn armar_componente(
        &self,
        proyecto: &ProyectoConfig,
        componente: &str,
        completar: impl FnMut(&str) -> Result<Respuesta>,
    ) -> Result<Uso> {
        let objetivo = format!("componente:{componente}");
        // Si un intento anterior alcanzó a terminar el objetivo, no se paga otra página.
        if esta_armado(&self.datos, &proyecto.slug, &objetivo)? {
            return Ok(uso_vacio());
        }
        let hechos = cargar_hechos(&self.datos, &proyecto.slug)?;
        let suyos = hechos_del_objetivo(Fase::Componentes, &objetivo, &hechos, proyecto)
            .with_context(|| format!("el componente {componente} no tiene hechos para armar su página"))?;
        let (entran, fuera) = los_que_caben(&suyos, TOPE_LOTE_CARACTERES);
        // Los hechos que no entran en el prompt no se le muestran al modelo: tampoco se pueden citar.
        let refs = fuentes_de(&entran);
        let idioma = self.idioma_actual();
        let mut prompt = format!(
            "{}\n\nProyecto: {}\nComponente: {componente}\n",
            instrucciones::componente(idioma),
            proyecto.nombre
        );
        if fuera > 0 {
            let _ = writeln!(prompt, "Hechos anteriores que no caben y quedaron fuera: {fuera}");
        }
        let _ = write!(prompt, "\nHechos del componente:\n{}", hechos_en_texto(&entran));
        let (texto, uso) = completar_validado(
            &prompt,
            instrucciones::cierre_correccion_pagina(idioma),
            completar,
            |texto| validar_pagina_componente(texto, &refs),
        )?;
        let pagina = PaginaComponente {
            proyecto: proyecto.slug.clone(),
            componente: componente.to_owned(),
            actualizada: Utc::now(),
            origen: Origen::Reconstruido,
            fuentes: citas_en(&texto, &refs).into_iter().collect(),
            incorporados: Vec::new(),
        };
        self.biblioteca
            .guardar_componente(&pagina, &texto, &self.proveedor.nombre())?;
        let documento = doc_de_componente(&pagina, &texto);
        self.indice.indexar(&documento)?;
        self.cerrar_objetivo(proyecto, objetivo, vec![documento.id])?;
        Ok(uso)
    }

    /// Pone al día la página de `componente` con los cambios que lo tocaron y que todavía no
    /// incorpora. Un cambio está pendiente si es de ese componente, no figura en los `incorporados`
    /// de la página y su fecha cae dentro de `VENTANA_ACTUALIZACION` contada hacia atrás desde la
    /// última actualización. No se compara con la hora de la página a secas: las actas se procesan
    /// fuera de orden (una espera de frescura o un reintento las atrasa) y un cambio con fecha
    /// anterior a la de la página no puede quedar fuera para siempre.
    ///
    /// El modelo recibe la página y esos cambios; la nueva página se valida contra lo que ya citaba
    /// la página, los ids de los cambios y las fuentes que esos cambios citan en su texto, y se
    /// guarda con el mismo origen y sus citas como `fuentes`. Queda actualizada al corte, que se
    /// toma antes de listar los cambios, y recuerda los ids enviados. Sin página o sin cambios
    /// pendientes no hay nada que hacer: no se llama al modelo y la página no se toca.
    pub(crate) fn actualizar_componente(
        &self,
        proyecto: &ProyectoConfig,
        componente: &str,
        completar: impl FnMut(&str) -> Result<Respuesta>,
    ) -> Result<Uso> {
        let Some((pagina, cuerpo)) = self.biblioteca.leer_componente(&proyecto.slug, componente)? else {
            return Ok(uso_vacio());
        };
        let corte = Utc::now();
        let cambios = self.biblioteca.listar_cambios(&proyecto.slug)?;
        let desde = pagina.actualizada - VENTANA_ACTUALIZACION;
        let mut nuevos: Vec<_> = cambios
            .iter()
            .filter(|(cambio, _)| {
                cambio.origen != Origen::Reconstruido
                    && cambio.fecha > desde
                    && cambio.componentes.iter().any(|c| c == componente)
                    && !pagina.incorporados.contains(&cambio.id)
            })
            .collect();
        if nuevos.is_empty() {
            return Ok(uso_vacio());
        }
        nuevos.sort_by(|(a, _), (b, _)| a.fecha.cmp(&b.fecha).then_with(|| a.id.cmp(&b.id)));

        // Se puede citar lo que ya citaba la página, el id de cada cambio enviado y lo que el texto
        // de ese cambio cita: todo eso aparece en el prompt.
        let mut refs: HashSet<String> = pagina.fuentes.iter().cloned().collect();
        for (cambio, _) in &nuevos {
            refs.insert(cambio.id.clone());
            refs.extend(cambio.fuentes.iter().cloned());
        }
        let idioma = self.idioma_actual();
        let mut prompt = format!(
            "{}\n\nProyecto: {}\nComponente: {componente}\n\nPágina actual:\n{}\n\nCambios nuevos:\n",
            instrucciones::actualizar_componente(idioma),
            proyecto.nombre,
            cuerpo.trim()
        );
        for (cambio, texto) in &nuevos {
            let _ = write!(
                prompt,
                "\nreferencia: {}\nfecha: {}\ntítulo: {}\n{}\n",
                cambio.id,
                cambio.fecha.format("%Y-%m-%d"),
                cambio.titulo,
                texto.trim()
            );
        }
        let (texto, uso) = completar_validado(
            &prompt,
            instrucciones::cierre_correccion_pagina(idioma),
            completar,
            |texto| validar_pagina_componente(texto, &refs),
        )?;

        // Los incorporados son los de antes más los recién enviados, pero solo los que siguen
        // dentro de la ventana contada desde el corte: más viejos nunca vuelven a ser pendientes.
        // Un id cuyo cambio ya no existe tampoco se conserva.
        let fechas: HashMap<&str, DateTime<Utc>> = cambios
            .iter()
            .map(|(cambio, _)| (cambio.id.as_str(), cambio.fecha))
            .collect();
        let limite = corte - VENTANA_ACTUALIZACION;
        let incorporados: Vec<String> = pagina
            .incorporados
            .iter()
            .cloned()
            .chain(nuevos.iter().map(|(cambio, _)| cambio.id.clone()))
            .filter(|id| fechas.get(id.as_str()).is_some_and(|fecha| *fecha > limite))
            .collect();
        let pagina = PaginaComponente {
            actualizada: corte,
            fuentes: citas_en(&texto, &refs).into_iter().collect(),
            incorporados,
            ..pagina
        };
        self.biblioteca
            .guardar_componente(&pagina, &texto, &self.proveedor.nombre())?;
        self.indice.indexar(&doc_de_componente(&pagina, &texto))?;
        Ok(uso)
    }

    /// Arma la ficha del proyecto con las páginas de componentes que dejó el armado y los hechos
    /// `estado`. La ficha reemplaza a la mínima del hito 1. Sin páginas ni hechos de estado no hay
    /// nada que citar: no se llama al modelo y el objetivo se cierra sin escribir nada.
    pub(crate) fn armar_ficha(
        &self,
        proyecto: &ProyectoConfig,
        completar: impl FnMut(&str) -> Result<Respuesta>,
    ) -> Result<Uso> {
        let objetivo = "ficha";
        if esta_armado(&self.datos, &proyecto.slug, objetivo)? {
            return Ok(uso_vacio());
        }
        let hechos = cargar_hechos(&self.datos, &proyecto.slug)?;
        let mut paginas = Vec::new();
        for (por_componente, _) in objetivos_de_fase(Fase::Componentes, &hechos, proyecto) {
            let Some(componente) = por_componente.strip_prefix("componente:") else {
                continue;
            };
            if let Some((pagina, cuerpo)) = self.biblioteca.leer_componente(&proyecto.slug, componente)?
                && pagina.origen == Origen::Reconstruido
            {
                paginas.push((pagina, cuerpo));
            }
        }
        let estados = hechos_del_objetivo(Fase::Ficha, objetivo, &hechos, proyecto).unwrap_or_default();
        if paginas.is_empty() && estados.is_empty() {
            self.cerrar_objetivo(proyecto, objetivo.to_owned(), Vec::new())?;
            return Ok(uso_vacio());
        }

        let mut texto_paginas = String::new();
        for (pagina, cuerpo) in &paginas {
            let _ = write!(texto_paginas, "Página del componente {}:\n{}\n\n", pagina.componente, cuerpo.trim());
        }
        // Las páginas van enteras; a los hechos de estado les queda lo que sobre del tope.
        let sobra = TOPE_LOTE_CARACTERES.saturating_sub(texto_paginas.chars().count());
        let (entran, fuera) = los_que_caben(&estados, sobra);
        let mut refs = fuentes_de(&entran);
        refs.extend(paginas.iter().flat_map(|(pagina, _)| pagina.fuentes.iter().cloned()));
        let idioma = self.idioma_actual();
        let mut prompt = format!(
            "{}\n\nProyecto: {}\n\nPáginas de los componentes:\n{texto_paginas}",
            instrucciones::ficha_reconstruida(idioma),
            proyecto.nombre
        );
        if fuera > 0 {
            let _ = writeln!(prompt, "Hechos de estado anteriores que no caben y quedaron fuera: {fuera}");
        }
        let _ = write!(prompt, "\nHechos de estado:\n{}", hechos_en_texto(&entran));
        let (texto, uso) = completar_validado(
            &prompt,
            instrucciones::cierre_correccion_ficha(idioma),
            completar,
            |texto| validar_ficha(texto, &refs),
        )?;
        self.biblioteca
            .guardar_ficha(&proyecto.slug, &texto, &self.proveedor.nombre())?;
        let documento = doc_de_ficha(&proyecto.slug, &texto);
        self.indice.indexar(&documento)?;
        self.cerrar_objetivo(proyecto, objetivo.to_owned(), vec![documento.id])?;
        Ok(uso)
    }

    /// Deja el manifiesto del objetivo en `Hecho` con lo que escribió.
    pub(super) fn cerrar_objetivo(
        &self,
        proyecto: &ProyectoConfig,
        objetivo: String,
        escritos: Vec<String>,
    ) -> Result<()> {
        let manifiesto = Manifiesto {
            objetivo,
            estado: EstadoManifiesto::Hecho,
            escritos,
        };
        guardar_manifiesto(&self.datos, &proyecto.slug, &manifiesto)
    }
}

/// Los hechos que `objetivos_de_fase` reparte al `objetivo` de `fase`, si ese objetivo existe.
pub(super) fn hechos_del_objetivo<'a>(
    fase: Fase,
    objetivo: &str,
    hechos: &'a [Hecho],
    proyecto: &ProyectoConfig,
) -> Option<Vec<&'a Hecho>> {
    objetivos_de_fase(fase, hechos, proyecto)
        .into_iter()
        .find(|(nombre, _)| nombre == objetivo)
        .map(|(_, suyos)| suyos)
}

/// Los hechos más recientes de `hechos` (que vienen en orden de fecha) cuyo texto en el prompt cabe
/// en `tope` caracteres, otra vez en orden de fecha, y cuántos quedaron fuera. Siempre entra al
/// menos el más reciente: un hecho que por sí solo pasa del tope no se descarta.
fn los_que_caben<'a>(hechos: &[&'a Hecho], tope: usize) -> (Vec<&'a Hecho>, usize) {
    let mut caracteres = 0;
    let mut entran = Vec::new();
    for hecho in hechos.iter().rev() {
        caracteres += hechos_en_texto(&[*hecho]).chars().count();
        if !entran.is_empty() && caracteres > tope {
            break;
        }
        entran.push(*hecho);
    }
    entran.reverse();
    let fuera = hechos.len() - entran.len();
    (entran, fuera)
}

/// La unión de las `fuentes` de los hechos.
pub(super) fn fuentes_de(hechos: &[&Hecho]) -> HashSet<String> {
    hechos.iter().flat_map(|hecho| hecho.fuentes.iter().cloned()).collect()
}

/// Valida la respuesta del modelo para la página de un componente y devuelve el texto listo para
/// guardar: sin el bloque de código que los modelos suelen poner alrededor del Markdown, con las
/// secciones `## Qué es`, `## Estado actual` y `## Historia` en ese orden, con un máximo de
/// `LIMITE_FICHA` caracteres y con todas sus citas válidas según `refs`.
pub fn validar_pagina_componente(texto: &str, refs: &HashSet<String>) -> Result<String> {
    let texto = quitar_envoltorio_codigo(texto).trim().to_owned();
    let largo = texto.chars().count();
    ensure!(
        largo <= LIMITE_FICHA,
        "la página supera el máximo de {LIMITE_FICHA} caracteres (tiene {largo})"
    );
    // Línea (desde 0) del título de cada sección, en español o en inglés.
    let mut validado = false;
    for grupo in SECCIONES_PAGINA {
        let posiciones: Vec<Option<usize>> = grupo
            .iter()
            .map(|seccion| texto.lines().position(|linea| linea.trim_end() == *seccion))
            .collect();
        if posiciones.iter().all(Option::is_some) {
            let mut anterior = None;
            for linea in posiciones.into_iter().flatten() {
                ensure!(
                    anterior.is_none_or(|previa| previa < linea),
                    "las secciones de la página deben ir en este orden: {}",
                    grupo.join(", ")
                );
                anterior = Some(linea);
            }
            validado = true;
            break;
        }
    }
    if !validado {
        bail!(
            "la página no contiene las secciones esperadas ({})",
            SECCIONES_PAGINA[0].join(", ")
        );
    }
    validar_redaccion(&texto, refs).map_err(anyhow::Error::msg)?;
    Ok(texto)
}
