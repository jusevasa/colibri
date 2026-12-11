# Panel de cambios — fase 3 (resaltado) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** El código del panel de cambios se ve con colores de sintaxis (tree-sitter), con los colores ANSI del tema; y antes, arreglar que un archivo renombrado y reescrito no se pueda preparar.

**Architecture:** Un módulo nuevo `src/highlight.rs` envuelve `tree-sitter-highlight` y las gramáticas: de un texto y una lengua da, por línea, tramos `(inicio, fin, clase)`. El hilo de `diff::Watch` (no el de la interfaz), tras `load`, resalta cada archivo legible: el lado nuevo desde el disco y el viejo (solo si hay líneas quitadas) desde `git cat-file --batch`, una sola orden para todos. Lo que no cambió respecto al diff anterior se reutiliza. `diff_view` pinta los tramos con `pal.ansi`.

**Tech Stack:** Rust 2024, egui 0.37, `tree-sitter`, `tree-sitter-highlight` y crates de gramáticas de crates.io.

**Spec:** `docs/superpowers/specs/2026-12-10-panel-revision-diff-design.md` («Resaltado de sintaxis (fase 3)», «Verificación»).

## Global Constraints

- Gramáticas: Rust, TypeScript/TSX, JavaScript, JSON, TOML, Markdown, Python, Go, Swift, Bash, YAML, CSS y HTML. Por extensión del archivo (y nombres sin extensión conocidos: `Makefile` no, `Cargo.lock` → TOML, `.bashrc`/`.zshrc` → Bash); sin gramática, texto plano.
- Se resalta el archivo entero del lado nuevo, y el viejo solo para las líneas quitadas, **una sola vez por versión del diff, en el hilo del diff**, nunca en el de la interfaz. Un archivo cuyo texto no cambió respecto al diff anterior reutiliza sus tramos.
- Colores de la paleta ANSI del tema (`pal.ansi`): palabra clave → 5, cadena → 2, comentario → 8, función → 4, tipo → 3, número/constante/booleano → 6, atributo/propiedad/etiqueta → 6, título y énfasis de Markdown → 4; lo demás (operadores, puntuación, variables) con el color normal del texto. Las líneas añadidas y quitadas conservan su fondo verde/rojo; el resaltado cambia solo el color de las letras.
- No se resaltan: binarios, `big`, `unread`, `heavy`, ni archivos de más de `BIG_LINES` líneas. Las líneas recortadas a 2.000 caracteres recortan sus tramos.
- Regla 6: medir y anotar en `AGENTS.md` el aumento del binario (`target/release/colibri`, hoy 7.893.360 bytes), el del tiempo de compilación en limpio (`cargo build --release`), y el coste en el hilo del diff con el repo de 40 archivos y 20.000 líneas. Si una gramática sola añade más de 1,5 MB al binario, se quita y se dice.
- Español en código, comentarios y commits; repintado bajo demanda; sin red en la app.
- `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test`; reglas 7, 8 y 10 de `AGENTS.md`.

## Review Focus

- Un archivo `.rs` con una cadena de varias líneas o un comentario de bloque que empieza fuera del bloque visible: las líneas del diff salen con el color del comentario/cadena (por eso se resalta el archivo entero; prueba en Task 2).
- Un archivo enorme (40.000 líneas) no se resalta y no frena el panel (prueba en Task 3).
- UTF-8 con acentos y emoji: los tramos caen en límites de carácter y nada se parte a mitad (prueba en Task 2).
- Un archivo borrado: sus líneas quitadas salen resaltadas desde `HEAD` (prueba en Task 3).
- Con un agente trabajando (diff cada 3 s), los archivos que no cambiaron no se vuelven a resaltar (prueba en Task 3).

---

### Task 1: Renombrados que no se pueden preparar

**Files:** Modify `src/diff.rs`; test en `src/diff.rs`.

Hoy `git mv q.txt p.txt` y reescribir `p.txt` más de la mitad hace que `s` dé siempre «El índice cambió; vuelve a intentarlo»: los diffs `-U0` de `load` (de todo el repo) emparejan el renombre que el diff de la vista no ve, y `fresh` (limitado a la ruta) no.

- [ ] **Step 1: Prueba que falla** — `renombrado_y_reescrito_se_prepara`: `git mv q.txt p.txt`, reescribir `p.txt` entero, `load`, `apply_stage` del archivo entero sobre `p.txt` y sobre `q.txt` → `Ok`, y tras ellos `git diff --cached --name-status` muestra el estado esperado. Otra igual con `git config diff.renames copies`.
- [ ] **Step 2: Implementar** — `--no-renames` en los dos diffs `-U0` de `load` y en los de `fresh`, de modo que índice y comprobación vean siempre lo mismo; el estado `Renamed` de la vista sigue preparándose entero.
- [ ] **Step 3:** `cargo test diff::tests` → PASS; commit `fix: un archivo renombrado y reescrito se puede preparar`.

### Task 2: `src/highlight.rs`

**Files:** Create `src/highlight.rs`; Modify `Cargo.toml`, `src/main.rs` (`mod highlight;`).

**Interfaces — Produces:**
```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class { Keyword, String, Comment, Function, Type, Constant, Property, Heading }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span { pub start: u32, pub end: u32, pub class: Class } // bytes dentro de la línea
pub struct Lang(/* privado */);
pub fn lang_for(path: &str) -> Option<Lang>;
/// Tramos por línea (índice 0 = línea 1). Sin errores: si tree-sitter falla, vacío.
pub fn spans(lang: &Lang, text: &str) -> Vec<Vec<Span>>;
impl Class { pub fn ansi(self) -> u8 } // los índices de Global Constraints
```
Las configuraciones de cada gramática se construyen una vez (`OnceLock`) y se comparten.

- [ ] **Step 1: Pruebas que fallan** — `rust_palabra_clave_y_cadena` (`fn main() { let s = "hola"; }` → `fn`/`let` Keyword, `"hola"` String); `comentario_de_bloque_cruza_lineas` (`/*` en la línea 1, `*/` en la 3 → la línea 2 entera es Comment); `acentos_y_emoji_en_limites_de_caracter` (todo `start`/`end` es `is_char_boundary`); `extension_desconocida_es_none` (`a.xyz`, `Makefile`); `cada_gramatica_resalta_algo` (un fragmento mínimo por cada una de las 13 → al menos un tramo); `json_toml_yaml` (claves Property, cadenas String).
- [ ] **Step 2:** ver que fallan (no compila).
- [ ] **Step 3: Implementar.** Antes de añadir las dependencias, anotar el tamaño del binario y el tiempo de `cargo build --release` en limpio; después, lo mismo, y el aumento de cada gramática (añadiéndolas por tandas si hace falta para atribuirlo). Quitar la que pase de 1,5 MB (Global Constraints) y decirlo en el informe.
- [ ] **Step 4:** `cargo test highlight` → PASS; commit `feat: resaltado de sintaxis con tree-sitter`.

### Task 3: Resaltar en el hilo del diff y pintar

**Files:** Modify `src/diff.rs` (resaltado tras `load` en el hilo de `Watch::get`, reutilización), `src/diff_view.rs` (pintar), `AGENTS.md`, `README.md` si describe el panel.

**Interfaces:**
- Consumes: `highlight::{lang_for, spans, Span, Class::ansi}` (Task 2).
- Produces:
  ```rust
  // en diff::File
  pub hl: Option<std::sync::Arc<Highlights>>,
  #[derive(Debug, PartialEq)]
  pub struct Highlights { pub new: Vec<Vec<highlight::Span>>, pub old: Vec<Vec<highlight::Span>>, key: u64 }
  // new: por número de línea nueva (índice n-1); old: por número de línea vieja, vacío si no hay quitadas.
  // key: un hash del texto resaltado (nuevo y viejo) para reutilizar.
  pub fn highlight(diff: &mut Diff, prev: Option<&Diff>) // en el hilo; lee disco y `git cat-file --batch`
  ```
  `Watch::get` pasa al hilo el `Arc<Diff>` anterior del mismo directorio y llama `highlight` tras `load`. La comparación «igual al anterior» que evita subir la versión sigue funcionando (los `Highlights` iguales comparan iguales).

- [ ] **Step 1: Pruebas que fallan** (repos reales) — `resalta_lado_nuevo_y_viejo` (un `.rs` modificado: `hl.new` de una línea añadida con `let` tiene Keyword; `hl.old` de la quitada también); `borrado_se_resalta_desde_head`; `enorme_no_se_resalta` (más de `BIG_LINES` → `hl` None); `sin_cambios_reutiliza` (dos `highlight` seguidos con `prev` → el mismo `Arc` (`Arc::ptr_eq`)); `sin_gramatica_none` (`.xyz`).
- [ ] **Step 2: Implementar** el resaltado en el hilo y el pintado: las filas `Line` (añadida y contexto con `hl.new`, quitada con `hl.old`) y `Shown` (tramos abiertos, `hl.new`) pintan cada tramo con `pal.ansi[class.ansi()]`; el resto con el color de siempre. Un solo `LayoutJob` por fila, sin trabajo extra por cuadro más allá de montar ese trabajo para las filas visibles.
- [ ] **Step 3: Medir (regla 6)** con el repo de 40 archivos y 20.000 líneas: tiempo de `load` + `highlight` (en limpio y con reutilización), cuadros por segundo en reposo con el panel abierto (`COLIBRI_FPS`, debe ser 0) y al desplazar (comparado con la fase 1: ~60). Anotar cómo se midió.
- [ ] **Step 4: Guion** (regla 7 y 8): repo con un `.rs`, un `.ts`, un `.md` y un `.json` modificados; `diff open`, capturas con el panel arriba y tras `diff gap 0`; describir cada captura.
- [ ] **Step 5:** `AGENTS.md`: el resaltado (dónde se hace, colores, qué no se resalta, reutilización) con las cifras de binario, compilación y tiempo; `cargo fmt`, clippy, `cargo test`; commit `feat: el panel de cambios resalta la sintaxis`.
