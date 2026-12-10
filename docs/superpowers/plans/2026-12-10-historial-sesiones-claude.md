# Retomar sesiones de Claude Code (⌘O): plan de implementación

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Un cuadro flotante (⌘O) que lista las sesiones recientes de Claude Code con título, carpeta, rama y última actividad, las filtra al escribir y retoma la elegida en su carpeta.

**Architecture:** `src/recent.rs` nuevo: parte pura (leer el principio y el final de cada `.jsonl`, filtrar, agrupar, decidir el estado de cada fila) y un hilo `Scanner` encendido con `switch::Switch` solo mientras el cuadro está abierto, que publica las filas en un `Arc<Mutex<…>>`. El cuadro es una variante nueva de `Overlay` dibujada con `modal` en `overlay.rs`; retomar reutiliza `new_tab`, `run_when_ready`, `focus_session` y `claude::resume_command`.

**Tech Stack:** Rust 2024, egui 0.37 con el pintor Metal propio, `serde_json` (dependencia nueva, sin red).

**Spec:** `docs/superpowers/specs/2026-12-09-historial-sesiones-claude-design.md`

## Global Constraints

- Código, comentarios, commits y documentación en español; textos de interfaz en español e inglés (`src/i18n/`).
- Ninguna conexión de red nueva; nada escrito en `~/.claude`; ninguna copia en disco de títulos, mensajes o rutas.
- Nada de lectura de disco en el hilo de la interfaz; con el cuadro cerrado, el hilo no despierta (regla 5).
- Al ejecutar la app para probar: `COLIBRI_CONFIG` y `COLIBRI_STATE` temporales, `COLIBRI_CLAUDE_PROJECTS` con sesiones inventadas, `COLIBRI_LAZY=1`; nunca traer la ventana al frente ni mandar pulsaciones reales (regla 7).
- El id de sesión es el nombre del archivo sin `.jsonl` y pasa por `claude::safe_id`; la carpeta va como cwd de la pestaña, nunca dentro de una orden.
- Título: último `customTitle`; si no, último `aiTitle`; si no, el primer mensaje entre «…». Sin título ni primer mensaje → la sesión no sale.
- Carpeta = el **primer** `cwd` del archivo. Final leído: últimos 64 KB. Principio: hasta tener cwd y primer mensaje, con tope de 1 MB. Primer mensaje recortado a una línea de 200 caracteres.
- Grupos: «Hoy», «Ayer», «Últimos 7 días», «Anteriores» (en: «Today», «Yesterday», «Last 7 days», «Older»).
- Tecla por defecto `cmd+o`, campo `claude_sessions`; texto de la acción «Retomar sesión de Claude…» / «Resume Claude Session…».
- Antes de dar algo por terminado: `cargo fmt`, `cargo clippy --all-targets` sin avisos nuevos, `cargo test`.

## Review Focus

- Una línea a medias al final del archivo (Claude escribiendo en ese momento) no rompe la lectura ni hace desaparecer la sesión → prueba `final_con_linea_cortada` (Task 1).
- Un archivo que se borra o se trunca entre abrir el cuadro dos veces (limpieza de 30 días de Claude) desaparece de la lista sin error → prueba `quita_las_que_ya_no_estan` (Task 2).
- `~/.claude/projects` no existe (Claude nunca usado) → lista vacía y «No hay sesiones de Claude Code», sin pánico → prueba `carpeta_inexistente_da_lista_vacia` (Task 2).
- Una carpeta de proyecto con nombre o ruta que lleva espacios, comillas o `;` no llega a ninguna orden → prueba `la_orden_no_lleva_la_carpeta` (Task 3).
- Contenido con escapes JSON (`\n`, `\"`, `á`) y mensajes de varias líneas se ve en una línea limpia → prueba `primer_mensaje_en_una_linea` (Task 1).

---

### Task 1: Parte pura de lectura y filtro (`src/recent.rs`)

**Files:**
- Create: `src/recent.rs`
- Modify: `Cargo.toml` (`serde_json = "1"` en `[dependencies]`), `src/main.rs` (`mod recent;`), `src/claude.rs:43` (`safe_id` → `pub(crate)`), `src/i18n/chrome.rs:77-91` (días en `ago`)

**Interfaces:**
- Produces:
  - `pub struct Head { pub cwd: Option<PathBuf>, pub branch: Option<String>, pub first: Option<String> }`
  - `pub fn head(reader: impl BufRead) -> Head` (para en cuanto tiene `cwd` y `first`, o a 1 MB leído)
  - `pub fn tail_title(bytes: &[u8], whole_file: bool) -> Option<String>` (`whole_file` = el trozo empieza en el byte 0; si no, descarta la primera línea)
  - `#[derive(Clone, Debug, PartialEq)] pub struct Past { pub id: String, pub dir: PathBuf, pub branch: Option<String>, pub title: Option<String>, pub first: Option<String>, pub modified: SystemTime }`
  - `impl Past { pub fn label(&self) -> String }` (título, o `«primer mensaje»`)
  - `pub fn matches(p: &Past, query: &str) -> bool` (palabras con `agents::fold`, todas en título + primer mensaje + `proc::base_name(dir)` + rama)
  - `#[derive(Clone, Copy, PartialEq, Debug)] pub enum Day { Today, Yesterday, Week, Older }`
  - `pub fn day(modified: SystemTime, now: SystemTime, utc_offset_secs: i64) -> Day` (por día de calendario local)
  - `pub fn sorted(v: &mut [Past])` (más reciente primero)

- [ ] **Step 1: Escribir las pruebas** en `src/recent.rs` (`#[cfg(test)] mod tests`), con líneas JSON compactas como las de Claude:
  - `lee_el_primer_cwd_y_mensaje`: líneas `{"type":"user","cwd":"/a","gitBranch":"main","message":{"role":"user","content":"<command-name>/x</command-name>"}}`, luego `{"type":"user","isSidechain":true,"cwd":"/a","message":{"content":"de subagente"}}`, luego `{"type":"user","cwd":"/a","message":{"content":[{"type":"tool_result"},{"type":"text","text":"hola mundo"}]}}`, luego otra con `"cwd":"/b"`. `head(..)` == `Head { cwd: Some("/a"), branch: Some("main"), first: Some("hola mundo") }`.
  - `primer_mensaje_en_una_linea`: contenido `"línea uno\nlínea \"dos\"á"` → `first == Some("línea uno línea \"dos\"á")`; un texto de 500 caracteres → 200 caracteres + `…`.
  - `titulo_personal_gana`: `tail_title` con `ai-title` «A», `custom-title` «C», `ai-title` «B» → `Some("C")`; solo `ai-title` «A» y «B» → `Some("B")`; nada → `None`.
  - `final_con_linea_cortada`: trozo `"\"aiTitle\":\"roto\"}\n{\"type\":\"ai-title\",\"aiTitle\":\"Bueno\"}\n{\"type\":\"ai-ti"` con `whole_file=false` → `Some("Bueno")`; el mismo sin la primera línea y `whole_file=true` → `Some("Bueno")`.
  - `filtra_sin_tildes_y_por_palabras`: `Past` con título «Reintentos de notificación», dir `/x/deliverynotifications-or`, rama `feat/reintentos`: `matches(p,"notificacion delivery")` true; `"NOTIF reint"` true; `"pagos"` false; `""` true.
  - `grupos_por_dia`: con `utc_offset_secs = -5*3600` y `now` = 2026-12-10 00:30 local: 00:10 → `Today`; 2026-12-09 23:50 → `Yesterday`; hace 3 días → `Week`; hace 8 días → `Older`.
  - En `src/i18n/chrome.rs`, prueba existente de textos (o nueva `ago_con_dias`): `ago_es(3*86400)` == `"3 d"`, `ago_en(3*86400)` == `"3 d"`, `ago_es(5*3600)` sigue `"5 h"`.

- [ ] **Step 2: Correr y ver que fallan**

Run: `cargo test recent:: ago_con_dias`
Expected: FAIL (no compila: `recent` no existe)

- [ ] **Step 3: Implementar** las firmas de Interfaces en `src/recent.rs`. Filtro previo por bytes antes de `serde_json::from_slice` (solo líneas que contienen `"cwd"`, `"type":"user"`, `"ai-title"` o `"custom-title"`); una línea que no se lee se ignora. En `chrome.rs`, `86400..` → `format!("{} d", secs / 86400)` en los dos idiomas. Añadir `serde_json = "1"`, `mod recent;` y `pub(crate) fn safe_id`.

- [ ] **Step 4: Correr y ver que pasan**

Run: `cargo test recent:: && cargo test i18n`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock src/recent.rs src/main.rs src/claude.rs src/i18n/chrome.rs
git commit -m "feat: leer título, carpeta y primer mensaje de las sesiones de Claude Code"
```

### Task 2: Recorrido de la carpeta y hilo (`Scanner`)

**Files:**
- Modify: `src/recent.rs`

**Interfaces:**
- Consumes: `head`, `tail_title`, `Past`, `sorted`, `claude::safe_id` (Task 1); `switch::Switch`; `crate::shell::wake_all()`.
- Produces:
  - `pub fn projects_dir() -> Option<PathBuf>` (`COLIBRI_CLAUDE_PROJECTS` o `~/.claude/projects`)
  - `pub struct Cache(HashMap<PathBuf, (SystemTime, u64, Option<Past>)>)` con `Default`
  - `pub fn scan(dir: &Path, cache: &mut Cache) -> Vec<Past>` (solo `<dir>/*/*.jsonl`; relee solo si cambió mtime o tamaño; quita del caché lo que ya no está; devuelve ordenado)
  - `pub struct Scanner { pub data: Arc<Mutex<Option<Vec<Past>>>>, pub switch: Arc<Switch> }` (`None` = aún no leyó nada)
  - `impl Scanner { pub fn start() -> Self }` (hilo `colibri-recent`: cuando el switch se enciende, `scan` una vez, publica si cambió y `wake_all()`; después `sw.wait(Duration::from_secs(3600))`; apagado no despierta)

- [ ] **Step 1: Escribir las pruebas** (carpeta temporal en `std::env::temp_dir()` con nombre único, borrada al final):
  - `lee_solo_el_primer_nivel`: `p1/aaaa-1111.jsonl` (válido), `p1/aaaa-1111/subagents/x.jsonl`, `p1/mal;id.jsonl`, `p2/vacia.jsonl` (sin título ni mensaje) → un solo `Past` con `id == "aaaa-1111"`.
  - `usa_el_cache`: segundo `scan` sin cambios devuelve lo mismo; tras añadir al archivo una línea `custom-title` «Nuevo» (cambia el tamaño) el título pasa a «Nuevo».
  - `quita_las_que_ya_no_estan`: borrar el archivo y volver a `scan` → lista vacía y caché vacío.
  - `carpeta_inexistente_da_lista_vacia`: `scan(Path::new("/no/existe"), ..)` → `vec![]`.
  - `archivo_grande_lee_el_final`: un archivo con 2 MB de líneas `{"type":"assistant"}` entre el primer mensaje y un `ai-title` final → título correcto.

- [ ] **Step 2: Correr y ver que fallan**

Run: `cargo test recent::`
Expected: FAIL (no compila: `scan` no existe)

- [ ] **Step 3: Implementar** `projects_dir`, `Cache`, `scan` y `Scanner::start` en `src/recent.rs`, como `procs::Monitor::start` (mismo uso de `Switch`). El final se lee con `seek` a `len - 64 KiB`.

- [ ] **Step 4: Correr y ver que pasan**

Run: `cargo test recent::`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/recent.rs
git commit -m "feat: hilo que recorre las sesiones de Claude Code solo con el cuadro abierto"
```

### Task 3: Estado de cada fila y qué hace Enter

**Files:**
- Modify: `src/recent.rs`

**Interfaces:**
- Consumes: `Past` (Task 1); `claude::Running`, `claude::resume_command`.
- Produces:
  - `pub struct OpenTab { pub id: u64, pub session: String, pub pid: i32 }` (pestaña de Colibrí con Claude en marcha: `Session::id`, `Session::claude`)
  - `#[derive(Clone, Debug, PartialEq)] pub enum RowState { InTab(u64), OtherTerminal, Background, MissingDir, Normal }`
  - `pub fn state(p: &Past, tabs: &[OpenTab], live: &[claude::Running], dir_exists: bool) -> RowState` (orden del spec: tab > otra terminal interactiva cuyo pid no es de una pestaña > `bg` con esa sesión > carpeta inexistente > normal)
  - `#[derive(Clone, Debug, PartialEq)] pub enum Action { Focus(u64), Open { dir: Option<PathBuf>, command: String }, Nothing }`
  - `pub fn action(p: &Past, st: &RowState, live: &[claude::Running], dir_exists: bool) -> Action` (`InTab(id)` → `Focus(id)`; `Background` → `Open { dir: dir_exists.then(|| p.dir.clone()), command: resume_command(&p.id, "", live) }`; `MissingDir`/`OtherTerminal` → `Nothing`; `Normal` → `Open { dir: Some(p.dir.clone()), command: resume_command(&p.id, "", live) }`)

- [ ] **Step 1: Escribir las pruebas**:
  - `orden_de_estados`: con `live` = interactiva pid 10 sesión `s1` + `bg` sesión `s1` job `j1`; `tabs` = `[OpenTab{id:7, session:"s1", pid:10}]` → `InTab(7)`; sin tabs → `OtherTerminal`; `live` solo con el `bg` → `Background`; nada vivo y `dir_exists=false` → `MissingDir`; nada vivo y existe → `Normal`.
  - `background_sin_carpeta_abre_igual`: `Background` con carpeta inexistente → `Open { dir: None, command: "claude attach j1" }`.
  - `normal_retoma`: `Open { dir: Some("/a"), command: "claude --resume s1" }`.
  - `la_orden_no_lleva_la_carpeta`: `Past` con dir `/tmp/a b;rm -rf ~` → `command == "claude --resume s1"` y la carpeta solo en `dir`.

- [ ] **Step 2: Correr y ver que fallan**

Run: `cargo test recent::`
Expected: FAIL (no compila)

- [ ] **Step 3: Implementar** `OpenTab`, `RowState`, `state`, `Action`, `action` con las firmas de Interfaces.

- [ ] **Step 4: Correr y ver que pasan**

Run: `cargo test recent::`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/recent.rs
git commit -m "feat: estado de cada sesión y orden para retomarla"
```

### Task 4: El cuadro, la acción ⌘O y sus entradas

**Files:**
- Modify: `src/overlay.rs` (variante `Overlay::Sessions { query: String, sel: usize }`, `sessions_ui`, entrada en `palette_items`), `src/main.rs` (`Cmd::ClaudeSessions`, rama en `App::run`, fila en `Keys::new`, entrada en `menu_spec` tras `reopen_closed`, campo `recent: recent::Scanner` en `App` arrancado en el constructor, `self.recent.switch.set(..)` junto a la línea 3082 con «alguna ventana tiene `Overlay::Sessions`», paso `open sessions` en `Step::Open`), `src/config.rs` (`claude_sessions: String`, por defecto `"cmd+o"`), `src/agents.rs` (botón reloj junto a `folder_icon` en la franja superior, `clock_icon` dibujado a mano como `folder_icon`), `src/i18n/overlay.rs`, `src/i18n/menu.rs`, `src/i18n/agents.rs` (aviso del botón).

**Interfaces:**
- Consumes: `Scanner`, `Past`, `matches`, `day`, `state`, `action`, `OpenTab`, `RowState`, `Action` (Tasks 1–3); `modal`, `type_into`, `pressed`, `elided` (`overlay.rs`); `focus_session(id)`, `new_tab(ctx, Option<PathBuf>)`, `Session::run_when_ready(String)`, `claude::running()`; `i18n::t().chrome.ago`.
- Produces: `Cmd::ClaudeSessions`; textos `o.claude_sessions`, `o.sessions_loading` («Leyendo sesiones…»), `o.sessions_empty` («No hay sesiones de Claude Code»), `o.sessions_none` («Nada coincide»), `o.sessions_count: fn(usize, usize) -> String` («4 de 331»), `o.day_today/day_yesterday/day_week/day_older`, `o.in_tab` («abierta en una pestaña»), `o.other_terminal` («abierta en otra terminal»), `o.background` («en segundo plano»), `o.missing_dir` («la carpeta ya no existe»), pies `o.foot_resume` («↵ retomar»), `o.foot_focus` («↵ ir a la pestaña»), `o.foot_open` («↵ abrir»), y en inglés lo equivalente.

- [ ] **Step 1: Prueba de textos**: en la prueba de i18n de `overlay.rs` (o nueva `textos_de_sesiones`), `(texts(Lang::Es).overlay.sessions_count)(4, 331) == "4 de 331"` y `(texts(Lang::En).overlay.sessions_count)(4, 331) == "4 of 331"`.

- [ ] **Step 2: Correr y ver que falla**

Run: `cargo test textos_de_sesiones`
Expected: FAIL (no compila)

- [ ] **Step 3: Implementar** la acción y el cuadro según «Qué se ve» y «Objetivos» del spec: mismo ancho y aspecto que la paleta, filas de dos líneas (título a la izquierda y `ago` a la derecha; abajo carpeta · rama o la etiqueta del estado), cabeceras de grupo, contador arriba a la derecha, pie según el estado de la elegida, fila atenuada para `MissingDir`, punto `pal.done` para `InTab`. La carpeta se enseña como ruta abreviada con `~` si otra fila visible tiene el mismo nombre de carpeta. `dir_exists` se calcula una vez por lista recibida (no en cada cuadro). ↑/↓ con vuelta y desplazamiento a la elegida; cambiar lo escrito vuelve a 0; Enter o clic ejecutan `action`; Esc cierra. `Action::Open` → `new_tab(ctx, dir)` y, si se abrió, `run_when_ready(command)` en la activa; `Action::Focus(id)` → `focus_session(id)`; tras actuar, el cuadro se cierra.

- [ ] **Step 4: Correr pruebas y lint**

Run: `cargo fmt && cargo clippy --all-targets && cargo test`
Expected: PASS, sin avisos nuevos

- [ ] **Step 5: Verificar con el guion** (regla 8). Preparar en el scratchpad una carpeta `proj` con tres sesiones inventadas (una normal en una carpeta que existe, una con `cwd` inexistente, una con `custom-title`) y correr:

```sh
printf 'wait 800\nopen sessions\nwait 400\nshot /ruta/scratchpad/sesiones.bmp\nkey n\nkey o\nwait 200\nshot /ruta/scratchpad/sesiones-filtro.bmp\nkey enter\nwait 1500\nshot /ruta/scratchpad/retomada.bmp\nquit\n' > pasos.txt
COLIBRI_LAZY=1 COLIBRI_SCRIPT=pasos.txt COLIBRI_CONFIG=/ruta/tmp/config.toml COLIBRI_STATE=/ruta/tmp/session.toml COLIBRI_CLAUDE_PROJECTS=/ruta/scratchpad/proj PATH=/ruta/scratchpad/bin:$PATH cargo run
```

(`/ruta/scratchpad/bin/claude` = `#!/bin/sh` + `sleep 30`.) Expected: en `sesiones.bmp` las tres filas con su grupo, la de carpeta inexistente atenuada; en `sesiones-filtro.bmp` solo las que contienen «no»; en `retomada.bmp` una pestaña nueva en la carpeta de la sesión con `claude --resume <id>` ejecutado. Mirar las tres capturas.

- [ ] **Step 6: Commit**

```bash
git add src/overlay.rs src/main.rs src/config.rs src/agents.rs src/i18n/
git commit -m "feat: cuadro para retomar sesiones de Claude Code (⌘O)"
```

### Task 5: Medidas y AGENTS.md

**Files:**
- Modify: `AGENTS.md`

- [ ] **Step 1: Medir con los datos reales, solo leyendo** (regla 6). Prueba temporal `#[ignore]` o binario de ejemplo que llama a `recent::scan(&projects_dir().unwrap(), &mut cache)` dos veces e imprime solo número de sesiones y tiempos. Run: `cargo test --release recent::medir -- --ignored --nocapture`. Apuntar primera y segunda pasada. Luego, con la app abierta y el cuadro abierto y cerrado: `footprint -p <pid>` antes y después, y `top -l 20 -s 1 -pid <pid> -stats csw` con el cuadro cerrado (sin despertares nuevos). No imprimir ni guardar títulos ni mensajes.

- [ ] **Step 2: Documentar** en AGENTS.md: `recent.rs` en «Arquitectura»; `open sessions` en el guion; `COLIBRI_CLAUDE_PROJECTS` en las variables; entrada en «Cosas que no se ven…» con el formato de `~/.claude/projects` (id = nombre del archivo, primer `cwd`, título repetido al final en los últimos 32 KB, `customTitle` gana), por qué solo principio y final, el orden de los estados, y las medidas del Step 1 con cómo se tomaron.

- [ ] **Step 3: Comprobación final**

Run: `cargo fmt --check && cargo clippy --all-targets && cargo test`
Expected: PASS

- [ ] **Step 4: Commit**

```bash
git add AGENTS.md
git commit -m "docs: retomar sesiones de Claude Code en AGENTS.md, con medidas"
```
