# Panel de cambios — fase 2 (acciones) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** En el panel de cambios: `s` prepara o quita del índice el bloque (o el archivo) elegido, se ve qué está preparado («preparado» / «parcial»), ⇧↑↓ elige varias líneas, y `c` escribe un comentario con su archivo y línea en el prompt del agente de la pestaña.

**Architecture:** `diff::load` añade dos diffs baratos con `-U0` (índice → árbol de trabajo y `HEAD` → índice) y guarda por archivo los bloques crudos de cada uno; de ahí sale, sin más `git`, si cada línea está preparada y el parche exacto para `git apply --cached --unidiff-zero` (preparar) o `--reverse` (quitar). `diff_view` dibuja las marcas, lleva la selección de varias líneas y una fila de comentario (`Row::Comment`) con un campo de texto; `main.rs` corre `git apply` en un hilo de una sola vez y pega el comentario con `Session::paste`.

**Tech Stack:** Rust 2024, egui 0.37, `git` por línea de órdenes.

**Spec:** `docs/superpowers/specs/2026-12-10-panel-revision-diff-design.md` («Qué se ve» — marcas; «Teclado y acciones» — `s`, `c`, ⇧↑↓; «Datos» — cómo saber qué está preparado; «Fases» punto 2).

## Global Constraints

- Español en código, comentarios y commits; textos de interfaz en español e inglés; sin dependencias nuevas; repintado bajo demanda (reglas de `AGENTS.md`).
- Todo `git` con `--no-optional-locks` (salvo las órdenes que escriben el índice: `apply --cached`, `add`, `rm --cached`, `reset`), `-c core.quotePath=false`, `--no-ext-diff --no-textconv --src-prefix=a/ --dst-prefix=b/` en los `diff`, stdin y stderr a null salvo cuando se lee el error.
- Estado de preparado **por línea**. Añadida (número nuevo N, árbol de trabajo): preparada si el diff índice → árbol **no** la añade. Quitada (número viejo M, `HEAD`): preparada si el diff `HEAD` → índice **sí** la quita. Bloque: «preparado» si todas sus líneas cambiadas lo están, «parcial» si unas sí y otras no. Archivo: igual sobre todas sus líneas cambiadas.
- `s` sobre una línea: actúa sobre los bloques que toca la selección (una línea o un rango). Si alguno no está entero preparado, prepara lo que falta (bloques índice → árbol que se solapan, por el lado nuevo); si todos están enteros preparados, los quita (bloques `HEAD` → índice que se solapan, por el lado viejo). `s` sobre la cabecera de un archivo: lo mismo con el archivo entero (`git add -- <ruta>` / quitar con `git apply --cached --reverse` de todos sus bloques preparados, o `git rm --cached -q -- <ruta>` si es un archivo nuevo en un repo sin commits). Sin seguir: `s` lo añade entero. Binarios: solo por archivo. Renombrado: por archivo, `git add -A -- <vieja> <nueva>`.
- Tras `s`, consulta urgente del diff sin esperar `MIN_GAP`. Si `git` falla, el pie muestra 4 s «No se pudo preparar: <primera línea del error>» / «Could not stage: <first line>».
- `c`: fila de una línea bajo la línea elegida con un campo de texto. Enter pega en la pestaña activa `ruta:N texto` (`ruta:N-M` con rango); ruta relativa a la carpeta de la pestaña si cuelga de ella, si no absoluta; línea quitada: `ruta:N (línea quitada: «texto») comentario`, con N la línea nueva donde estaba y el texto recortado a 80 caracteres. Con pegado entre corchetes se añade `\n` al final (varios comentarios quedan en líneas aparte); sin él, un espacio (un `\n` enviaría el prompt). Esc cancela; vacío no pega nada. Sin agente en la pestaña (`Session::agent` es `None`), `c` no abre nada y el pie dice 3 s «Sin agente en esta pestaña» / «No agent in this tab».
- ⇧↑ / ⇧↓ amplían la selección desde la línea elegida, sin salir de su archivo; cualquier otro movimiento la deshace.
- Pie: es «↑↓ desplazar   n p cambio   ⌘↑↓ archivo   ↵ plegar/abrir   s preparar   c comentar   esc volver a la terminal», en «↑↓ scroll   n p change   ⌘↑↓ file   ↵ fold/open   s stage   c comment   esc back to terminal».
- Marcas: línea cambiada preparada → un «●» pequeño en `pal.accent` entre el número y el signo; cabecera de archivo → «preparado» / «parcial» (en: «staged» / «partial») en `pal.muted` tras `+N −M`.
- `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test`; regla 7 al lanzar la app; regla 8 (pasos de guion + capturas); regla 10 (`AGENTS.md` al día); regla 6 (medir lo que cuesta `load` ahora).

## Review Focus

- Archivo con dos bloques, uno preparado y el otro no, y luego cambios nuevos en el preparado: el bloque pasa a «parcial» y `s` prepara solo lo que falta (prueba en Task 1).
- Repo sin commits: preparar y quitar un archivo nuevo funciona (prueba en Task 1).
- Ruta con espacios y acentos: el parche aplica (prueba en Task 1).
- `index.lock` presente (otro git en marcha): `s` no cuelga la interfaz y el pie dice el error (prueba en Task 1 y captura en Task 2).
- Comentario con la pestaña en una subcarpeta del repo: la ruta sale relativa a esa subcarpeta, o absoluta si el archivo está fuera (prueba en Task 3).

---

### Task 1: Índice y parches (`src/diff.rs`)

**Files:**
- Modify: `src/diff.rs`
- Test: `src/diff.rs` (`mod tests`)

**Interfaces:**
- Produces:
  ```rust
  /// Un bloque de un diff -U0, crudo: su cabecera `@@` y sus líneas, tal como las dio git.
  #[derive(Clone, Debug, PartialEq)]
  pub struct RawHunk { pub old_start: u32, pub old_len: u32, pub new_start: u32, pub new_len: u32, pub text: String }
  /// Lo del índice de un archivo seguido.
  #[derive(Clone, Debug, PartialEq, Default)]
  pub struct Index {
      pub unstaged_header: String, pub unstaged: Vec<RawHunk>, // índice → árbol; cabecera = líneas diff --git/---/+++
      pub staged_header: String,   pub staged: Vec<RawHunk>,   // HEAD → índice
  }
  // En File: pub index: Index
  #[derive(Clone, Copy, Debug, PartialEq, Eq)]
  pub enum Stage { None, Partial, Full }
  impl File {
      pub fn line_staged(&self, hunk: usize, line: usize) -> bool
      pub fn hunk_stage(&self, hunk: usize) -> Stage
      pub fn stage(&self) -> Stage
  }
  /// Qué hacer con `s`. `hunks` vacío = el archivo entero.
  pub struct StageOp { pub path: String, pub hunks: Vec<usize> }
  /// Prepara o quita (según el estado, ver Global Constraints). Corre git; para un hilo aparte.
  pub fn apply_stage(root: &Path, file: &File, op: &StageOp) -> Result<(), String>
  ```
  `load` llena `index` con `git diff -U0 …` (índice → árbol) y `git diff --cached -U0 …` (`HEAD` → índice; sin commits, `--cached` contra el árbol vacío), parseados con una función propia para `-U0` que guarda el texto crudo de cada bloque y la cabecera de cada archivo.

- [ ] **Step 1: Pruebas que fallan** (repos reales, con el ayudante y la guardia de limpieza que ya usan las pruebas de `diff.rs`)

  ```rust
  #[test] fn linea_preparada_por_lado() // añadir 2 líneas y quitar 1; `git add` del archivo; cambiar otra línea → las del primer cambio line_staged, la nueva no; hunk_stage del bloque mixto == Partial
  #[test] fn preparar_un_bloque_solo()  // archivo con cambios en la línea 5 y la 90; apply_stage(hunks=[0]) → `git diff --cached --name-only` lo lista y `git diff --cached -U0` solo trae el bloque de la 5; tras load, hunk_stage(0)==Full, hunk_stage(1)==None
  #[test] fn quitar_un_bloque_preparado() // tras lo anterior, apply_stage(hunks=[0]) otra vez → `git diff --cached` vacío
  #[test] fn parcial_prepara_lo_que_falta() // bloque preparado al que se le añade una línea más → Partial; apply_stage → Full
  #[test] fn archivo_entero_y_sin_seguir() // hunks=[] sobre un modificado → todo preparado; sobre uno sin seguir → `git ls-files` lo lista
  #[test] fn repo_sin_commits_prepara_y_quita() // archivo nuevo: preparar → en el índice; quitar → fuera
  #[test] fn ruta_con_espacios_y_acentos_aplica() // "mis notas/canción.md"
  #[test] fn index_lock_da_error_sin_colgar() // crear .git/index.lock; apply_stage → Err cuyo texto contiene "index.lock"; vuelve en < 2 s
  ```

- [ ] **Step 2: Correr y ver que fallan** — `cargo test diff::tests` → no compila.
- [ ] **Step 3: Implementar.** El parche para `git apply --cached --unidiff-zero -` (por stdin) es la cabecera del archivo + los `RawHunk::text` elegidos, en orden; quitar usa los bloques de `staged` con `--reverse`. Solapamiento: preparar compara el lado nuevo del bloque `HEAD`→árbol con el lado nuevo de `unstaged`; quitar compara su lado viejo con el lado viejo de `staged`. Un bloque `-U0` que solo añade tiene `len 0` en un lado: cuenta como solapado si su punto cae dentro del rango, extremos incluidos.
- [ ] **Step 4: Correr** — `cargo test diff::tests` → PASS; medir `load` antes/después en el repo de 40 archivos y 20.000 líneas de `AGENTS.md` (build `--release`, un `Instant` temporal que no se commitea) y anotarlo en el informe.
- [ ] **Step 5: Commit** — `feat: el diff sabe qué está preparado y prepara o quita bloques`

### Task 2: `s`, marcas y selección de varias líneas

**Files:**
- Modify: `src/diff_view.rs` (selección, marcas, `Action`), `src/main.rs` (correr `apply_stage` en un hilo, consulta urgente, aviso en el pie, paso de guion), `src/i18n/chrome.rs`, `src/debug.rs`
- Test: `src/diff_view.rs`

**Interfaces:**
- Consumes: `File::{line_staged, hunk_stage, stage}`, `StageOp`, `apply_stage` (Task 1).
- Produces:
  ```rust
  // diff_view
  impl State {
      pub fn extend(&mut self, diff: &Diff, delta: isize)      // ⇧↑ ⇧↓
      pub fn selection(&self) -> (usize, usize)                // filas elegidas, de menor a mayor
      pub fn stage_op(&mut self, diff: &Diff) -> Option<diff::StageOp> // lo que haría `s` ahora
  }
  pub enum Action { None, Close, ToggleFull, Stage(diff::StageOp), Comment /* Task 3 */ }
  // main.rs
  fn diff_notice(&mut self, text: String, secs: u64) // aviso del pie (lo usa también la Task 3)
  // debug: `diff stage` (= pulsar s), `diff select <n>` (elige la fila n), `diff extend <±n>`
  ```
  El hilo de `apply_stage` termina, deja el error (si hay) donde `ui()` lo recoge y llama a `shell::wake_all()`; la ventana fuerza una consulta urgente (`Watch::get` con `urgent`).

- [ ] **Step 1: Pruebas que fallan** (modelo)
  ```rust
  #[test] fn extender_no_sale_del_archivo()     // sel en la última línea de a.rs; extend(+3) → selection().1 sigue en a.rs
  #[test] fn moverse_deshace_la_seleccion()     // extend(+2); step(+1) → selection().0 == selection().1
  #[test] fn stage_op_de_un_rango_toma_sus_bloques() // rango que cruza dos bloques → hunks [0,1]
  #[test] fn stage_op_en_cabecera_es_el_archivo()     // sel en File(0) → hunks vacío
  #[test] fn stage_op_en_tramo_es_none()              // sel en Gap → None
  ```
- [ ] **Step 2: Correr y ver que fallan.**
- [ ] **Step 3: Implementar** selección, marcas («●» y «preparado»/«parcial»), `s` → `Action::Stage`, el hilo, el aviso de error y el pie nuevo (es/en, textos de Global Constraints).
- [ ] **Step 4: Correr** — `cargo test` → PASS.
- [ ] **Step 5: Comprobar con el guion** — repo con dos bloques en un archivo y un archivo sin seguir: `diff open`, `diff select` a una línea del primer bloque, `diff stage`, `wait 800`, `shot 1` (● en el primer bloque, cabecera «parcial»); `diff stage` otra vez, `shot 2` (sin ●); rango con `diff extend 20` que cruce ambos bloques + `diff stage`, `shot 3` («preparado»); `touch .git/index.lock`, `diff stage`, `shot 4` (aviso de error en el pie); comprobar con `git diff --cached --stat` tras cada paso y anotarlo.
- [ ] **Step 6: Commit** — `feat: s prepara o quita bloques en el panel de cambios`

### Task 3: `c`, comentario al agente

**Files:**
- Modify: `src/diff_view.rs` (`Row::Comment`, campo de texto, formato), `src/main.rs` (pegar, aviso sin agente, paso de guion), `src/session.rs` (`pub fn bracketed(&self) -> bool`), `src/i18n/chrome.rs`, `src/debug.rs`
- Test: `src/diff_view.rs`

**Interfaces:**
- Consumes: `State::selection`, `Action`, `diff_notice` (Task 2).
- Produces:
  ```rust
  /// El texto que se pega. `cwd`: carpeta de la pestaña.
  pub fn comment_text(diff: &Diff, rows: &[Row], sel: (usize, usize), cwd: &Path, comment: &str) -> Option<String>
  impl State { pub fn open_comment(&mut self), pub fn comment: Option<String> /* lo escrito; None = cerrado */ }
  // debug: `diff comment <texto>` (abre, escribe y envía como Enter)
  ```

- [ ] **Step 1: Pruebas que fallan**
  ```rust
  #[test] fn comentario_de_una_linea()     // a.rs línea nueva 120 → "a.rs:120 revisa esto"
  #[test] fn comentario_de_un_rango()      // 120..125 → "a.rs:120-125 …"
  #[test] fn comentario_de_linea_quitada() // → "a.rs:120 (línea quitada: «fn vieja()») …"; texto de 100 caracteres recortado a 80 con «…»
  #[test] fn ruta_relativa_a_la_pestana()  // raíz /r, archivo sub/x.rs, cwd /r/sub → "x.rs:3 …"; cwd /r/otra → "/r/sub/x.rs:3 …"
  #[test] fn vacio_no_pega()               // comment "  " → None
  ```
- [ ] **Step 2: Correr y ver que fallan.**
- [ ] **Step 3: Implementar** la fila de comentario (alto de una fila, bajo la última línea de la selección; el campo toma el foco de egui y con eso el panel suelta sus teclas por `diff_free`; Enter envía, Esc cancela), el pegado (`Session::paste` + `\n` o espacio según `bracketed`), el aviso sin agente y el pie (textos de Global Constraints).
- [ ] **Step 4: Correr** — `cargo test` → PASS.
- [ ] **Step 5: Comprobar con el guion** — `ZDOTDIR` vacío y un `claude` falso en el `PATH` (`#!/bin/sh` que activa el pegado entre corchetes con `printf '\033[?2004h'` y copia su entrada a un archivo del scratchpad con `cat >`): lanzar `claude`, `diff open`, `diff select` en una línea, `diff comment revisa esto`, `diff extend 2`, `diff comment y esto`, `wait 500`, `shot 1`; el archivo tiene las dos líneas con su formato exacto. En una pestaña sin agente: `diff comment hola` → `shot 2` con el aviso y nada escrito en el prompt.
- [ ] **Step 6: Commit** — `feat: c comenta una línea del diff al agente de la pestaña`

### Task 4: Documentar y cerrar la fase

**Files:**
- Modify: `AGENTS.md` (pasos `diff stage|select|extend|comment`; en «Panel de cambios»: cómo se sabe qué está preparado, cómo se prepara, el comentario y su formato, el coste medido de `load` con los dos diffs nuevos), `README.md` (las teclas `s` y `c` si el README las describe)

- [ ] **Step 1:** Actualizar `AGENTS.md` y `README.md` con lo de arriba, con las cifras de la Task 1 (cómo se midió y qué salió).
- [ ] **Step 2:** `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test` → limpios.
- [ ] **Step 3: Commit** — `docs: acciones del panel de cambios en AGENTS.md`
