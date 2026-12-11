# Panel de cambios por pestaña Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Que el panel de cambios (⌘⇧D) sea de cada pestaña: abrirlo en una no lo abre en las demás, y cada una recuerda su estado de vista.

**Architecture:** Hoy `App::show_diff` (un `bool` para toda la app) y `Win::diff` (`diff_view::State`, uno por ventana) guardan el panel. Pasan a un mapa en `App` por id de sesión (`Session::id`): la presencia de la entrada es «abierto», y la entrada lleva su `diff_view::State`. `Win::diff_watch`/`diff_shown`/`diff_edge` siguen siendo de la ventana y sirven solo a la pestaña activa.

**Tech Stack:** Rust 2024, egui 0.37.

**Spec:** `docs/superpowers/specs/2026-12-10-panel-revision-diff-design.md` (párrafo «El panel es de cada pestaña» en «Qué se ve» y el primero de esa sección).

## Global Constraints

- Español en código, comentarios y commits; sin dependencias nuevas; repintado bajo demanda (reglas de `AGENTS.md`).
- Abrir el panel en una pestaña no lo abre en las demás ni en otras ventanas; una pestaña que pasa a otra ventana (`detach`, arrastrar) se lleva su panel.
- Cada pestaña recuerda: abierto/cerrado, ampliado, `folded`, `opened`, `shown_big`, y la línea a la vista (al volver, la misma línea en el mismo sitio).
- Solo se calcula el diff de la pestaña activa. Las de fondo no guardan diff, filas ni texto leído para tramos, ni lanzan consultas. Al volver a una pestaña con el panel abierto, consulta urgente (como hoy al cambiar de pestaña).
- Cerrar una pestaña quita su entrada. Cerrar el panel de una pestaña quita su entrada (y, si es la activa, suelta `diff_shown` y `diff_watch` como hoy).
- Puertos y Procesos siguen siendo de toda la app. En una pestaña con el diff abierto, el diff ocupa su hueco y ellos no se ven (no se cierran). Abrir Puertos o Procesos estando en una pestaña con el diff abierto cierra el diff de esa pestaña.
- El foco del teclado del panel (`focus`) solo vale para la pestaña activa: al cambiar de pestaña, el de la que se deja pasa a `false` (y `full` se conserva como estado de vista, pero sin foco no se ve ampliado: ver la invariante `!focus ⇒ !full`, que se mantiene).
- `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test`; regla 7 al lanzar la app; regla 10: `AGENTS.md` al día.

## Review Focus

- Cambiar de pestaña con el panel abierto en una y cerrado en otra: el hueco muestra lo de cada una, sin parpadeo de la otra ni un diff de la pestaña anterior (el `diff_shown` de la ventana es de otra carpeta).
- Dos pestañas del mismo repo con el panel abierto y distinto plegado: cada una conserva el suyo.
- Pasar una pestaña con el panel abierto a otra ventana: sigue abierto allí y la ventana de origen no lo muestra en su nueva pestaña activa.
- Cerrar la pestaña activa con el panel abierto: no queda memoria del panel y la nueva activa muestra su propio estado.
- Invariante de ampliado: volver a una pestaña que se dejó ampliada no deja una terminal invisible con el teclado.

---

### Task 1: Estado del panel por pestaña

**Files:**
- Modify: `src/main.rs` (`App::show_diff` → `App::diff_tabs`; `Win::diff` desaparece; `set_diff`, `toggle_ports`, `toggle_procs`, `diff_poll`, `script_diff`, el bloque del panel en `ui()` ~3629-3740, `close_tab`, el paso de pestañas entre ventanas, `Cmd::ToggleDiff`, el clic en `CHIP_CHANGES`, el cálculo de `typing`/`diff_free`)
- Modify: `src/diff_view.rs` (método para soltar lo pesado)
- Modify: `AGENTS.md` (párrafo «Panel de cambios»)
- Test: `src/diff_view.rs`

**Interfaces:**
- Produces:
  ```rust
  // main.rs, en App
  diff_tabs: HashMap<u64 /* Session::id */, diff_view::State>,
  fn diff_open(&self) -> bool            // la pestaña activa de self.w tiene entrada
  fn diff_state(&mut self) -> Option<&mut diff_view::State>  // la de la pestaña activa
  fn set_diff(&mut self, on: bool)       // sobre la pestaña activa
  // diff_view.rs
  impl State {
      /// Suelta filas, texto leído y caché; guarda el ancla para recolocar la vista al volver.
      pub fn park(&mut self, diff: &Diff)
      /// Tras `park`, con el primer diff que llegue al volver: reconstruye y recoloca.
      // (puede ser la misma `replace(None, new)` si usa el ancla guardada; el constructor elige)
  }
  ```

- [ ] **Step 1: Pruebas que fallan (modelo)**

  En `diff_view::tests`:
  ```rust
  #[test] fn aparcar_suelta_lo_pesado_y_conserva_la_vista() {
      // State con folded={"b.rs"}, un tramo abierto, sel en la línea nueva 62 de "a.rs";
      // park(&diff) → filas y textos vacíos (rows len 0 sin diff; texts vacío);
      // folded y opened intactos; al recibir el mismo diff (replace/restore tras park),
      // la fila elegida vuelve a ser la 62 de "a.rs" y "b.rs" sigue plegado.
  }
  ```

- [ ] **Step 2: Correr y ver que falla** — `cargo test diff_view::tests::aparcar`.

- [ ] **Step 3: Implementar `park` y la vuelta.**

- [ ] **Step 4: Integración en `main.rs`**

  Sustituir `show_diff`/`Win::diff` por `diff_tabs`. Al cambiar la pestaña activa (o al detectar en `diff_poll` que el id activo no es el del último cuadro): `park` la entrada de la pestaña que se deja (si tiene) con el `diff_shown` actual, `focus = false`; soltar `diff_shown`; la urgencia por cambio de pestaña ya existe en `diff_edge`. El hueco lateral: diff si `diff_open()` y no ampliado; si no, Puertos/Procesos como hoy. `toggle_ports`/`toggle_procs`/`TogglePanel` al abrir algo cierran solo el diff de la pestaña activa. `close_tab` quita la entrada del id. El mapa vive en `App`, así que pasar una pestaña de ventana no pierde nada (comprobar que el id no cambia al pasar).

- [ ] **Step 5: Comprobar con el guion**

  Repo temporal con dos archivos cambiados; config/estado/`ZDOTDIR` temporales, `COLIBRI_LAZY=1`. Guion: pestaña 0 en el repo, `diff open`, `diff fold 0`, `shot 1`; `tab` (pestaña nueva) y `cd` al repo, `shot 2` (sin panel); `diff open`, `shot 3` (panel con nada plegado); `select 0`, `shot 4` (panel con el primer archivo plegado, misma línea); `ports`, `shot 5` (Puertos visible, diff de la pestaña 0 cerrado); `select 1`, `shot 6` (diff de la pestaña 1 abierto; Puertos no se ve); `detach 1 new`, `shot 7` (la nueva ventana con el panel abierto); `window 0`, `shot 8`. Mirar cada captura y decir qué muestra.

- [ ] **Step 6: AGENTS.md** — el párrafo «Panel de cambios»: de cada pestaña, dónde vive (`App::diff_tabs` por `Session::id`), qué se suelta en las de fondo, relación con Puertos/Procesos.

- [ ] **Step 7:** `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test` → limpios. Commit `feat: el panel de cambios es de cada pestaña`.
