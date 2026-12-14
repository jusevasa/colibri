# Panel de cambios — fase 4 (edición) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Editar el código desde el panel de cambios, sobre las líneas del lado nuevo, con deshacer, guardado atómico con ⌘S y sin pisar lo que el agente haya escrito entretanto.

**Architecture:** Un módulo nuevo `src/diff_edit.rs` guarda, por archivo, una copia en memoria del archivo entero (`Buffer`): líneas, cursor, deshacer/rehacer, qué líneas se tocaron, y la huella del disco (tamaño + fecha) al empezar. Es puro y probado sin interfaz. `diff_view` lo usa: las filas del archivo en edición salen del diff de siempre, con las líneas del `Buffer` en lugar del texto del diff y las líneas nuevas o unidas reflejadas en su sitio; el diff no se recalcula hasta guardar. `main.rs` decide cuándo preguntar (guardar con el archivo cambiado fuera; cerrar panel, pestaña, ventana o salir con cambios sin guardar).

**Tech Stack:** Rust 2024, egui 0.37.

**Spec:** `docs/superpowers/specs/2026-12-10-panel-revision-diff-design.md` («Edición en el diff (fase 4)», «Verificación»).

## Global Constraints

- Editables: las líneas del lado nuevo (contexto, añadidas y las de tramos abiertos). Las quitadas no; los archivos binarios, `big`, `unread`, `heavy`, en conflicto, borrados o de más de `BIG_LINES` líneas tampoco.
- Mientras se edita, el diff **no se recalcula en memoria**: la línea tocada se ve en su sitio con una marca de «editada» (un trazo vertical en `pal.accent` en el margen izquierdo, en lugar de la barra verde/roja), y el diff real llega al guardar.
- **Entrar en edición** (*decisión del constructor*: escribir directamente chocaría con `n p s c`): `e` o doble clic sobre una línea editable. En edición, las teclas van al texto; Esc sale de la edición (los cambios siguen sin guardar) y devuelve las teclas del panel. El pie, en edición: es «←→↑↓ mover   ⌘Z deshacer   ⇧⌘Z rehacer   ⌘S guardar   esc dejar de editar», en «←→↑↓ move   ⌘Z undo   ⇧⌘Z redo   ⌘S save   esc stop editing»; fuera de edición se añade «e editar» / «e edit» tras «c comentar» / «c comment».
- Teclas de edición: caracteres y pegado (⌘V, varias líneas incluidas) insertan; Enter parte la línea; Retroceso borra, y al principio de una línea la une con la anterior; Supr borra hacia delante y al final une con la siguiente; ←→ por carácter (grafema no hace falta: por `char`); ↑↓ a la línea editable anterior/siguiente conservando la columna; ⌘←/⌘→ inicio/fin de línea; ⌘Z / ⇧⌘Z deshacen y rehacen dentro del archivo (escribir seguido cuenta como un paso; un salto de línea, un pegado o mover el cursor cierran el paso). Método de entrada y teclas muertas como en la terminal (`egui::Event::Ime` Preedit/Commit; el texto en composición se pinta subrayado en el cursor).
- La cabecera del archivo con cambios sin guardar muestra «● sin guardar» / «● unsaved» en `pal.accent` tras `+N −M`.
- ⌘S escribe el archivo del cursor (o, sin edición activa, el de la línea elegida si tiene cambios): a un temporal en la misma carpeta (`.<nombre>.colibri-<pid>`) y `rename`, conservando permisos y el final de línea (LF o CRLF, tal como se leyó) y si había o no salto final. Tras guardar, consulta urgente del diff.
- **No pisar al agente**: al empezar a editar un archivo se anotan tamaño y fecha de modificación. Si al guardar han cambiado, no se escribe y se pregunta: «El archivo cambió fuera. ¿Sobrescribir o descartar tus cambios?» con «Sobrescribir», «Descartar» y «Cancelar» (en: «The file changed on disk. Overwrite it or discard your changes?», «Overwrite», «Discard», «Cancel»). Mientras haya cambios sin guardar en un archivo, los diffs nuevos no sustituyen ese archivo (los demás sí).
- Cerrar el panel, cerrar la pestaña (⌘W o su botón), cerrar la ventana o salir (⌘Q) con cambios sin guardar pregunta antes: «Hay cambios sin guardar en N archivos.» con «Guardar», «Descartar» y «Cancelar» (en: «There are unsaved changes in N files.», «Save», «Discard», «Cancel»). «Guardar» aplica la protección de arriba a cada archivo. **Cambiar de pestaña no pregunta** (*decisión del constructor*: los cambios son de la pestaña y siguen ahí al volver; nada se pierde) — `park`/`shed` no sueltan los `Buffer`.
- Las preguntas son un `Overlay` nuevo (el patrón de `src/overlay.rs`), con teclado (←→/Tab entre botones, Enter elige, Esc = Cancelar).
- Textos en `src/i18n/` (es y en); español en código, comentarios y commits; repintado bajo demanda (el cursor no parpadea, o si parpadea, con `request_repaint_after` y solo con la ventana al frente y el panel con el teclado); sin dependencias nuevas.
- `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test`; reglas 6, 7, 8 y 10 de `AGENTS.md`.

## Review Focus

- El agente escribe el archivo mientras lo edito: al guardar sale la pregunta y no se pierde nada de ninguno de los dos hasta elegir (prueba en Task 1 y guion en Task 3).
- Archivo CRLF y archivo sin salto final: tras editar una línea y guardar, `git diff` muestra solo esa línea (prueba en Task 1).
- Partir y unir líneas en un tramo abierto y en una línea añadida; deshacer todo deja el `Buffer` igual al disco y la cabecera sin «● sin guardar» (prueba en Task 1 y Task 2).
- Llega un diff nuevo con cambios sin guardar: el archivo editado no cambia en pantalla, los demás sí (prueba en Task 2).
- ⌘Q con cambios sin guardar pregunta; «Cancelar» deja la app abierta (guion en Task 3).

---

### Task 1: `src/diff_edit.rs` (modelo puro)

**Files:** Create `src/diff_edit.rs`; Modify `src/main.rs` (`mod diff_edit;`). Test en el propio módulo.

**Interfaces — Produces:**
```rust
pub struct Buffer { /* privado: lines, eol, final_newline, cursor, undo, redo, touched, stamp, path */ }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor { pub line: usize /* índice 0 en el Buffer */, pub col: usize /* en chars */ }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp { pub len: u64, pub modified: std::time::SystemTime }
pub enum SaveError { Changed, Io(String) }
impl Buffer {
    pub fn open(path: &Path) -> std::io::Result<Buffer>;           // lee, anota Stamp, detecta CRLF y salto final
    pub fn lines(&self) -> &[String];
    pub fn cursor(&self) -> Cursor;
    pub fn set_cursor(&mut self, c: Cursor);                      // recorta a la línea; cierra el paso de deshacer
    pub fn insert(&mut self, text: &str);                         // con '\n' parte líneas
    pub fn backspace(&mut self);  pub fn delete(&mut self);
    pub fn left(&mut self); pub fn right(&mut self); pub fn home(&mut self); pub fn end(&mut self);
    pub fn undo(&mut self) -> bool; pub fn redo(&mut self) -> bool;
    pub fn dirty(&self) -> bool;                                   // distinto del texto leído
    pub fn touched(&self, line: usize) -> bool;                    // para la marca «editada»
    /// Línea del Buffer que corresponde a la línea nueva `n` (1-based) del archivo en disco al abrir,
    /// o None si se unió/borró. Y al revés, para pintar las insertadas tras su vecina.
    pub fn from_disk(&self, n: u32) -> Option<usize>;
    pub fn to_disk(&self, line: usize) -> Option<u32>;
    pub fn save(&mut self, force: bool) -> Result<(), SaveError>; // Changed si el Stamp no coincide y !force
}
```

- [ ] **Step 1: Pruebas que fallan** — `insertar_partir_unir` (insert "ab\ncd" en mitad de una línea → 2 líneas; backspace al principio une; delete al final une); `deshacer_por_pasos` (escribir "hola" = un paso; Enter cierra el paso; undo ×2 vuelve al original y `dirty()` false; redo rehace); `mapa_disco_buffer` (tras partir la línea 3 en dos, `from_disk(4) == Some(5)` y `to_disk(4) == None`; tras unir la 6 con la 5, `from_disk(6) == None`); `guardar_conserva_crlf_y_sin_salto_final` (archivo `a\r\nb\r\nc` sin salto final, editar `b` → en disco `a\r\nB\r\nc`); `guardar_conserva_permisos` (0755 sigue 0755); `guardar_es_atomico` (no queda temporal en la carpeta; el inodo cambia); `cambio_fuera_no_se_pisa` (tras `open`, otro escribe el archivo → `save(false)` = `Err(Changed)` y el disco sigue con lo del otro; `save(true)` escribe lo nuestro); `acentos_y_emoji` (cursor por chars, nada se parte a mitad de UTF-8).
- [ ] **Step 2:** ver que fallan.
- [ ] **Step 3: Implementar.** `#[expect(dead_code, reason = "lo usa el panel en la tarea siguiente")]` temporal donde haga falta.
- [ ] **Step 4:** `cargo test diff_edit` → PASS; commit `feat: modelo de edición de archivos del panel de cambios`.

### Task 2: Editar en el panel

**Files:** Modify `src/diff_view.rs` (estado de edición por archivo en `State`, filas, pintado del cursor y de la composición, teclas, pie, cabecera), `src/main.rs` (⌘S, consulta urgente, no sustituir archivos con cambios), `src/i18n/chrome.rs`, `src/debug.rs` (pasos `diff edit <fila>`, `diff save`; para escribir valen `type …` y `key …` que ya existen — comprobar que llegan al panel en edición).

**Interfaces:**
- Consumes: `diff_edit::{Buffer, Cursor, SaveError}` (Task 1).
- Produces (para Task 3):
  ```rust
  impl State {
      pub fn unsaved(&self) -> Vec<String>;                  // rutas con cambios sin guardar
      pub fn save_all(&mut self, root: &Path, force: bool) -> Vec<(String, diff_edit::SaveError)>;
      pub fn discard_all(&mut self);
      pub fn editing(&self) -> bool;
  }
  pub enum Action { /* … */ Save, SaveConflict(String) /* ruta que cambió fuera */ }
  ```

- [ ] **Step 1: Pruebas que fallan** (modelo de `State`, sin pintar) — `e_entra_en_edicion_solo_en_lineas_editables` (Line añadida/contexto y Shown sí; quitada, Gap y cabecera no; archivo `conflict`/`heavy` no); `partir_linea_anade_fila` (las filas del archivo crecen en 1 y la nueva va tras su vecina con marca «editada»); `diff_nuevo_no_toca_archivo_editado` (`replace` con un diff donde ese archivo cambió → sus filas siguen siendo las del `Buffer`; otro archivo sí se actualiza); `shed_conserva_buffers`; `deshacer_todo_quita_sin_guardar`.
- [ ] **Step 2: Implementar** lo de Global Constraints (entrar/salir, teclas, IME, pie, «● sin guardar», marca «editada», ⌘S con consulta urgente; `SaveError::Changed` → `Action::SaveConflict` que la Task 3 convierte en pregunta — hasta entonces, aviso en el pie).
- [ ] **Step 3:** `cargo test` → PASS.
- [ ] **Step 4: Guion** (regla 7 y 8): repo con un `.rs` modificado; `diff open`, `diff edit <fila de una línea añadida>`, `type hola`, `key enter`, `type nueva`, `shot 1` (línea partida, marca «editada», «● sin guardar»); `key cmd+z` ×2, `shot 2`; `type x`, `key cmd+s`, `wait 800`, `shot 3` (diff recalculado con la `x`); `git diff` en el informe tras cada guardado; una prueba con `preedit` (paso de guion existente) sobre el panel en edición.
- [ ] **Step 5:** commit `feat: editar el código desde el panel de cambios`.

### Task 3: Preguntas y protección

**Files:** Modify `src/overlay.rs` (overlay de pregunta), `src/main.rs` (cerrar panel, ⌘W, cerrar ventana, ⌘Q, conflicto al guardar), `src/i18n/*.rs`, `src/debug.rs` si hace falta un paso para responder (`answer save|discard|cancel|overwrite`).

**Interfaces — Consumes:** `State::{unsaved, save_all, discard_all}`, `Action::SaveConflict` (Task 2).

- [ ] **Step 1: Pruebas que fallan** (lógica pura donde se pueda: qué pregunta toca según el estado y qué hace cada respuesta) — `cerrar_panel_con_cambios_pregunta`; `cancelar_no_cierra`; `descartar_cierra_y_suelta_buffers`; `guardar_con_cambio_fuera_pregunta_sobrescribir`.
- [ ] **Step 2: Implementar.** ⌘Q: hoy el menú llama a `terminate:` del sistema; ponerlo a una orden propia que pregunta si hay cambios sin guardar en cualquier pestaña o ventana y, si no (o tras «Descartar»/«Guardar»), termina como antes. El cierre de ventana (`CloseRequested`) se cancela mientras se pregunta.
- [ ] **Step 3:** `cargo test` → PASS.
- [ ] **Step 4: Guion:** editar sin guardar y `diff close` → captura con la pregunta; `answer cancel` → el panel sigue con «● sin guardar»; editar, escribir el archivo desde la terminal (`printf … > archivo`), `key cmd+s` → captura con «El archivo cambió fuera…»; `answer discard` → el `Buffer` se suelta y se ve lo del disco; ⌘Q con cambios → pregunta, `answer cancel` → la app sigue.
- [ ] **Step 5:** `AGENTS.md` (edición: modelo, teclas, guardado atómico, protección, preguntas, pasos de guion; regla 6: memoria con un archivo de 3.000 líneas en edición y cuadros por segundo en reposo con el panel en edición, debe ser 0) y `README.md` (la tecla `e` y ⌘S); `cargo fmt`, clippy, `cargo test`; commit `feat: el panel pregunta antes de perder o pisar cambios`.
