//! Instrucciones para el modelo en español e inglés. Lo que no se puede pedir (el resultado
//! de las pruebas, los archivos, la autoría) ya viene calculado y el notario lo comprueba.

use crate::config::Idioma;

pub const ACTA: &str = "Responde solo con un JSON, sin bloque de código ni texto adicional: {\"titulo\":\"...\",\"cuerpo\":\"...\",\"componentes\":[...]}. El título ocupa una sola línea, mide como máximo 120 caracteres y no lleva marcas de cita. Cita cada párrafo y cada ítem de lista del cuerpo con [fuente: referencia] o marca (deducción). No uses bloques de código cercados en el cuerpo. Cada cita lleva una sola referencia ([fuente: X]); si hacen falta dos, escribe dos citas. Usa únicamente las referencias y componentes recibidos. No inventes archivos, pruebas ni autores. La autoría y la verificación ya vienen dadas: no las cambies.";
pub const ACTA_EN: &str = "Write the change entry text in English. Reply only with a JSON object, no code fence or extra text: {\"titulo\":\"...\",\"cuerpo\":\"...\",\"componentes\":[...]}. Keep the JSON keys exact (`titulo`, `cuerpo`, `componentes`). The title fits on one line, is at most 120 characters long, and contains no citation markers. Cite every paragraph and every list item in `cuerpo` with [source: reference] or mark `(inference)`. Do not use fenced code blocks in `cuerpo`. Each citation holds a single reference ([source: X]); if two are needed, write two separate citations. Use only the received references and component names. Do not invent files, test runs, or authors. Authorship and test verification are computed separately: do not change them.";

pub const FICHA: &str = "Redacta una ficha breve en Markdown con las secciones Qué es, Componentes y Estado y reglas clave, y devuélvela sin bloque de código ni texto adicional. No uses bloques de código cercados. La ficha mide como máximo 4000 caracteres. Cita cada párrafo y cada ítem de lista con [fuente: doc:...] o marca (deducción). La cita copia literalmente el campo referencia de cada documento recibido, tal como viene (por ejemplo [fuente: doc:...]), y lleva una sola referencia; si hacen falta dos, escribe dos citas. Usa solo los documentos recibidos y no inventes archivos, pruebas ni autores. La autoría y la verificación ya vienen dadas: no las cambies.";
pub const FICHA_EN: &str = "Write a concise project card in English Markdown with the sections `## What it is`, `## Components`, and `## Current state and key rules`, and return it without any code fence or extra prose. Do not use fenced code blocks. The card is at most 4000 characters long. Cite every paragraph and list item with [source: doc:...] or `(inference)`. Copy the literal reference string received for each document (for example [source: doc:...]) with a single reference per citation; write two citations if two are needed. Use only the received documents and do not invent files, test runs, or authors. Authorship and verification are handled separately: do not alter them.";

pub const LECTURA: &str = "Lee el material del lote y extrae los hechos del proyecto. Responde solo con un JSON, sin bloque de código ni texto adicional: {\"hechos\":[{\"fecha\":\"AAAA-MM-DD\",\"tipo\":\"cambio|idea|decision|estado\",\"titulo\":\"...\",\"texto\":\"... [fuente: X]\",\"componentes\":[...],\"estado_idea\":\"hecha|a_medias|abandonada|enterrada\"|null,\"estado_decision\":\"vigente|descartada\"|null}]}. Cada hecho es una afirmación breve sobre el proyecto: un cambio que se hizo, una idea, una decisión o el estado de algo. Un plan, diseño, propuesta o mejora que la fuente describe como no implementado, pendiente, a medias, descartado o abandonado genera además un hecho de tipo idea, con su estado_idea, aunque el mismo tema también genere hechos estado o decision: una idea es algo hecho, a medias, abandonado o enterrado. Devuelve entre 1 y 80 hechos. La fecha es la del material que respalda el hecho. El título ocupa una sola línea, mide como máximo 120 caracteres y no lleva marcas de cita. Cita cada párrafo del texto con [fuente: referencia]: de cada línea «referencia: ...» del material, copia el identificador que sigue a «referencia:», sin lo que va después de «·». Cada cita lleva una sola referencia y cada hecho cita al menos una. Cada [fuente: …] apunta al mensaje o documento exacto que contiene lo afirmado; si la afirmación junta datos de varios mensajes, cita todos esos mensajes. No uses bloques de código cercados en el texto. Los componentes salen solo de la lista recibida; si ninguno aplica, deja la lista vacía. estado_idea es obligatorio en las ideas y estado_decision en las decisiones; en los demás tipos van en null. Usa únicamente las referencias del material. No inventes hechos, fechas, archivos ni autores.";
pub const LECTURA_EN: &str = "Read the batch material and extract project facts written in English. Reply only with a JSON object, no code fence or extra text: {\"hechos\":[{\"fecha\":\"YYYY-MM-DD\",\"tipo\":\"cambio|idea|decision|estado\",\"titulo\":\"...\",\"texto\":\"... [source: X]\",\"componentes\":[...],\"estado_idea\":\"hecha|a_medias|abandonada|enterrada\"|null,\"estado_decision\":\"vigente|descartada\"|null}]}. Keep all JSON key names and enum strings exact (`hechos`, `fecha`, `tipo`, `cambio`, `idea`, `decision`, `estado`, `titulo`, `texto`, `componentes`, `estado_idea`, `hecha`, `a_medias`, `abandonada`, `enterrada`, `estado_decision`, `vigente`, `descartada`). Each fact is a short statement about the project. A plan, design, proposal, or improvement described as unimplemented, pending, half-done, discarded, or abandoned also produces a fact with `tipo=\"idea\"` and its `estado_idea`. Return between 1 and 80 facts. `fecha` comes from the supporting source. `titulo` fits on one line, at most 120 characters, without citation markers. Cite every paragraph in `texto` with [source: reference], copying the exact identifier after `referencia:` (before `·`), one reference per citation, at least one citation per fact. Do not use fenced code blocks. `componentes` must come only from the provided list (or empty). `estado_idea` is required for `idea` and `estado_decision` for `decision`, otherwise null. Use only provided references; never invent facts, dates, files, or authors.";

pub const COMPONENTE: &str = "Redacta la página de un componente del proyecto en Markdown, con las secciones ## Qué es, ## Estado actual y ## Historia, en ese orden, y devuélvela sin bloque de código ni texto adicional. Qué es explica para qué sirve el componente; Estado actual dice cómo está hoy; Historia ordena sus cambios, ideas y decisiones por fecha. No uses bloques de código cercados. La página mide como máximo 4000 caracteres. Cita cada párrafo y cada ítem de lista con [fuente: referencia] o marca (deducción). La cita copia literalmente la referencia que aparece en el [fuente: ...] de cada hecho recibido, tal como viene, y lleva una sola referencia; si hacen falta dos, escribe dos citas. Usa solo los hechos recibidos y no inventes archivos, pruebas ni autores. La autoría y la verificación ya vienen dadas: no las cambies.";
pub const COMPONENTE_EN: &str = "Write a project component page in English Markdown with the exact sections `## What it is`, `## Current state`, and `## History` in that order, returning it without any code fence or extra prose. `## What it is` explains what the component does; `## Current state` describes how it stands today; `## History` orders its changes, ideas, and decisions chronologically. Do not use fenced code blocks. The page is at most 4000 characters long. Cite every paragraph and list item with [source: reference] or `(inference)`, copying the literal reference from the received facts (one reference per citation; write two citations if needed). Use only the received facts and do not invent files, test runs, or authors.";

pub const ACTUALIZAR_COMPONENTE: &str = "Actualiza la página de un componente del proyecto con los cambios nuevos y devuélvela completa, en Markdown, con las secciones ## Qué es, ## Estado actual y ## Historia, en ese orden, sin bloque de código ni texto adicional. Conserva de la página actual lo que sigue siendo cierto; ajusta Estado actual si los cambios nuevos lo modifican y suma los cambios nuevos a la Historia, ordenada por fecha. No uses bloques de código cercados. La página mide como máximo 4000 caracteres. Cita cada párrafo y cada ítem de lista con [fuente: referencia] o marca (deducción). La cita copia literalmente una referencia que aparece en un [fuente: ...] de la página actual, el campo referencia de un cambio nuevo o una referencia que aparece en un [fuente: ...] del texto de ese cambio, tal como viene, y lleva una sola referencia; si hacen falta dos, escribe dos citas. Usa solo la página y los cambios recibidos y no inventes archivos, pruebas ni autores. La autoría y la verificación ya vienen dadas: no las cambies.";
pub const ACTUALIZAR_COMPONENTE_EN: &str = "Update a project component page in English Markdown with the new changes and return the full page with `## What it is`, `## Current state`, and `## History` in that exact order, without any code fence or extra text. Preserve what remains true from the existing page, update `## Current state` when needed, and append the new changes to `## History` in date order. Do not use fenced code blocks. Max length 4000 characters. Cite every paragraph and list item with [source: reference] or `(inference)` using only references from the existing page or the new changes, one reference per citation. Do not invent files, test runs, or authors.";

pub const FICHA_RECONSTRUIDA: &str = "Redacta la ficha breve del proyecto en Markdown a partir de las páginas de sus componentes y de los hechos de estado, con las secciones ## Qué es, ## Componentes y ## Estado y reglas clave, y devuélvela sin bloque de código ni texto adicional. No uses bloques de código cercados. La ficha mide como máximo 4000 caracteres. Cita cada párrafo y cada ítem de lista con [fuente: referencia] o marca (deducción). La cita copia literalmente una referencia que aparece en un [fuente: ...] de las páginas o de los hechos recibidos, tal como viene, y lleva una sola referencia; si hacen falta dos, escribe dos citas. Usa solo las páginas y los hechos recibidos y no inventes archivos, pruebas ni autores. La autoría y la verificación ya vienen dadas: no las cambies.";
pub const FICHA_RECONSTRUIDA_EN: &str = "Write the concise project card in English Markdown from the component pages and state facts, with `## What it is`, `## Components`, and `## Current state and key rules`, returning it without any code fence or extra text. Do not use fenced code blocks. Max length 4000 characters. Cite every paragraph and list item with [source: reference] or `(inference)`, copying the literal references from the received component pages or state facts, one reference per citation. Use only the provided pages and facts and do not invent files, test runs, or authors.";

pub const LINEA: &str = "Agrupa en cambios los hechos de tipo cambio de un mes del proyecto. Responde solo con un JSON, sin bloque de código ni texto adicional: {\"cambios\":[{\"fecha\":\"AAAA-MM-DD\",\"titulo\":\"...\",\"texto\":\"... [fuente: X]\",\"componentes\":[...],\"pendiente\":\"...\"}]}. Cada cambio reúne los hechos relacionados: el mismo trabajo, el mismo arreglo o la misma función. Devuelve entre 1 y 60 cambios. La fecha de cada cambio cae dentro del mes indicado y es la de sus hechos. El título ocupa una sola línea, mide como máximo 120 caracteres y no lleva marcas de cita. Cita cada párrafo y cada ítem de lista del texto con [fuente: referencia] o marca (deducción); cada cambio cita al menos una referencia. La cita copia literalmente la referencia que aparece en el [fuente: ...] de cada hecho recibido, tal como viene, y lleva una sola referencia; si hacen falta dos, escribe dos citas. No uses bloques de código cercados. Los componentes salen solo de la lista recibida; si ninguno aplica, deja la lista vacía. pendiente dice lo que quedó por hacer, citado igual que el texto, o va vacío. Usa solo los hechos recibidos y no inventes hechos, fechas, archivos, pruebas ni autores. La autoría, los archivos, los commits y la verificación se calculan aparte: no los escribas.";
pub const LINEA_EN: &str = "Group a project month's `cambio` facts into change entries written in English. Reply only with a JSON object, no code fence or extra text: {\"cambios\":[{\"fecha\":\"YYYY-MM-DD\",\"titulo\":\"...\",\"texto\":\"... [source: X]\",\"componentes\":[...],\"pendiente\":\"...\"}]}. Keep the JSON keys exact (`cambios`, `fecha`, `titulo`, `texto`, `componentes`, `pendiente`). Return between 1 and 60 entries. Each date must fall within the target month and come from its facts. `titulo` fits on one line, max 120 characters, no citation markers. Cite every paragraph and list item in `texto` (and non-empty `pendiente`) with [source: reference] or `(inference)`, copying the exact reference strings, one reference per citation; each change must include at least one citation. No fenced code blocks. `componentes` come only from the given list. Never invent facts, dates, files, tests, or authors.";

pub const IDEAS: &str = "Agrupa en ideas los hechos de tipo idea de un grupo del proyecto. Responde solo con un JSON, sin bloque de código ni texto adicional: {\"ideas\":[{\"titulo\":\"...\",\"estado\":\"hecha|a_medias|abandonada|enterrada\",\"componentes\":[...],\"fecha\":\"AAAA-MM-DD\",\"que_es\":\"... [fuente: X]\",\"por_que_se_detuvo\":\"... [fuente: X]\",\"que_falta\":\"... [fuente: X]\"}]}. Une las ideas repetidas: varios hechos sobre la misma idea dan una sola idea, y cada idea lleva un título distinto del de las demás. Devuelve entre 1 y 80 ideas. estado dice cómo quedó la idea: hecha si se llevó a cabo, a_medias si se empezó y sigue pendiente, abandonada si se descartó a propósito y enterrada si solo quedó mencionada y nadie la retomó. La fecha es la del primer hecho de la idea. El título ocupa una sola línea, mide como máximo 120 caracteres y no lleva marcas de cita. que_es explica la idea, por_que_se_detuvo cuenta por qué quedó sin terminar y que_falta dice lo que haría falta para retomarla; si la idea está hecha, que_falta puede decir Nada. con su cita. Cita cada párrafo y cada ítem de lista de esos tres textos con [fuente: referencia] o marca (deducción); cada texto cita al menos una referencia. La cita copia literalmente la referencia que aparece en el [fuente: ...] de cada hecho recibido, tal como viene, y lleva una sola referencia; si hacen falta dos, escribe dos citas. No uses bloques de código cercados. Los componentes salen solo de la lista recibida; si ninguno aplica, deja la lista vacía. Usa solo los hechos recibidos y no inventes hechos, fechas, archivos ni autores.";
pub const IDEAS_EN: &str = "Group a project group's `idea` facts into consolidated ideas written in English. Reply only with a JSON object, no code fence or extra text: {\"ideas\":[{\"titulo\":\"...\",\"estado\":\"hecha|a_medias|abandonada|enterrada\",\"componentes\":[...],\"fecha\":\"YYYY-MM-DD\",\"que_es\":\"... [source: X]\",\"por_que_se_detuvo\":\"... [source: X]\",\"que_falta\":\"... [source: X]\"}]}. Keep all JSON keys and `estado` values exact (`ideas`, `titulo`, `estado`, `hecha`, `a_medias`, `abandonada`, `enterrada`, `componentes`, `fecha`, `que_es`, `por_que_se_detuvo`, `que_falta`). Deduplicate repeated ideas and ensure distinct titles. Return between 1 and 80 ideas. `fecha` is the earliest fact date. `titulo` fits on one line, max 120 characters, no citation markers. Cite every paragraph and list item in `que_es`, `por_que_se_detuvo`, and `que_falta` with [source: reference] or `(inference)`, at least one citation per field. No fenced code blocks. `componentes` must come only from the provided list. Never invent facts, dates, files, or authors.";

pub const DECISIONES: &str = "Agrupa en decisiones los hechos de tipo decisión de un grupo del proyecto. Responde solo con un JSON, sin bloque de código ni texto adicional: {\"decisiones\":[{\"titulo\":\"...\",\"estado\":\"vigente|descartada\",\"componentes\":[...],\"fecha\":\"AAAA-MM-DD\",\"texto\":\"... [fuente: X]\"}]}. Une las decisiones repetidas: varios hechos sobre la misma decisión dan una sola decisión, y cada decisión lleva un título distinto del de las demás. Devuelve entre 1 y 80 decisiones. estado es vigente si la decisión sigue en pie y descartada si se revirtió o se reemplazó. La fecha es la del primer hecho de la decisión. El título ocupa una sola línea, mide como máximo 120 caracteres y no lleva marcas de cita. texto explica qué se decidió y por qué. Cita cada párrafo y cada ítem de lista del texto con [fuente: referencia] o marca (deducción); cada decisión cita al menos una referencia. La cita copia literalmente la referencia que aparece en el [fuente: ...] de cada hecho recibido, tal como viene, y lleva una sola referencia; si hacen falta dos, escribe dos citas. No uses bloques de código cercados. Los componentes salen solo de la lista recibida; si ninguno aplica, deja la lista vacía. Usa solo los hechos recibidos y no inventes hechos, fechas, archivos ni autores.";
pub const DECISIONES_EN: &str = "Group a project group's `decision` facts into consolidated decisions written in English. Reply only with a JSON object, no code fence or extra text: {\"decisiones\":[{\"titulo\":\"...\",\"estado\":\"vigente|descartada\",\"componentes\":[...],\"fecha\":\"YYYY-MM-DD\",\"texto\":\"... [source: X]\"}]}. Keep all JSON keys and `estado` values exact (`decisiones`, `titulo`, `estado`, `vigente`, `descartada`, `componentes`, `fecha`, `texto`). Deduplicate repeated decisions with distinct titles. Return between 1 and 80 decisions. `fecha` is the earliest fact date. `titulo` fits on one line, max 120 characters, no citation markers. Cite every paragraph and list item in `texto` with [source: reference] or `(inference)`, at least one citation per decision. No fenced code blocks. `componentes` must come only from the provided list. Never invent facts, dates, files, or authors.";

pub fn acta(idioma: Idioma) -> &'static str {
    match idioma {
        Idioma::Es => ACTA,
        Idioma::En => ACTA_EN,
    }
}

pub fn ficha(idioma: Idioma) -> &'static str {
    match idioma {
        Idioma::Es => FICHA,
        Idioma::En => FICHA_EN,
    }
}

pub fn lectura(idioma: Idioma) -> &'static str {
    match idioma {
        Idioma::Es => LECTURA,
        Idioma::En => LECTURA_EN,
    }
}

pub fn componente(idioma: Idioma) -> &'static str {
    match idioma {
        Idioma::Es => COMPONENTE,
        Idioma::En => COMPONENTE_EN,
    }
}

pub fn actualizar_componente(idioma: Idioma) -> &'static str {
    match idioma {
        Idioma::Es => ACTUALIZAR_COMPONENTE,
        Idioma::En => ACTUALIZAR_COMPONENTE_EN,
    }
}

pub fn ficha_reconstruida(idioma: Idioma) -> &'static str {
    match idioma {
        Idioma::Es => FICHA_RECONSTRUIDA,
        Idioma::En => FICHA_RECONSTRUIDA_EN,
    }
}

pub fn linea(idioma: Idioma) -> &'static str {
    match idioma {
        Idioma::Es => LINEA,
        Idioma::En => LINEA_EN,
    }
}

pub fn ideas(idioma: Idioma) -> &'static str {
    match idioma {
        Idioma::Es => IDEAS,
        Idioma::En => IDEAS_EN,
    }
}

pub fn decisiones(idioma: Idioma) -> &'static str {
    match idioma {
        Idioma::Es => DECISIONES,
        Idioma::En => DECISIONES_EN,
    }
}

pub fn cierre_correccion_cambio(idioma: Idioma) -> &'static str {
    match idioma {
        Idioma::Es => "Corrígela y devuelve solo el JSON solicitado, sin bloque de código.",
        Idioma::En => "Fix it and return only the requested JSON object, without any code fence.",
    }
}

pub fn cierre_correccion_ficha(idioma: Idioma) -> &'static str {
    match idioma {
        Idioma::Es => {
            "Corrígela y devuelve solo la ficha en Markdown, sin bloque de código ni texto adicional."
        }
        Idioma::En => {
            "Fix it and return only the Markdown card, without any code fence or extra prose."
        }
    }
}

pub fn cierre_correccion_pagina(idioma: Idioma) -> &'static str {
    match idioma {
        Idioma::Es => {
            "Corrígela y devuelve solo la página en Markdown, sin bloque de código ni texto adicional."
        }
        Idioma::En => {
            "Fix it and return only the Markdown component page, without any code fence or extra prose."
        }
    }
}
