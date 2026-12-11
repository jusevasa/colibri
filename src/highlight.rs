//! Resaltado de sintaxis con tree-sitter para el panel de cambios.
//!
//! De un texto entero y su lengua da, por línea, tramos `(inicio, fin, clase)` en bytes
//! dentro de la línea. Se resalta el archivo entero (no solo las líneas del diff) para que
//! un comentario de bloque o una cadena de varias líneas que empieza fuera de lo visible
//! salga con su color. Las configuraciones de cada gramática (consultas compiladas) se
//! construyen la primera vez que se piden y se comparten entre hilos.

use std::cell::RefCell;
use std::sync::OnceLock;

use tree_sitter::Language;
use tree_sitter_highlight::{HighlightConfiguration, HighlightEvent, Highlighter};

/// Clase de un tramo resaltado; cada una va a un color de la paleta ANSI del tema.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Keyword,
    String,
    Comment,
    Function,
    Type,
    Constant,
    Property,
    Heading,
}

impl Class {
    /// Índice en `pal.ansi`.
    pub fn ansi(self) -> u8 {
        match self {
            Class::Keyword => 5,
            Class::String => 2,
            Class::Comment => 8,
            Class::Function => 4,
            Class::Type => 3,
            Class::Constant | Class::Property => 6,
            Class::Heading => 4,
        }
    }
}

/// Tramo de una línea: bytes `start..end` dentro de la línea (sin el salto).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
    pub class: Class,
}

/// Los tramos de un texto, por línea, en una sola lista: `spans` de todas las líneas seguidas
/// y `starts[i]` el primero de la línea `i`. Un `Vec` por línea eran ~80.000 asignaciones en
/// el repo de 20.000 líneas cambiadas (ver «Resaltado» en `AGENTS.md`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Spans {
    spans: Vec<Span>,
    starts: Vec<u32>,
}

impl Spans {
    /// Número de líneas (también las que no tienen tramos).
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.starts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.starts.is_empty()
    }

    /// Los tramos de la línea `i` (0 = primera); None pasada la última.
    pub fn get(&self, i: usize) -> Option<&[Span]> {
        let start = *self.starts.get(i)? as usize;
        let end = self
            .starts
            .get(i + 1)
            .map_or(self.spans.len(), |&e| e as usize);
        Some(&self.spans[start..end])
    }

    #[cfg(test)]
    pub fn iter(&self) -> impl Iterator<Item = &[Span]> {
        (0..self.len()).filter_map(|i| self.get(i))
    }

    /// Lleva las líneas hasta `lines` (las nuevas, sin tramos).
    fn grow(&mut self, lines: usize) {
        let n = self.spans.len() as u32;
        self.starts.resize(lines.max(self.starts.len()), n);
    }

    /// Añade un tramo a la línea `line`, unido al anterior si es contiguo y de la misma clase.
    /// Los tramos llegan en orden: uno de una línea anterior a la última (no pasa con
    /// tree-sitter-highlight, que recorre el texto de principio a fin) se descarta.
    fn push(&mut self, line: usize, span: Span) {
        if line + 1 < self.starts.len() {
            return;
        }
        self.grow(line + 1);
        if self.spans.len() > self.starts[line] as usize
            && let Some(ultimo) = self.spans.last_mut()
            && ultimo.end == span.start
            && ultimo.class == span.class
        {
            ultimo.end = span.end;
            return;
        }
        self.spans.push(span);
    }
}

impl std::ops::Index<usize> for Spans {
    type Output = [Span];

    fn index(&self, i: usize) -> &[Span] {
        self.get(i).expect("línea fuera de rango")
    }
}

/// Gramáticas. `MarkdownInline` no sale de `lang_for`: la inyecta el Markdown de bloque.
/// Swift no está: tree-sitter-swift 0.7 añadía 4,2 MB al binario, y el límite es 1,5 MB
/// por gramática (medido quitándola sola de un `cargo build --release`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Id {
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Json,
    Toml,
    Markdown,
    MarkdownInline,
    Python,
    Go,
    Bash,
    Yaml,
    Css,
    Html,
}

const GRAMATICAS: usize = 14;

/// Lengua de un archivo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lang(Id);

/// Nombres de captura reconocidos y su clase. tree-sitter-highlight elige, para cada
/// captura, el nombre de esta lista con más partes contenidas en ella (`keyword.function`
/// → `keyword`; `string.special.key` → la clave de JSON); a igualdad, el primero, por eso
/// `keyword` va antes que `function` y `type`. Lo que no está (operadores, puntuación,
/// variables) no da tramo y sale con el color normal del texto.
const NOMBRES: &[(&str, Class)] = &[
    ("keyword", Class::Keyword),
    // Reglas `@media`, `@import`… de CSS.
    ("charset", Class::Keyword),
    ("import", Class::Keyword),
    ("keyframes", Class::Keyword),
    ("media", Class::Keyword),
    ("namespace", Class::Keyword),
    ("supports", Class::Keyword),
    ("string", Class::String),
    ("string.special.key", Class::Property),
    ("comment", Class::Comment),
    ("function", Class::Function),
    ("method", Class::Function),
    ("type", Class::Type),
    ("constructor", Class::Type),
    ("number", Class::Constant),
    ("constant", Class::Constant),
    ("boolean", Class::Constant),
    ("property", Class::Property),
    ("attribute", Class::Property),
    ("tag", Class::Property),
    ("label", Class::Property),
    ("text.title", Class::Heading),
    ("markup.heading", Class::Heading),
    ("text.emphasis", Class::Heading),
    ("text.strong", Class::Heading),
];

/// Lengua por la ruta: nombres conocidos sin extensión y, si no, la extensión.
/// Sin gramática (`Makefile`, `a.xyz`), `None`: texto plano.
pub fn lang_for(path: &str) -> Option<Lang> {
    let nombre = path.rsplit('/').next().unwrap_or(path);
    let id = match nombre {
        "Cargo.lock" | "Pipfile" | "poetry.lock" | "uv.lock" => Some(Id::Toml),
        ".bashrc" | ".bash_profile" | ".bash_login" | ".bash_logout" | ".profile" | ".zshrc"
        | ".zshenv" | ".zprofile" | ".zlogin" | ".zlogout" | "PKGBUILD" => Some(Id::Bash),
        _ => None,
    };
    if let Some(id) = id {
        return Some(Lang(id));
    }
    let (base, ext) = nombre.rsplit_once('.')?;
    if base.is_empty() {
        return None; // `.gitignore` y parecidos: sin extensión.
    }
    let id = match ext.to_ascii_lowercase().as_str() {
        "rs" => Id::Rust,
        "ts" | "mts" | "cts" => Id::TypeScript,
        "tsx" => Id::Tsx,
        "js" | "mjs" | "cjs" | "jsx" => Id::JavaScript,
        "json" | "jsonc" | "json5" => Id::Json,
        "toml" => Id::Toml,
        "md" | "markdown" | "mdx" => Id::Markdown,
        "py" | "pyi" | "pyw" => Id::Python,
        "go" => Id::Go,
        "sh" | "bash" | "zsh" | "command" => Id::Bash,
        "yml" | "yaml" => Id::Yaml,
        "css" => Id::Css,
        "html" | "htm" | "xhtml" => Id::Html,
        _ => return None,
    };
    Some(Lang(id))
}

/// Lengua inyectada (bloques de código de Markdown, `<script>` de HTML…) por su nombre.
fn por_nombre(nombre: &str) -> Option<Id> {
    Some(match nombre.to_ascii_lowercase().as_str() {
        "rust" | "rs" => Id::Rust,
        "typescript" | "ts" => Id::TypeScript,
        "tsx" => Id::Tsx,
        "javascript" | "js" | "jsx" | "mjs" => Id::JavaScript,
        "json" | "jsonc" => Id::Json,
        "toml" => Id::Toml,
        "markdown" | "md" => Id::Markdown,
        "markdown_inline" => Id::MarkdownInline,
        "python" | "py" => Id::Python,
        "go" | "golang" => Id::Go,
        "bash" | "sh" | "shell" | "zsh" | "console" => Id::Bash,
        "yaml" | "yml" => Id::Yaml,
        "css" => Id::Css,
        "html" => Id::Html,
        _ => return None,
    })
}

/// Configuración de una gramática. Con tree-sitter-highlight 0.27, si varios patrones
/// casan con el mismo nodo gana el último: por eso las consultas que se juntan van de la
/// más general a la más concreta (JavaScript, luego JSX, luego TypeScript).
/// `None` si la consulta no compila (no debería: lo comprueba `todas_las_consultas_compilan`).
fn crear(id: Id) -> Option<HighlightConfiguration> {
    use tree_sitter_javascript as js;
    use tree_sitter_typescript as ts;
    let junta = |a: &str, b: &str| format!("{a}\n{b}");
    let (lengua, nombre, resaltado, inyecciones): (Language, &str, String, String) = match id {
        Id::Rust => (
            tree_sitter_rust::LANGUAGE.into(),
            "rust",
            tree_sitter_rust::HIGHLIGHTS_QUERY.into(),
            tree_sitter_rust::INJECTIONS_QUERY.into(),
        ),
        Id::TypeScript => (
            ts::LANGUAGE_TYPESCRIPT.into(),
            "typescript",
            junta(js::HIGHLIGHT_QUERY, ts::HIGHLIGHTS_QUERY),
            String::new(),
        ),
        Id::Tsx => (
            ts::LANGUAGE_TSX.into(),
            "tsx",
            junta(
                &junta(js::HIGHLIGHT_QUERY, js::JSX_HIGHLIGHT_QUERY),
                ts::HIGHLIGHTS_QUERY,
            ),
            String::new(),
        ),
        Id::JavaScript => (
            js::LANGUAGE.into(),
            "javascript",
            junta(js::HIGHLIGHT_QUERY, js::JSX_HIGHLIGHT_QUERY),
            js::INJECTIONS_QUERY.into(),
        ),
        Id::Json => (
            tree_sitter_json::LANGUAGE.into(),
            "json",
            // `(string) @string` va detrás de la clave y la taparía: se repite la clave al final.
            junta(
                tree_sitter_json::HIGHLIGHTS_QUERY,
                "(pair key: (_) @string.special.key)",
            ),
            String::new(),
        ),
        Id::Toml => (
            tree_sitter_toml_ng::LANGUAGE.into(),
            "toml",
            toml_query(),
            String::new(),
        ),
        Id::Markdown => (
            tree_sitter_md::LANGUAGE.into(),
            "markdown",
            tree_sitter_md::HIGHLIGHT_QUERY_BLOCK.into(),
            md_inyecciones(),
        ),
        Id::MarkdownInline => (
            tree_sitter_md::INLINE_LANGUAGE.into(),
            "markdown_inline",
            tree_sitter_md::HIGHLIGHT_QUERY_INLINE.into(),
            String::new(),
        ),
        Id::Python => (
            tree_sitter_python::LANGUAGE.into(),
            "python",
            tree_sitter_python::HIGHLIGHTS_QUERY.into(),
            String::new(),
        ),
        Id::Go => (
            tree_sitter_go::LANGUAGE.into(),
            "go",
            tree_sitter_go::HIGHLIGHTS_QUERY.into(),
            String::new(),
        ),
        Id::Bash => (
            tree_sitter_bash::LANGUAGE.into(),
            "bash",
            tree_sitter_bash::HIGHLIGHT_QUERY.into(),
            String::new(),
        ),
        Id::Yaml => (
            tree_sitter_yaml::LANGUAGE.into(),
            "yaml",
            tree_sitter_yaml::HIGHLIGHTS_QUERY.into(),
            String::new(),
        ),
        Id::Css => (
            tree_sitter_css::LANGUAGE.into(),
            "css",
            tree_sitter_css::HIGHLIGHTS_QUERY.into(),
            String::new(),
        ),
        Id::Html => (
            tree_sitter_html::LANGUAGE.into(),
            "html",
            tree_sitter_html::HIGHLIGHTS_QUERY.into(),
            tree_sitter_html::INJECTIONS_QUERY.into(),
        ),
    };
    let mut config =
        HighlightConfiguration::new(lengua, nombre, &resaltado, &inyecciones, "").ok()?;
    let nombres: Vec<&str> = NOMBRES.iter().map(|(n, _)| *n).collect();
    config.configure(&nombres);
    Some(config)
}

/// La consulta de tree-sitter-toml-ng 0.7 captura el par entero como `@property`
/// (`(pair (bare_key)) @property`), y así el `=` y los espacios salían del color de la
/// clave, que a su vez quedaba como `@type`. Aquí se captura solo la clave, al final,
/// porque gana el último patrón que casa con un nodo.
fn toml_query() -> String {
    let viejo = "(pair\n  (bare_key)) @property";
    debug_assert!(
        tree_sitter_toml_ng::HIGHLIGHTS_QUERY.contains(viejo),
        "la consulta de tree-sitter-toml-ng cambió"
    );
    let original = tree_sitter_toml_ng::HIGHLIGHTS_QUERY.replace(viejo, "");
    format!("{original}\n(pair (bare_key) @property)")
}

/// En la gramática de bloque, los nodos que se inyectan (`inline`, el contenido de un
/// bloque de código y el HTML) tienen hijos anónimos que cubren su texto; sin
/// `include-children`, tree-sitter-highlight los quita del rango inyectado y la gramática
/// inyectada veía el texto cortado (o nada). Helix usa para lo mismo
/// `include-unnamed-children`, que tree-sitter-highlight no tiene.
fn md_inyecciones() -> String {
    let mut q = tree_sitter_md::INJECTION_QUERY_BLOCK.to_string();
    for (viejo, nuevo) in [
        (
            "(code_fence_content) @injection.content)",
            "(code_fence_content) @injection.content\n  (#set! injection.include-children))",
        ),
        (
            "(#set! injection.language \"html\")",
            "(#set! injection.language \"html\")\n  (#set! injection.include-children)",
        ),
        (
            "(#set! injection.language \"markdown_inline\")",
            "(#set! injection.language \"markdown_inline\")\n  (#set! injection.include-children)",
        ),
    ] {
        let antes = q.len();
        q = q.replace(viejo, nuevo);
        debug_assert!(
            q.len() != antes,
            "la consulta de tree-sitter-md cambió: {viejo}"
        );
    }
    q
}

fn config(id: Id) -> Option<&'static HighlightConfiguration> {
    static CONFIGS: [OnceLock<Option<HighlightConfiguration>>; GRAMATICAS] =
        [const { OnceLock::new() }; GRAMATICAS];
    CONFIGS[id as usize].get_or_init(|| crear(id)).as_ref()
}

thread_local! {
    /// Un analizador por hilo, que se reutiliza entre archivos.
    static RESALTADOR: RefCell<Highlighter> = RefCell::new(Highlighter::new());
}

/// Tramos por línea (índice 0 = línea 1), tantas líneas como `text.lines()`. Sin errores:
/// si tree-sitter falla, vacío (quien lo use mira con `get`).
pub fn spans(lang: &Lang, text: &str) -> Spans {
    let Some(config) = config(lang.0) else {
        return Spans::default();
    };
    RESALTADOR
        .with_borrow_mut(|h| tramos(h, config, text))
        .unwrap_or_default()
}

fn tramos(h: &mut Highlighter, conf: &'static HighlightConfiguration, text: &str) -> Option<Spans> {
    // Inicio de cada línea en bytes; la línea `i` va de `inicios[i]` a su contenido sin `\n`
    // ni `\r` final, como `str::lines`.
    let mut inicios = vec![0usize];
    inicios.extend(text.match_indices('\n').map(|(i, _)| i + 1));
    if inicios.last() == Some(&text.len()) {
        inicios.pop(); // Tras el último `\n` no hay otra línea.
    }
    let fin_de = |linea: usize| {
        // Sin `\n` ni `\r` finales, también en la última línea de un texto que acaba en `\n`.
        let fin = inicios.get(linea + 1).copied().unwrap_or(text.len());
        let c = &text[inicios[linea]..fin];
        let c = c.strip_suffix('\n').unwrap_or(c);
        inicios[linea] + c.strip_suffix('\r').unwrap_or(c).len()
    };
    let mut out = Spans::default();
    let eventos = h
        .highlight(conf, text.as_bytes(), None, None, |nombre| {
            por_nombre(nombre).and_then(config)
        })
        .ok()?;
    let mut pila: Vec<Class> = Vec::new();
    for evento in eventos {
        match evento.ok()? {
            HighlightEvent::HighlightStart(h) => pila.push(NOMBRES[h.0].1),
            HighlightEvent::HighlightEnd => {
                pila.pop();
            }
            HighlightEvent::Source { start, end } => {
                let Some(&class) = pila.last() else { continue };
                // Repartir `start..end` entre las líneas que toca.
                let mut linea = inicios.partition_point(|&i| i <= start).saturating_sub(1);
                let mut desde = start;
                while desde < end && linea < inicios.len() {
                    let base = inicios[linea];
                    let hasta = end.min(fin_de(linea));
                    if hasta > desde {
                        out.push(
                            linea,
                            Span {
                                start: (desde - base) as u32,
                                end: (hasta - base) as u32,
                                class,
                            },
                        );
                    }
                    linea += 1;
                    desde = inicios.get(linea).copied().unwrap_or(end).max(desde);
                }
            }
        }
    }
    out.grow(inicios.len());
    out.spans.shrink_to_fit();
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clases(lang: &Lang, text: &str, linea: usize) -> Vec<(String, Class)> {
        let lineas: Vec<&str> = text.lines().collect();
        spans(lang, text)
            .get(linea)
            .map(|v| {
                v.iter()
                    .map(|s| {
                        let l = lineas[linea];
                        (l[s.start as usize..s.end as usize].to_string(), s.class)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn tiene(lista: &[(String, Class)], texto: &str, clase: Class) -> bool {
        lista.iter().any(|(t, c)| t == texto && *c == clase)
    }

    #[test]
    fn rust_palabra_clave_y_cadena() {
        let rust = lang_for("src/main.rs").unwrap();
        let l = clases(&rust, "fn main() { let s = \"hola\"; }", 0);
        assert!(tiene(&l, "fn", Class::Keyword), "{l:?}");
        assert!(tiene(&l, "let", Class::Keyword), "{l:?}");
        assert!(tiene(&l, "\"hola\"", Class::String), "{l:?}");
    }

    #[test]
    fn tramos_planos_por_linea() {
        let rust = lang_for("a.rs").unwrap();
        let todo = spans(&rust, "fn a() {}\n\nlet b = 1;\n");
        assert_eq!(todo.len(), 3);
        assert!(!todo[0].is_empty());
        assert_eq!(todo.get(1), Some(&[][..]));
        assert!(!todo[2].is_empty());
        assert_eq!(todo.get(3), None);
        // Contiguos y de la misma clase se unen; uno de una línea ya pasada se descarta.
        let mut s = Spans::default();
        let t = |start, end| Span {
            start,
            end,
            class: Class::Keyword,
        };
        s.push(2, t(0, 2));
        s.push(2, t(2, 4));
        s.push(0, t(0, 1));
        s.push(3, t(4, 5));
        s.grow(5);
        assert_eq!(s.len(), 5);
        assert_eq!(s.get(0), Some(&[][..]));
        assert_eq!(&s[2], &[t(0, 4)][..]);
        assert_eq!(&s[3], &[t(4, 5)][..]);
        assert_eq!(s.get(4), Some(&[][..]));
    }

    #[test]
    fn comentario_de_bloque_cruza_lineas() {
        let rust = lang_for("a.rs").unwrap();
        let text = "let a = 1; /* empieza\nen medio del comentario\ntermina */ let b = 2;\n";
        let todo = spans(&rust, text);
        assert_eq!(
            todo[1],
            vec![Span {
                start: 0,
                end: "en medio del comentario".len() as u32,
                class: Class::Comment,
            }]
        );
    }

    #[test]
    fn acentos_y_emoji_en_limites_de_caracter() {
        let rust = lang_for("a.rs").unwrap();
        let text = "// ñandú 🦀 café\nfn función() -> &'static str { \"añoñé 🎉 ü\" } // ✓\nlet x = 'ñ';\n";
        let lineas: Vec<&str> = text.lines().collect();
        let todo = spans(&rust, text);
        assert!(todo.iter().any(|l| !l.is_empty()));
        for (i, l) in todo.iter().enumerate() {
            for s in l {
                assert!(s.start < s.end, "{s:?}");
                assert!(lineas[i].is_char_boundary(s.start as usize), "{s:?}");
                assert!(lineas[i].is_char_boundary(s.end as usize), "{s:?}");
            }
        }
        let md = lang_for("LÉAME.md").unwrap();
        let text = "# Título con ñ 🐦\n\nTexto *énfasis* y **fuerte ✓**.\n";
        let lineas: Vec<&str> = text.lines().collect();
        for (i, l) in spans(&md, text).iter().enumerate() {
            for s in l {
                assert!(lineas[i].is_char_boundary(s.start as usize), "{s:?}");
                assert!(lineas[i].is_char_boundary(s.end as usize), "{s:?}");
            }
        }
    }

    #[test]
    fn extension_desconocida_es_none() {
        assert!(lang_for("a.xyz").is_none());
        assert!(lang_for("Makefile").is_none());
        assert!(lang_for("dir/Makefile").is_none());
        assert!(lang_for("sin_extension").is_none());
        assert!(lang_for("Cargo.lock").is_some());
        assert!(lang_for("/Users/x/.zshrc").is_some());
        assert!(lang_for(".bashrc").is_some());
    }

    #[test]
    fn cada_gramatica_resalta_algo() {
        let casos = [
            ("a.rs", "fn f() {}\n"),
            ("a.ts", "const x: number = 1;\n"),
            ("a.tsx", "const x = <div className=\"a\">hola</div>;\n"),
            ("a.js", "function f() { return \"a\"; }\n"),
            ("a.json", "{\"a\": 1}\n"),
            ("a.toml", "a = \"b\"\n"),
            ("a.md", "# Título\n\ntexto\n"),
            ("a.py", "def f():\n    return 'a'\n"),
            ("a.go", "package main\nfunc f() {}\n"),
            ("a.sh", "echo \"hola\" # nota\n"),
            ("a.yaml", "clave: valor\n"),
            ("a.css", "a { color: red; }\n"),
            ("a.html", "<div class=\"a\">hola</div>\n"),
        ];
        for (ruta, texto) in casos {
            let lang = lang_for(ruta).unwrap_or_else(|| panic!("sin gramática: {ruta}"));
            let todo = spans(&lang, texto);
            assert!(
                todo.iter().any(|l| !l.is_empty()),
                "{ruta} no resalta nada: {todo:?}"
            );
        }
    }

    #[test]
    fn json_toml_yaml() {
        let json = lang_for("package.json").unwrap();
        let l = clases(&json, "{\"nombre\": \"colibrí\"}", 0);
        assert!(tiene(&l, "\"nombre\"", Class::Property), "{l:?}");
        assert!(tiene(&l, "\"colibrí\"", Class::String), "{l:?}");

        let toml = lang_for("Cargo.toml").unwrap();
        let l = clases(&toml, "nombre = \"colibrí\"", 0);
        assert!(tiene(&l, "nombre", Class::Property), "{l:?}");
        assert!(tiene(&l, "\"colibrí\"", Class::String), "{l:?}");

        let yaml = lang_for(".github/ci.yml").unwrap();
        let l = clases(&yaml, "nombre: \"colibrí\"", 0);
        assert!(tiene(&l, "nombre", Class::Property), "{l:?}");
        assert!(tiene(&l, "\"colibrí\"", Class::String), "{l:?}");
    }

    #[test]
    fn todas_las_consultas_compilan() {
        for id in [
            Id::Rust,
            Id::TypeScript,
            Id::Tsx,
            Id::JavaScript,
            Id::Json,
            Id::Toml,
            Id::Markdown,
            Id::MarkdownInline,
            Id::Python,
            Id::Go,
            Id::Bash,
            Id::Yaml,
            Id::Css,
            Id::Html,
        ] {
            assert!(config(id).is_some(), "{id:?}");
        }
    }

    #[test]
    fn markdown_titulo_y_enfasis_en_linea() {
        let md = lang_for("README.md").unwrap();
        let text = "# Título\n\nTexto *énfasis* y **fuerte**.\n";
        assert!(tiene(&clases(&md, text, 0), "Título", Class::Heading));
        let l = clases(&md, text, 2);
        assert!(tiene(&l, "*énfasis*", Class::Heading), "{l:?}");
        assert!(tiene(&l, "**fuerte**", Class::Heading), "{l:?}");
    }

    #[test]
    fn typescript_tipos_sobre_javascript() {
        let ts = lang_for("a.ts").unwrap();
        let l = clases(&ts, "let n: number = f(1);", 0);
        assert!(tiene(&l, "let", Class::Keyword), "{l:?}");
        assert!(tiene(&l, "number", Class::Type), "{l:?}");
        assert!(tiene(&l, "f", Class::Function), "{l:?}");
        assert!(tiene(&l, "1", Class::Constant), "{l:?}");
    }

    #[test]
    fn ningun_tramo_pasa_del_fin_de_su_linea() {
        let casos = [
            ("a.py", "x = 1 # c\r\n"),
            ("a.rs", "let a = 1; // c\r\n"),
            ("a.yaml", "a: |\n  bloque\n"),
            ("a.sh", "cat <<EOF\nhola\n"),
            ("a.rs", "/* sin cerrar\r\n"),
        ];
        for (ruta, texto) in casos {
            let lineas: Vec<&str> = texto.lines().collect();
            let todo = spans(&lang_for(ruta).unwrap(), texto);
            assert!(todo.iter().any(|l| !l.is_empty()), "{ruta}: {todo:?}");
            for (i, l) in todo.iter().enumerate() {
                for s in l {
                    assert!(s.end as usize <= lineas[i].len(), "{ruta} {texto:?}: {s:?}");
                }
            }
        }
    }

    #[test]
    fn markdown_bloque_de_codigo_entero() {
        let md = lang_for("a.md").unwrap();
        let text = "```rust\nfn x() { /* a */ }\n```\n";
        let l = clases(&md, text, 1);
        assert!(tiene(&l, "fn", Class::Keyword), "{l:?}");
        assert!(tiene(&l, "x", Class::Function), "{l:?}");
        assert!(tiene(&l, "/* a */", Class::Comment), "{l:?}");
        let text = "```html\n<a href=\"x\">t</a>\n```\n";
        let l = clases(&md, text, 1);
        assert!(tiene(&l, "href", Class::Property), "{l:?}");
    }

    #[test]
    fn toml_el_igual_no_lleva_color() {
        let toml = lang_for("a.toml").unwrap();
        let text = "nombre = \"x\"";
        let l = spans(&toml, text);
        assert!(l[0].iter().all(|s| !(s.start..s.end).contains(&7)), "{l:?}");
    }

    #[test]
    fn colores_ansi() {
        assert_eq!(Class::Keyword.ansi(), 5);
        assert_eq!(Class::String.ansi(), 2);
        assert_eq!(Class::Comment.ansi(), 8);
        assert_eq!(Class::Function.ansi(), 4);
        assert_eq!(Class::Type.ansi(), 3);
        assert_eq!(Class::Constant.ansi(), 6);
        assert_eq!(Class::Property.ansi(), 6);
        assert_eq!(Class::Heading.ansi(), 4);
    }
}
