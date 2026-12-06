use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Agente {
    pub herramienta: String,
    pub modelo: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EstadoIntegracion {
    SoloEnCopiaDeTrabajo,
    EnRama,
    IntegradoEnPrincipal,
    Publicado,
    Desconocido,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Ubicacion {
    pub carpeta: String,
    pub rama: Option<String>,
    pub commit: Option<String>,
    pub integracion: EstadoIntegracion,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ResultadoPrueba {
    Paso,
    Fallo,
    NoConcluyente,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Prueba {
    pub que: String,
    pub donde: String,
    pub resultado: ResultadoPrueba,
    pub evidencia: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Verificacion {
    pub estado: String,
    pub pruebas: Vec<Prueba>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Origen {
    Acta,
    SinActa,
    Reconstruido,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FuenteArchivo {
    Conversacion,
    Git,
    Declarado,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ArchivoTocado {
    pub ruta: String,
    pub fuente: FuenteArchivo,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Acta {
    pub id: String,
    pub proyecto: String,
    pub fecha: DateTime<Utc>,
    pub agente: Agente,
    pub cliente_mcp: String,
    pub carpeta: String,
    pub que_hice: String,
    pub por_que: String,
    pub verificacion_declarada: String,
    pub pendiente: String,
    pub archivos_declarados: Vec<String>,
    pub ideas: String,
    pub sesion: Option<String>,
    pub ubicacion: Ubicacion,
    /// Rutas declaradas que Git vio con cambios sin commit al registrar el acta.
    pub archivos_git: Vec<String>,
    #[serde(default)]
    pub archivos_sin_commit: u32,
    pub secretos_eliminados: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Cambio {
    pub id: String,
    pub acta_id: Option<String>,
    pub proyecto: String,
    pub fecha: DateTime<Utc>,
    pub agente: Agente,
    pub titulo: String,
    pub componentes: Vec<String>,
    pub ubicacion: Ubicacion,
    pub archivos: Vec<ArchivoTocado>,
    pub commits: Vec<String>,
    pub verificacion: Verificacion,
    pub pendiente: String,
    pub origen: Origen,
    pub fuentes: Vec<String>,
    #[serde(default)]
    pub conversacion_no_identificada: bool,
    #[serde(default)]
    pub conversacion_pudo_quedar_incompleta: bool,
}

pub fn nuevo_id(prefijo: char, ahora: DateTime<Utc>) -> String {
    format!("{prefijo}-{}-{:04x}", ahora.format("%Y%m%d-%H%M%S"), fastrand::u16(..))
}

pub fn id_cambio_de_acta(acta_id: &str) -> String {
    acta_id.replacen("A-", "C-", 1)
}
