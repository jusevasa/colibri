# Panel de revisión de cambios — fase 1 (solo lectura) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Un panel a la derecha de la terminal que muestra, en vivo, el diff de los cambios locales sin commit del repositorio de la pestaña activa (archivos plegables, tramos sin cambios plegados y desplegables, navegación con teclado), abierto con ⌘⇧D o con un clic en la caja `± N +A −B` del prompt.

**Architecture:** `src/diff.rs` obtiene y parsea el diff con el `git` del sistema en un hilo que se lanza solo cuando hace falta y termina (`diff::Watch`, calcado de `git::Watch`). `src/diff_view.rs` aplana el diff en filas de alto fijo (modelo puro, probado) y las dibuja con `ScrollArea::show_rows`, así que solo se pintan las visibles. `main.rs` lo integra como el panel de Puertos/Procesos, con el que se excluye.

**Tech Stack:** Rust 2024, egui 0.37 (`Painter`, `Panel`, `ScrollArea::show_rows`), `git` por línea de órdenes. Sin dependencias nuevas en esta fase.

**Spec:** `docs/superpowers/specs/2026-12-10-panel-revision-diff-design.md` (esta fase es su punto 1 de «Fases»; `s`, `c`, resaltado y edición NO entran).

## Global Constraints

- Código, comentarios, commits y docs en español; textos de interfaz en español e inglés (`src/i18n/`), los dos o no compila.
- Sin dependencias nuevas ni conexiones de red (regla 2 de `AGENTS.md`).
- Nada de código de Warp (AGPL), solo la técnica (regla 3).
- Repintado bajo demanda: sin repintados continuos ni hilos vivos en reposo (regla 5). Al terminar el hilo de fondo, `shell::wake_all()`.
- Todo `git` con `--no-optional-locks`, `-c core.quotePath=false`, stdin y stderr a null, como `git.rs`.
- Qué se compara: `git diff HEAD` (preparado y no preparado juntos) + archivos sin seguir (`git ls-files --others --exclude-standard`). Sin commits: contra el árbol vacío `4b825dc642cb6eb9a060e54bf8d69288fbee4904`.
- Contexto de 3 líneas (`-U3`), `--no-color --no-ext-diff`.
- Límites: archivo con más de 3.000 líneas cambiadas → `big` (sale plegado con «diff grande: mostrar»). Archivo sin seguir de más de 1 MB o binario (NUL en los primeros 8 KB) → no se lee.
- Recalcular: al abrir, al cambiar de pestaña/carpeta, al pasar el agente de la pestaña de trabajando a terminado (urgentes, sin esperar) y con el panel abierto cuando cambia `Session::activity` **sin congelar**, con hueco mínimo de 3 s. Con el panel cerrado, nada nuevo corre.
- La caja de la barra: `± N +A −B` con `+A −B` de `git diff HEAD --numstat` (solo archivos seguidos), calculado en la misma pasada del hilo de `git::Watch`.
- Panel en el lado contrario al de los agentes, en el hueco de Puertos/Procesos y excluyente con ellos. Ampliado ocupa el `CentralPanel` en lugar de la terminal.
- Atajo `toggle_diff`, por defecto `"cmd+shift+d"`.
- Antes de dar algo por terminado: `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test` (regla 9). Toda afirmación de rendimiento dice cómo se midió (regla 6).
- Al probar la app: `COLIBRI_SCRIPT` + `COLIBRI_CONFIG` temporal, sin traer ventanas al frente ni mandar teclas reales (regla 7).

## Review Focus

- Repositorio sin ningún commit: debe mostrar los archivos como nuevos, no «no es un repositorio» (prueba en Task 1).
- Pestaña en una subcarpeta del repositorio: rutas relativas a la raíz y tramos sin cambios leídos de `raíz/ruta`, no de la carpeta de la pestaña (prueba en Task 1 y Task 3).
- Llega un diff nuevo mientras se lee a media lista: la línea que se estaba viendo sigue a la vista aunque cambie el número de filas por encima (prueba en Task 3).
- Rutas con espacios y acentos, renombrados y archivos sin salto de línea final: se ven con su nombre real y sin la línea `\ No newline at end of file` (prueba en Task 1).
- Carpeta que no es repositorio o sin `git` en el `PATH`: «Esta carpeta no es un repositorio git», sin hilos reintentando cada cuadro (prueba en Task 4).

---

### Task 1: Datos del diff (`src/diff.rs`)

**Files:**
- Create: `src/diff.rs`
- Modify: `src/main.rs` (añadir `mod diff;`)
- Test: `src/diff.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Produces:
  ```rust
  pub enum Kind { Context, Added, Removed }
  pub struct Line { pub kind: Kind, pub old: Option<u32>, pub new: Option<u32>, pub text: String }
  pub struct Hunk { pub old_start: u32, pub new_start: u32, pub new_len: u32,
                    pub context: String /* texto tras el segundo @@, recortado */, pub lines: Vec<Line> }
  pub enum Status { Modified, Added, Deleted, Renamed { from: String }, Untracked }
  pub struct File { pub path: String /* relativa a la raíz */, pub status: Status,
                    pub binary: bool, pub big: bool, pub added: usize, pub removed: usize,
                    pub hunks: Vec<Hunk> }
  pub struct Diff { pub root: PathBuf, pub files: Vec<File> }
  impl Diff { pub fn totals(&self) -> (usize, usize, usize) /* archivos, +, − */ }
  pub fn parse(text: &str) -> Vec<File>          // salida de `git diff -U3`
  pub fn root(dir: &Path) -> Option<PathBuf>     // `git rev-parse --show-toplevel`
  pub fn load(dir: &Path) -> Option<Diff>        // None = no es repo o no hay git
  pub const BIG_LINES: usize = 3_000;
  pub const MAX_UNTRACKED: u64 = 1 << 20;
  ```
  Derivar `Clone, Debug, PartialEq` en todos; `Kind`, `Status` también `Eq`.

- [ ] **Step 1: Escribir las pruebas que fallan**

  Un ayudante `repo() -> PathBuf` crea una carpeta en `std::env::temp_dir()` con nombre único (pid + contador), corre `git init -q`, `git config user.email t@example.com`, `git config user.name t`, `git config commit.gpgsign false`. Pruebas:

  ```rust
  #[test] fn parsea_modificado_con_contexto() {
      let f = &parse(MODIFICADO)[0];          // texto fijo: un bloque @@ -1,4 +1,5 @@ fn main() {
      assert_eq!(f.path, "src/a.rs");
      assert_eq!((f.added, f.removed), (2, 1));
      assert_eq!(f.hunks[0].context, "fn main() {");
      assert_eq!(f.hunks[0].lines.iter().filter(|l| l.kind == Kind::Context).count(), 3);
      let add = f.hunks[0].lines.iter().find(|l| l.kind == Kind::Added).unwrap();
      assert_eq!((add.old, add.new), (None, Some(2)));
  }
  #[test] fn sin_salto_final_no_es_una_linea()   // `\ No newline at end of file` no aparece en lines
  #[test] fn renombrado_y_borrado()              // Status::Renamed{from:"viejo.txt"} path "nuevo.txt"; Status::Deleted
  #[test] fn binario()                           // "Binary files a/x.png and b/x.png differ" → binary, sin hunks
  #[test] fn ruta_con_espacios_y_acentos()       // repo real: archivo "mis notas/canción.md" modificado → path exacto
  #[test] fn repo_sin_commits() {                // repo real sin commit, un archivo "a.txt" con 2 líneas
      let d = load(&dir).unwrap();
      assert_eq!(d.files[0].status, Status::Untracked);
      assert_eq!(d.totals(), (1, 2, 0));
  }
  #[test] fn sin_seguir_entra_entero()           // repo con commit + "nuevo.txt" (3 líneas) → Untracked, added 3, un hunk new_start 1
  #[test] fn sin_seguir_grande_o_binario_no_se_lee() // 1 MB + 1 byte → big; con un NUL → binary; ambos sin hunks
  #[test] fn diff_grande_se_marca()              // archivo seguido con 3.001 líneas añadidas → big == true, hunks conservados
  #[test] fn desde_una_subcarpeta() {            // load(&dir.join("sub")) → root == dir canónico, path "sub/x.txt"
  }
  #[test] fn fuera_de_un_repo() { assert!(load(&std::env::temp_dir().join("colibri-no-repo-…")).is_none()); }
  ```

- [ ] **Step 2: Correr y ver que fallan**

  Run: `cargo test diff::tests`
  Expected: no compila (`parse`, `load`… no existen).

- [ ] **Step 3: Implementar `parse`, `root` y `load`**

  - `parse`: una pasada por líneas. Un archivo empieza en `diff --git`; la ruta sale de `+++ b/…` (o de `--- a/…` si es `/dev/null`, borrado), de `rename from`/`rename to`, o, para binarios sin `+++`, de la línea `Binary files a/… and b/… differ`. Una ruta entre comillas dobles se desescapa (`\"`, `\\`, `\t`, `\n` y octales `\ooo` como bytes UTF-8). Las líneas `+`/`-`/` ` llevan sus números contando desde `@@ -a,b +c,d @@`; `\` se descarta. `added`/`removed` se cuentan aquí; `big` = `added + removed > BIG_LINES`.
  - `load`: `root(dir)?`; base = `HEAD` si `git rev-parse --verify -q HEAD` sale bien, si no el árbol vacío; `git diff <base> -U3 --no-color --no-ext-diff` desde la raíz → `parse`; luego `git ls-files -z --others --exclude-standard`, y por cada uno, `File { status: Untracked, … }` leyendo el archivo según los límites (un único hunk con todas sus líneas como `Added`, `new_start` 1). Salida no UTF-8 con `String::from_utf8_lossy`.

- [ ] **Step 4: Correr y ver que pasan**

  Run: `cargo test diff::tests`
  Expected: todas PASS.

- [ ] **Step 5: Commit**

  ```bash
  git add src/diff.rs src/main.rs
  git commit -m "feat: datos del diff para el panel de revisión (git diff HEAD + archivos sin seguir)"
  ```

### Task 2: `± N +A −B` en la caja del prompt

**Files:**
- Modify: `src/git.rs` (`Info`, `changes`, pruebas)
- Modify: `src/session.rs:626` (`chip_cells`), `stamp_prompt` y su llamada en `src/main.rs:3525`
- Modify: `src/main.rs:3720-3726` (`prompt_chips`: colores por trozo)

**Interfaces:**
- Consumes: nada de Task 1 (numstat se parsea aquí para no acoplar `git.rs` a `diff.rs`).
- Produces:
  ```rust
  // git.rs
  pub struct Info { pub branch: String, pub changes: Option<usize>, pub lines: Option<(usize, usize)> }
  impl Info { pub fn changes_text(&self) -> Option<String> }  // "21", o "21 +2549 −175" si lines != (0,0)
  fn parse_numstat(out: &str) -> (usize, usize)               // salida de --numstat -z; binarios ("-\t-") no suman
  // session.rs
  pub fn stamp_prompt(&mut self, branch: Option<&str>, changes: Option<&str>)
  ```

- [ ] **Step 1: Pruebas que fallan** (en `git.rs`)

  ```rust
  #[test] fn numstat_suma_y_salta_binarios() {
      assert_eq!(parse_numstat("3\t1\ta.rs\0-\t-\tlogo.png\0010\t0\t\0viejo\0nuevo\0"), (13, 1));
  }
  #[test] fn texto_de_la_caja() {
      let i = |c, l| Info { branch: "main".into(), changes: Some(c), lines: l };
      assert_eq!(i(0, Some((0, 0))).changes_text().as_deref(), Some("0"));
      assert_eq!(i(21, Some((2549, 175))).changes_text().as_deref(), Some("21 +2549 −175"));
      assert_eq!(i(3, None).changes_text().as_deref(), Some("3"));
  }
  ```
  (El tercer registro de la prueba de numstat es un renombrado con `-z`: cuenta, ruta vacía, y las dos rutas aparte.)

- [ ] **Step 2: Correr y ver que fallan** — `cargo test git::tests` → no compila.

- [ ] **Step 3: Implementar**

  En el hilo de `Watch::info`, junto a `changes(&dir)`, correr `git diff HEAD --numstat -z` (si falla, p. ej. sin commits, `lines: None`) y guardar `lines`. Mantener `lines` igual que `changes` al combinar con la rama recién leída. `chip_cells` recibe `Option<&str>` y usa el texto tal cual. En `prompt_chips`, para `CHIP_CHANGES` partir el texto por espacios: `± N` en `pal.ansi[3]` (o `pal.muted` si es `0`), `+A` en `pal.done`, `−B` en `pal.ansi[1]`, con un espacio de separación; el ancho de la caja es la suma de los tres trozos. La caja de cambios pasa a ser pulsable (`button` devuelve `Some(session::CHIP_CHANGES)`); hasta la Task 5, el clic no hace nada (en `main.rs`, `chip_clicked` con `CHIP_CHANGES` no llama a `open_picker`).

- [ ] **Step 4: Correr** — `cargo test` → PASS (incluidas las pruebas existentes de `chip_cells`/`session`).

- [ ] **Step 5: Comprobar con una captura**

  Guion en un repo temporal con un cambio: `wait 1500` / `shot /…/scratchpad/caja.bmp`. Se ve `± 1 +2 −1` con los tres colores.

- [ ] **Step 6: Commit** — `feat: la caja de cambios del prompt muestra líneas añadidas y quitadas`

### Task 3: Modelo de la vista (`src/diff_view.rs`, parte pura)

**Files:**
- Create: `src/diff_view.rs`
- Modify: `src/main.rs` (`mod diff_view;`)
- Test: `src/diff_view.rs`

**Interfaces:**
- Consumes: `diff::{Diff, File, Hunk, Line, Kind}` (Task 1).
- Produces:
  ```rust
  #[derive(Clone, Copy, Debug, PartialEq)]
  pub enum Row {
      File(usize),                                   // cabecera del archivo i
      Gap { file: usize, hunk: usize, lines: u32 },  // tramo sin cambios antes del bloque `hunk`
      Shown { file: usize, new: u32 },               // línea de un tramo desplegado (número del lado nuevo)
      Line { file: usize, hunk: usize, line: usize },
      Big(usize),                                    // «diff grande: mostrar»
      Binary(usize),
  }
  #[derive(Default)]
  pub struct State {
      pub folded: HashSet<String>,          // rutas plegadas
      pub opened: HashSet<(String, u32)>,   // tramos desplegados: (ruta, new_start del bloque siguiente)
      pub shown_big: HashSet<String>,
      pub sel: usize,                       // fila elegida
      pub focus: bool,                      // el teclado es del panel
      pub full: bool,                       // ampliado
      // + caché privada: filas, versión del diff con que se calcularon, contenidos leídos para tramos
  }
  impl State {
      pub fn rows(&mut self, diff: &Diff) -> &[Row]          // recalcula solo si cambió el diff o el estado
      pub fn anchor(&self, diff: &Diff) -> Option<(String, u32)>  // (ruta, línea nueva) de `sel`
      pub fn restore(&mut self, diff: &Diff, anchor: (String, u32))
      pub fn next_change(&mut self, diff: &Diff, forward: bool)  // n / p
      pub fn next_file(&mut self, diff: &Diff, forward: bool)    // ⌘↓ / ⌘↑
      pub fn step(&mut self, diff: &Diff, delta: isize)          // ↑ ↓
      pub fn toggle(&mut self, diff: &Diff)                      // Enter/clic sobre la fila elegida: pliega archivo, abre tramo, muestra grande
      pub fn gap_text(&mut self, diff: &Diff, file: usize, new: u32) -> String // lee raíz/ruta una vez y la guarda
  }
  ```
  Decisión: solo hay tramo antes de cada bloque (el primero cuenta `new_start - 1` líneas, los siguientes el hueco entre bloques); no hay tramo tras el último bloque (sin leer el archivo no se sabe cuántas líneas hay). Los archivos `big` salen plegados hasta `toggle`. Borrados y sin seguir no tienen tramos.

- [ ] **Step 1: Pruebas que fallan**

  Con un `Diff` construido a mano (dos archivos; el primero con bloques en `new_start` 5 y 60):
  ```rust
  #[test] fn filas_con_tramos() {
      // [File(0), Gap{0,0,4}, Line…(bloque 0)…, Gap{0,1,lines: 60 - fin del bloque 0}, Line…, File(1), …]
  }
  #[test] fn plegar_quita_las_filas_del_archivo()     // toggle en File(0) → solo File(0), File(1), …
  #[test] fn abrir_un_tramo_muestra_sus_lineas()      // toggle en Gap{0,1,n} → n filas Shown{0, …} consecutivas, numeradas
  #[test] fn grande_sale_plegado()                    // big → [File(i), Big(i)] hasta toggle
  #[test] fn n_y_p_saltan_al_inicio_de_cada_cambio()  // bloque con -,+,contexto,+ → n se detiene en el primer - y en el siguiente +, no en cada línea
  #[test] fn ancla_sobrevive_a_un_diff_nuevo() {
      // sel en la línea nueva 62 de "a.rs"; diff nuevo con un archivo más delante → restore → la fila elegida sigue siendo la 62 de "a.rs"
  }
  #[test] fn tramo_se_lee_de_la_raiz()                // repo temporal, diff cargado con load(raíz/sub) → gap_text lee raíz/ruta
  ```

- [ ] **Step 2: Correr y ver que fallan** — `cargo test diff_view::tests`.

- [ ] **Step 3: Implementar** las funciones de arriba. La caché de filas se invalida con un contador que `Watch` (Task 4) sube con cada diff nuevo y con cada cambio de `folded`/`opened`/`shown_big`. `rows` de un diff de ~20.000 líneas tiene que ir en un solo `Vec` reservado de antemano.

- [ ] **Step 4: Correr** — `cargo test diff_view::tests` → PASS.

- [ ] **Step 5: Commit** — `feat: modelo de filas del panel de revisión (plegar, tramos, navegación)`

### Task 4: Recalcular en vivo (`diff::Watch`)

**Files:**
- Modify: `src/diff.rs`
- Test: `src/diff.rs`

**Interfaces:**
- Consumes: `diff::load` (Task 1).
- Produces:
  ```rust
  pub enum Loaded { Pending, NotRepo, Ready(Arc<Diff>) }
  pub struct Watch { /* resultado Arc<Mutex<(PathBuf, u64 versión, Option<Arc<Diff>>)>>, running: Arc<AtomicBool>, pedido y hora */ }
  impl Watch {
      pub fn new() -> Self
      /// `activity`: la de la pestaña SIN congelar (`Session::activity`). `urgent`: abrir, cambio de
      /// pestaña o el agente acaba de terminar. Lanza `load` en un hilo si hace falta y respeta MIN_GAP.
      pub fn get(&mut self, ctx: &egui::Context, cwd: &Path, activity: u64, urgent: bool) -> (Loaded, u64 /* versión */)
  }
  pub const MIN_GAP: Duration = Duration::from_secs(3);
  ```
  Igual que `git::Watch`: un hilo por consulta, que termina; al acabar, `crate::shell::wake_all()`. Si queda una consulta pendiente por `MIN_GAP`, `ctx.request_repaint_after(resto)`. Un resultado `NotRepo` para la misma carpeta y actividad no se vuelve a pedir. En las pruebas, `egui::Context::default()`.

- [ ] **Step 1: Pruebas que fallan**

  ```rust
  #[test] fn carga_y_no_repite_sin_actividad() {
      // repo con un cambio; get(&ctx, dir, 1, true) → Pending; esperar (bucle de 10 ms, máximo 5 s) hasta Ready; versión v
      // get(&ctx, dir, 1, false) otra vez → Ready con la misma versión v y sin hilo lanzado (running == false)
  }
  #[test] fn fuera_de_un_repo_no_reintenta()     // NotRepo; la segunda llamada con la misma actividad no lanza hilo
  #[test] fn actividad_nueva_espera_el_hueco()   // tras un Ready, get(&ctx, dir, 2, false) antes de 3 s no lanza; con urgent sí
  ```

- [ ] **Step 2: Correr y ver que fallan** — `cargo test diff::tests`.
- [ ] **Step 3: Implementar `Watch`.**
- [ ] **Step 4: Correr** — PASS.
- [ ] **Step 5: Commit** — `feat: el diff del panel se recalcula en un hilo con la actividad de la pestaña`

### Task 5: El panel en la ventana

**Files:**
- Modify: `src/diff_view.rs` (añadir `pub fn show(ui: &mut egui::Ui, pal: &Palette, state: &mut State, loaded: &Loaded, branch: Option<&str>, font: &FontId) -> Action`)
- Modify: `src/main.rs` (`Cmd::ToggleDiff`, `App.show_diff`, `Win.diff: diff_view::State`, `Win.diff_watch: diff::Watch`, panel, exclusión, clic en la caja, menú)
- Modify: `src/config.rs` (`toggle_diff: "cmd+shift+d"` en `Shortcuts` y su `Default`)
- Modify: `src/overlay.rs:1327` (entrada de paleta)
- Modify: `src/i18n/chrome.rs`, `src/i18n/menu.rs`, `src/i18n/overlay.rs`

**Interfaces:**
- Consumes: `State`, `Row` (Task 3), `Watch`, `Loaded` (Task 4).
- Produces:
  ```rust
  pub enum Action { None, Close, ToggleFull }
  // main.rs
  fn set_diff(&mut self, on: bool)   // on → show_ports = show_procs = false, diff.focus = true; off → diff.focus = false, diff.full = false
  ```
  Textos nuevos (es / en):
  - menú y paleta `diff_panel`: «Panel de cambios» / «Changes Panel».
  - chrome: `diff_files: fn(usize) -> String` («1 archivo»/«21 archivos», «1 file»/«21 files»); `diff_unchanged: fn(u32) -> String` («1 línea sin cambios»/«37 líneas sin cambios», «1 unchanged line»/«37 unchanged lines»); `diff_big` «diff grande: mostrar» / «large diff: show»; `diff_binary` «binario» / «binary»; `diff_not_repo` «Esta carpeta no es un repositorio git» / «This folder is not a git repository»; `diff_clean` «Sin cambios» / «No changes»; `diff_loading` «Calculando cambios…» / «Computing changes…»; `diff_keys` «↑↓ desplazar   n p cambio   ⌘↑↓ archivo   esc cerrar» / «↑↓ scroll   n p change   ⌘↑↓ file   esc close»; `diff_full` «Ampliar» / «Expand»; `diff_close` «Cerrar  ⌘⇧D» / «Close  ⌘⇧D».

- [ ] **Step 1: Atajo, menú, paleta y textos**

  `Cmd::ToggleDiff` en el enum, en la lista de atajos (`(Cmd::ToggleDiff, &k.toggle_diff)`), en Visualización tras `Cmd::ToggleProcs` y en la paleta tras `procs_panel`. `Cmd::ToggleDiff => self.set_diff(!self.show_diff)`. `TogglePorts`, `ToggleProcs`, `TogglePanel` y los botones de sección llaman a `set_diff(false)` cuando abren algo. El panel arranca cerrado y no se guarda en la configuración.

- [ ] **Step 2: Dibujo**

  Tras el `Panel` de Puertos/Procesos, si `show_diff && !self.w.diff.full`: `egui::Panel::right("diff")` (o `left` con los agentes a la derecha), `default_size(520.0)`, `size_range(320.0..=1200.0)`, `resizable(true)`, fondo `pal.panel`, que llama a `diff_view::show`. Con `full`, el `CentralPanel` llama a `diff_view::show` en vez de `view::show` (la sesión sigue recibiendo salida). Antes de pintar, `self.w.diff_watch.get(&ctx, &cwd, s.activity, urgent)` con `urgent` = acabado de abrir, `cwd` o pestaña distinta de la anterior, o `busy` de la pestaña pasó de `true` a `false` (guardar el anterior en `Win`); al cambiar de versión, `anchor` antes y `restore` después.

  `show` pinta: cabecera de 40 pt (icono de rama a mano como en `prompt_chips`, rama, ruta de `diff.root` con `proc::pretty_path`, `diff_files` + `+A` en `pal.done` y `−B` en `pal.ansi[1]`, y los botones ⤢ y ✕ con `icon_button`); debajo `ScrollArea::vertical().show_rows(ui, row_h, rows.len(), …)` con `row_h` = alto de línea de la fuente `term` a `font_size - 1.0`. Cada fila:
  - `File`: chevron ⌄/›, ruta (renombrado `viejo → nuevo`), `+N −M`, y «binario» si toca.
  - `Line`: número del lado nuevo (o vacío en quitadas) en `pal.muted`, signo y texto; fondo `pal.done`/`pal.ansi[1]` con `gamma_multiply(0.12)` y una barra de 2 pt a la izquierda del mismo color sin atenuar.
  - `Gap`: ⇕, `diff_unchanged(n)` y el `context` del bloque siguiente en `pal.muted`, elidido.
  - `Shown`: como una línea de contexto.
  - La fila `sel` lleva `pal.selection` si el panel tiene el foco.
  - Pie de 26 pt con `diff_keys`.

  Estados: `Pending` sin diff previo → `diff_loading`; `NotRepo` → `diff_not_repo`; `Ready` sin archivos → `diff_clean`.

- [ ] **Step 3: Teclado, foco y caja**

  Un clic en el panel → `focus = true`; un clic en la terminal (`term_rect`) o `esc` → `false`. `self.w.diff.focus` entra en `typing` (main.rs, junto a `search_focus`), así la terminal no recibe las teclas. Con el foco, `show` consume `↑ ↓ n p Enter esc` y `⌘↑ ⌘↓` con `ctx.input_mut(|i| i.consume_key(..))` y mueve el scroll para que `sel` se vea. Un clic en una fila la elige; en `File`, `Gap` o `Big` además hace `toggle`. El clic en la caja `CHIP_CHANGES` → `set_diff(true)`.

- [ ] **Step 4: Pasos de guion** (`debug.rs` + `run_script`)

  `diff open|close|full` y `diff fold <n>` (pliega o despliega el archivo n), `diff gap <n>` (abre el tramo n, contando desde 0 entre todos los `Gap`). Lo demás se prueba con los `key` que ya existen (`key n`, `key cmd+down`, `key esc`).

- [ ] **Step 5: Comprobar con capturas**

  Repo temporal con: un `.rs` de 120 líneas con cambios en la línea 5 y la 90, un archivo renombrado, uno borrado, uno sin seguir, un `.png` y un archivo con 3.001 líneas añadidas. `COLIBRI_CONFIG` y `COLIBRI_STATE` temporales, `ZDOTDIR` vacío. Guion: `type cd <repo>\n`, `wait 1500`, `diff open`, `wait 800`, `shot …/1-panel.bmp`, `key n`, `key n`, `shot …/2-n.bmp`, `diff gap 1`, `shot …/3-tramo.bmp`, `diff fold 0`, `shot …/4-plegado.bmp`, `diff full`, `shot …/5-ampliado.bmp`, `ports`, `shot …/6-puertos.bmp` (el diff se cerró), `type cd /tmp\n`, `diff open`, `wait 800`, `shot …/7-no-repo.bmp`. Mirar cada captura y comprobar lo que dice el nombre.

- [ ] **Step 6: Commit** — `feat: panel de revisión de cambios (⌘⇧D), solo lectura`

### Task 6: Medir, documentar y cerrar la fase

**Files:**
- Modify: `AGENTS.md` (pasos `diff …` en «Probar la interfaz»; un párrafo **Panel de cambios** en «Arquitectura»: `diff.rs`, `diff_view.rs`, cuándo se recalcula y por qué la actividad sin congelar)

- [ ] **Step 1: Repintado en reposo** — con el panel abierto y sin salida en la pestaña: `COLIBRI_LAZY=1 COLIBRI_FPS=1` y un guion que abra el panel y espere 10 s. Expected: 0 cuadros/s tras abrirlo. `top -l 10 -s 1 -pid <pid> -stats csw`: los cambios de contexto no crecen respecto al panel cerrado.
- [ ] **Step 2: Diff grande** — un repo con ~20.000 líneas cambiadas en 40 archivos: medir con `Instant` (en stderr bajo `COLIBRI_FPS`) cuánto tarda `load` y cuánto `rows`, y que desplazar con `wheel 3000 2000` siga a 60 cuadros/s con `COLIBRI_FOCUSED`. Anotar las cifras para el PR.
- [ ] **Step 3: En vivo** — guion con un `claude` falso (script que escribe en un archivo del repo cada segundo durante 6 s y saca una línea por la terminal cada vez): con el panel abierto, la cabecera pasa por al menos dos totales distintos antes de que termine, y uno más justo al terminar.
- [ ] **Step 4: Comprobaciones del repo** — `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test`. Expected: sin avisos y todo PASS.
- [ ] **Step 5: Commit** — `docs: el panel de cambios en AGENTS.md`

El PR no se abre hasta que la persona lo pida; al pedirlo, el cuerpo lleva las cifras de los Steps 1–3.
