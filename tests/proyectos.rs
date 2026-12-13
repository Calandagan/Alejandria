use std::fs;
use std::path::Path;
use std::process::Command;

use alejandria::config::Config;
use alejandria::git::{self, EstadoGit};
use alejandria::proyectos::{
    EstadoIntegracion, ProyectoConfig, UbicacionConfig, cargar_proyectos,
    estado_integracion, estado_integracion_comprobada, normalizar, relativa, ruta_dentro_de,
    ubicacion_de,
};
use alejandria::secretos::Exclusiones;

fn ubicacion(ruta: &str, tipo: &str, rama: Option<&str>) -> UbicacionConfig {
    UbicacionConfig {
        ruta: ruta.to_owned(),
        tipo: tipo.to_owned(),
        rama_principal: rama.map(str::to_owned),
    }
}

fn proyecto(ubicaciones: Vec<UbicacionConfig>) -> ProyectoConfig {
    ProyectoConfig {
        nombre: "Motor de Datos".to_owned(),
        slug: "motor-de-datos".to_owned(),
        ubicaciones,
        documentos_extra: Vec::new(),
        documentos_ficha: Vec::new(),
        exclusiones: Vec::new(),
        componentes: Vec::new(),
        reconstruccion: Default::default(),
    }
}

#[test]
fn ubicacion_mas_especifica() {
    let proyectos = vec![proyecto(vec![
        ubicacion("D:/Trabajo/Motor de Datos", "carpeta", None),
        ubicacion(
            "D:/Trabajo/Motor de Datos/worktrees/atlas",
            "git",
            Some("main"),
        ),
    ])];

    let (encontrado, ubicacion) = ubicacion_de(
        &proyectos,
        r"d:\trabajo\motor de datos\worktrees\atlas\src\a.rs",
    )
    .unwrap();

    assert_eq!(encontrado.slug, "motor-de-datos");
    assert_eq!(ubicacion.tipo, "git");
    assert_eq!(
        relativa(
            ubicacion,
            r"d:\trabajo\motor de datos\worktrees\atlas\src\a.rs"
        ),
        "src/a.rs"
    );
    assert_eq!(normalizar(r"D:\Trabajo\Motor de Datos\"), "d:/trabajo/motor de datos");

    // La ruta de entrada conserva sus mayúsculas: la ubicación se reconoce igual.
    let (_, ubicacion) = ubicacion_de(
        &proyectos,
        r"D:\Trabajo\Motor de Datos\worktrees\Atlas\src\A.rs",
    )
    .unwrap();
    assert_eq!(ubicacion.tipo, "git");
    assert_eq!(
        relativa(
            ubicacion,
            r"D:\Trabajo\Motor de Datos\worktrees\Atlas\src\A.rs"
        ),
        "src/A.rs"
    );
}

#[test]
fn relativa_conserva_mayusculas() {
    let u = ubicacion("F:/Atlas", "git", Some("main"));

    assert_eq!(relativa(&u, r"F:\Atlas\src\A.rs"), "src/A.rs");
    assert_eq!(
        relativa(&u, r"f:\ATLAS\docs\Plan Maestro.md"),
        "docs/Plan Maestro.md"
    );
    assert_eq!(relativa(&u, r"F:\Atlas\"), "");
    // Una ruta fuera de la ubicación vuelve igual, solo con `/`.
    assert_eq!(relativa(&u, r"G:\Otra\Cosa\A.md"), "G:/Otra/Cosa/A.md");
    // El prefijo se compara por componentes: `Atlas2` no está dentro de `Atlas`.
    assert_eq!(relativa(&u, r"F:\Atlas2\A.md"), "F:/Atlas2/A.md");
    // Los ids siguen en minúsculas.
    assert_eq!(normalizar(r"F:\Atlas\src\A.rs"), "f:/atlas/src/a.rs");
}

#[test]
fn ruta_dentro_de_compara_por_componentes() {
    assert!(ruta_dentro_de("D:/Trabajo/demo", "D:/Trabajo/demo"));
    assert!(ruta_dentro_de(r"d:\TRABAJO\Demo\src\Lib.rs", "D:/Trabajo/demo/"));
    // `demo2` no está dentro de `demo`, aunque el texto empiece igual.
    assert!(!ruta_dentro_de("D:/Trabajo/demo2/src", "D:/Trabajo/demo"));
    assert!(!ruta_dentro_de("C:/otro", "D:/Trabajo/demo"));
    // Una ubicación vacía no se adueña de todas las rutas.
    assert!(!ruta_dentro_de("D:/Trabajo/demo", ""));
}

#[test]
fn rutas_no_ascii() {
    let proyectos = vec![proyecto(vec![ubicacion(
        "D:/Trabajo/Alejandría",
        "git",
        Some("main"),
    )])];
    let ruta = r"d:\trabajo\ALEJANDRÍA\src\Lib.rs";

    let (encontrado, ubicacion) = ubicacion_de(&proyectos, ruta).unwrap();

    assert_eq!(encontrado.slug, "motor-de-datos");
    assert_eq!(ubicacion.ruta, "D:/Trabajo/Alejandría");
    assert_eq!(relativa(ubicacion, ruta), "src/Lib.rs");
}

#[test]
fn reglas_de_integracion() {
    let u = ubicacion("D:/trabajo/motor", "git", Some("main"));
    let limpio = EstadoGit {
        rama: "main".to_owned(),
        commit: "abc123".to_owned(),
        sucios: Vec::new(),
        en_remoto: false,
    };
    let sucio = EstadoGit {
        sucios: vec!["src/a.rs".to_owned()],
        en_remoto: true,
        ..limpio.clone()
    };

    assert_eq!(
        estado_integracion(&u, None, &["src/a.rs".to_owned()]),
        EstadoIntegracion::Desconocido
    );
    assert_eq!(
        estado_integracion(&u, Some(&sucio), &["src/a.rs".to_owned()]),
        EstadoIntegracion::SoloEnCopiaDeTrabajo
    );
    assert_eq!(
        estado_integracion(&u, Some(&sucio), &[]),
        EstadoIntegracion::Desconocido
    );
    assert_eq!(
        estado_integracion(&u, Some(&EstadoGit { en_remoto: true, ..limpio.clone() }), &["src/a.rs".to_owned()]),
        EstadoIntegracion::Publicado
    );
    assert_eq!(
        estado_integracion(&u, Some(&limpio), &["src/a.rs".to_owned()]),
        EstadoIntegracion::IntegradoEnPrincipal
    );
    assert_eq!(
        estado_integracion(&u, Some(&EstadoGit { rama: "feature/x".to_owned(), ..limpio.clone() }), &["src/a.rs".to_owned()]),
        EstadoIntegracion::EnRama
    );

    // Una carpeta sin seguimiento aparece como `nuevo/`: cubre todo lo que tiene dentro.
    let con_carpeta = EstadoGit {
        sucios: vec!["nuevo/".to_owned()],
        en_remoto: true,
        ..limpio
    };
    assert_eq!(
        estado_integracion(&u, Some(&con_carpeta), &["nuevo/b.rs".to_owned()]),
        EstadoIntegracion::SoloEnCopiaDeTrabajo
    );
    assert_eq!(
        estado_integracion(&u, Some(&con_carpeta), &["Nuevo/sub/c.rs".to_owned()]),
        EstadoIntegracion::SoloEnCopiaDeTrabajo
    );
    // El prefijo es de carpeta completa, no de texto: `nuevo2/` no está dentro de `nuevo/`.
    assert_eq!(
        estado_integracion(&u, Some(&con_carpeta), &["nuevo2/b.rs".to_owned()]),
        EstadoIntegracion::Publicado
    );
}

#[test]
fn estado_de_integracion_es_el_del_modelo() {
    // Las Tasks 7 y 8 guardan este valor en `Ubicacion.integracion`: debe ser un solo tipo.
    let u = ubicacion("D:/trabajo/motor", "git", Some("main"));
    let estado: alejandria::modelo::EstadoIntegracion = estado_integracion(&u, None, &[]);
    let copia = estado;

    assert_eq!(estado, copia);
    assert_eq!(estado, alejandria::modelo::EstadoIntegracion::Desconocido);
}

#[test]
fn ruta_declarada_sin_equivalente_en_git_no_se_marca_publicada() {
    let u = ubicacion("D:/trabajo/motor", "git", Some("main"));
    let publicado = EstadoGit {
        rama: "main".into(),
        commit: "abc123".into(),
        sucios: vec![],
        en_remoto: true,
    };

    assert_eq!(
        estado_integracion_comprobada(
            &u,
            Some(&publicado),
            &["fantasma.rs".into()],
            &["src/a.rs".into()],
        ),
        EstadoIntegracion::Desconocido,
    );
    assert_eq!(
        estado_integracion_comprobada(
            &u,
            Some(&publicado),
            &["src/a.rs".into()],
            &["src/a.rs".into()],
        ),
        EstadoIntegracion::Publicado,
    );
}

#[test]
fn carga_proyectos_toml() {
    let temporal = tempfile::tempdir().unwrap();
    let carpeta = temporal.path().join("motor-de-datos");
    fs::create_dir_all(&carpeta).unwrap();
    fs::write(
        carpeta.join("proyecto.toml"),
        r#"
nombre = "Motor de Datos"
slug = "motor-de-datos"
documentos_extra = ["docs/guia.md"]
documentos_ficha = ["FICHA.md"]
exclusiones = ["runtime/**"]
componentes = ["Panel"]

[[ubicaciones]]
ruta = "D:/Trabajo/Motor de Datos"
tipo = "carpeta"
"#,
    )
    .unwrap();

    let proyectos = cargar_proyectos(temporal.path()).unwrap();

    assert_eq!(proyectos.len(), 1);
    assert_eq!(proyectos[0].nombre, "Motor de Datos");
    assert_eq!(proyectos[0].documentos_extra, ["docs/guia.md"]);
    assert_eq!(proyectos[0].ubicaciones[0].tipo, "carpeta");
}

#[test]
fn proyecto_invalido_no_impide_cargar_los_demas() {
    let temporal = tempfile::tempdir().unwrap();
    let escribir = |carpeta: &str, contenido: &str| {
        let ruta = temporal.path().join(carpeta);
        fs::create_dir_all(&ruta).unwrap();
        fs::write(ruta.join("proyecto.toml"), contenido).unwrap();
    };
    escribir("a-roto", "nombre = \"Roto\"\nslug = [esto no es toml");
    escribir(
        "b-bueno",
        "nombre = \"Bueno\"\nslug = \"b-bueno\"\n[[ubicaciones]]\nruta = \"D:/x\"\ntipo = \"carpeta\"\n",
    );
    // La carpeta no coincide con el slug.
    escribir("c-distinto", "nombre = \"Distinto\"\nslug = \"otro\"\n");
    // Faltan campos obligatorios.
    escribir("d-incompleto", "slug = \"d-incompleto\"\n");
    escribir(
        "e-bueno",
        "nombre = \"Otro bueno\"\nslug = \"e-bueno\"\n",
    );

    let proyectos = cargar_proyectos(temporal.path()).unwrap();

    let slugs: Vec<&str> = proyectos.iter().map(|p| p.slug.as_str()).collect();
    assert_eq!(slugs, ["b-bueno", "e-bueno"]);
}

#[test]
fn git_estado_real() {
    let temporal = tempfile::tempdir().unwrap();
    git_temporal(temporal.path(), &["init", "-b", "main"]);
    git_temporal(temporal.path(), &["config", "user.name", "Prueba"]);
    git_temporal(temporal.path(), &["config", "user.email", "prueba@example.invalid"]);
    let archivo = temporal.path().join("archivo con ñ.txt");
    fs::write(&archivo, "línea original\n").unwrap();
    git_temporal(temporal.path(), &["add", "--", "archivo con ñ.txt"]);
    git_temporal(temporal.path(), &["commit", "-m", "base"]);
    fs::write(&archivo, "línea modificada\n").unwrap();

    let estado = git::estado(temporal.path()).unwrap();
    let sucio = estado.sucios.iter().any(|ruta| ruta == "archivo con ñ.txt");
    let diff = git::diff(temporal.path(), &["archivo con ñ.txt".to_owned()]).unwrap();

    assert!(!estado.rama.is_empty());
    assert!(sucio, "archivos sucios: {:?}", estado.sucios);
    assert!(!estado.en_remoto);
    assert!(diff.contains("línea modificada"));
}

#[test]
fn git_estado_ve_archivos_nuevos_en_carpetas_nuevas() {
    let temporal = repo_con_commit(&[("base.txt", "base\n")]);
    fs::create_dir_all(temporal.path().join("nuevo")).unwrap();
    fs::write(temporal.path().join("nuevo/b.rs"), "fn b() {}\n").unwrap();

    let estado = git::estado(temporal.path()).unwrap();
    let u = ubicacion("D:/trabajo/motor", "git", Some("main"));

    // Sin `--untracked-files=all`, git avisaría solo de `nuevo/`.
    assert!(
        estado.sucios.iter().any(|ruta| ruta == "nuevo/b.rs"),
        "archivos sucios: {:?}",
        estado.sucios
    );
    assert_eq!(
        estado_integracion(&u, Some(&estado), &["nuevo/b.rs".to_owned()]),
        EstadoIntegracion::SoloEnCopiaDeTrabajo
    );
}

#[test]
fn git_diff_no_interpreta_comodines() {
    let temporal = repo_con_commit(&[("a.txt", "original\n"), ("[a].txt", "otro\n")]);
    fs::write(temporal.path().join("a.txt"), "modificado\n").unwrap();

    // Las rutas vienen de registros de agentes: se toman al pie de la letra.
    let literal = git::diff(temporal.path(), &["[a].txt".to_owned()]).unwrap();
    let normal = git::diff(temporal.path(), &["a.txt".to_owned()]).unwrap();

    assert!(literal.is_empty(), "el comodín coincidió con a.txt: {literal}");
    assert!(normal.contains("modificado"));
}

#[test]
fn git_no_escribe_en_el_repositorio() {
    let temporal = repo_con_commit(&[("a.txt", "hola\n")]);
    // Mismo contenido pero otra fecha: git querría refrescar el índice (y tomar `index.lock`,
    // que le estorbaría al usuario si está trabajando en ese repo).
    let archivo = temporal.path().join("a.txt");
    fs::write(&archivo, "hola\n").unwrap();
    fs::File::options()
        .write(true)
        .open(&archivo)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(86_400))
        .unwrap();
    let indice = temporal.path().join(".git/index");
    let antes = fs::read(&indice).unwrap();

    git::estado(temporal.path()).unwrap();
    git::diff(temporal.path(), &["a.txt".to_owned()]).unwrap();
    git::archivos(temporal.path()).unwrap();

    assert!(fs::read(&indice).unwrap() == antes, "git reescribió el índice");
    assert!(!temporal.path().join(".git/index.lock").exists());
}

#[test]
fn git_archivos_respeta_gitignore() {
    let temporal = repo_con_commit(&[("seguido.md", "seguido\n")]);
    fs::write(temporal.path().join(".gitignore"), "ignorada/\n").unwrap();
    fs::create_dir_all(temporal.path().join("docs")).unwrap();
    fs::create_dir_all(temporal.path().join("ignorada")).unwrap();
    fs::write(temporal.path().join("docs/a.md"), "a\n").unwrap();
    fs::write(temporal.path().join("ignorada/b.md"), "b\n").unwrap();
    fs::write(temporal.path().join("README.txt"), "leeme\n").unwrap();

    let archivos = git::archivos(temporal.path()).unwrap();

    for esperado in ["seguido.md", "docs/a.md", "README.txt"] {
        assert!(archivos.iter().any(|a| a == esperado), "{esperado} en {archivos:?}");
    }
    assert!(
        !archivos.iter().any(|a| a.starts_with("ignorada")),
        "{archivos:?}"
    );
}

#[test]
fn git_archivos_no_entra_en_repos_anidados() {
    let temporal = repo_con_commit(&[("base.md", "base\n")]);
    let anidado = temporal.path().join("anidado");
    fs::create_dir_all(&anidado).unwrap();
    git_temporal(&anidado, &["init", "-b", "main"]);
    fs::write(anidado.join("b.md"), "b\n").unwrap();
    fs::write(temporal.path().join("c.md"), "c\n").unwrap();

    let archivos = git::archivos(temporal.path()).unwrap();

    assert!(archivos.iter().any(|a| a == "c.md"), "{archivos:?}");
    assert!(
        !archivos.iter().any(|a| a.starts_with("anidado")),
        "{archivos:?}"
    );
}

#[test]
fn exclusiones_del_repo_cubren_entornos_virtuales() {
    let ruta = Path::new(env!("CARGO_MANIFEST_DIR")).join("alejandria.example.toml");
    let config = Config::cargar(&ruta).unwrap();
    let exclusiones =
        Exclusiones::desde(&config.exclusiones.patrones, Path::new("C:/Users/X")).unwrap();

    for excluida in [
        "F:/Atlas/.venv/Lib/a.md",
        "F:/Atlas/.venv-build/Lib/a.md",
        "F:/Atlas/.venv-capture/Lib/a.md",
        "F:/Atlas/entorno/Lib/site-packages/paquete/LEEME.md",
        "F:/Atlas/node_modules/x/README.md",
    ] {
        assert!(exclusiones.excluida(Path::new(excluida)), "{excluida}");
    }
    assert!(!exclusiones.excluida(Path::new("F:/Atlas/docs/plan.md")));
    // La carpeta se descarta entera, sin entrar: la prueba del vigilante usa un hijo ficticio.
    assert!(exclusiones.excluida(Path::new("F:/Atlas/.venv-build/__alejandria__")));
}

#[test]
fn git_archivos_falla_fuera_de_un_repositorio() {
    let temporal = tempfile::tempdir().unwrap();
    // Un `.git` que apunta a la nada: git falla aunque haya un repo más arriba.
    fs::write(temporal.path().join(".git"), "gitdir: no-existe\n").unwrap();

    assert!(git::archivos(temporal.path()).is_err());
}

#[test]
fn config_del_repo_carga() {
    let ruta = Path::new(env!("CARGO_MANIFEST_DIR")).join("alejandria.example.toml");
    let config = Config::cargar(&ruta).unwrap();
    let hogar = Path::new("C:/Users/X");
    let resuelta = config.resolver(Path::new("C:/repo"), hogar, "~/.codex/sessions");

    // El ejemplo trae una dirección local con un puerto concreto para el servidor real; esta
    // prueba no abre ningún servidor, así que no fija el número: basta el host local y un puerto
    // válido distinto de cero.
    let (host_ejemplo, puerto_ejemplo) = config
        .servidor
        .direccion
        .rsplit_once(':')
        .expect("la dirección del ejemplo debe traer puerto");
    assert_eq!(host_ejemplo, "127.0.0.1");
    assert!(
        puerto_ejemplo.parse::<u16>().is_ok_and(|puerto| puerto > 0),
        "puerto del ejemplo no válido: {puerto_ejemplo}"
    );
    assert_eq!(resuelta.to_string_lossy().replace('\\', "/"), "C:/Users/X/.codex/sessions");
    assert!(config
        .resolver(Path::new("repo"), hogar, "datos")
        .is_absolute());
}

/// Repositorio temporal con un commit que contiene los archivos dados.
fn repo_con_commit(archivos: &[(&str, &str)]) -> tempfile::TempDir {
    let temporal = tempfile::tempdir().unwrap();
    git_temporal(temporal.path(), &["init", "-b", "main"]);
    git_temporal(temporal.path(), &["config", "user.name", "Prueba"]);
    git_temporal(temporal.path(), &["config", "user.email", "prueba@example.invalid"]);
    for (nombre, contenido) in archivos {
        fs::write(temporal.path().join(nombre), contenido).unwrap();
    }
    git_temporal(temporal.path(), &["add", "--all"]);
    git_temporal(temporal.path(), &["commit", "-m", "base"]);
    temporal
}

fn git_temporal(carpeta: &Path, argumentos: &[&str]) {
    let salida = Command::new("git")
        .arg("-C")
        .arg(carpeta)
        .args(argumentos)
        .output()
        .unwrap();
    assert!(salida.status.success(), "git {argumentos:?}: {}", String::from_utf8_lossy(&salida.stderr));
}

#[test]
fn ruta_dentro_de_resuelve_puntos_prefijo_largo_y_raiz_posix() {
    assert!(!ruta_dentro_de("D:/Trabajo/demo/../otro", "D:/Trabajo/demo"));
    assert!(ruta_dentro_de("D:/Trabajo/demo/sub/../src/lib.rs", "D:/Trabajo/demo"));
    assert!(ruta_dentro_de(r"\\?\D:\Trabajo\demo\src\lib.rs", "D:/Trabajo/demo"));
    assert!(ruta_dentro_de(r"\\?\UNC\Servidor\Recurso\demo\a.rs", "//servidor/recurso/demo"));
    assert!(!ruta_dentro_de("home/user/demo", "/home/user/demo"));
    assert!(ruta_dentro_de("/home/user/demo/src/lib.rs", "/home/user/demo"));
    assert!(!ruta_dentro_de("/home/user/demo/../otro", "/home/user/demo"));
}
