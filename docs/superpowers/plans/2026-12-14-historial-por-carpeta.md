# Historial de ↑ por carpeta: plan de implementación

> **Para agentes:** SUB-SKILL OBLIGATORIA: usa superpowers:subagent-driven-development (recomendada) o superpowers:executing-plans para ejecutar este plan tarea por tarea. Los pasos llevan casillas (`- [ ]`) para seguirlos.

**Objetivo:** que ↑ en el prompt muestre primero los comandos ejecutados en la carpeta actual y debajo el resto, todo ordenado por la hora real de uso.

**Arquitectura:**
- El gancho `preexec` de la integración de zsh añade un registro (hora, `$PWD`, comando) al archivo que Colibrí le pasa en `COLIBRI_CMDLOG`.
- `history::load` mezcla ese archivo con el historial del shell y con lo tecleado sin integración, y agrupa por la carpeta del prompt actual.
- La lista (`history_ui`) pinta los dos grupos con una raya entre ellos.

**Stack:** Rust 2024, egui; zsh (builtins solamente).

**Spec:** `docs/superpowers/specs/2026-12-14-historial-por-carpeta-design.md`

## Restricciones globales

- Español en código, comentarios, documentación y commits; textos de interfaz en español e inglés (`src/i18n/overlay.rs`).
- Sin red, sin dependencias nuevas.
- El registro en zsh solo usa builtins: nada de subshells, `$(…)`, `date` ni otros procesos.
- No se guarda lo que empieza por espacio ni lo que llega con `$1` vacío (historial de zsh apagado).
- Ruta del archivo: `COLIBRI_CMDLOG` si viene puesta; si no, ninguna con `COLIBRI_SCRIPT` activo; si no, `~/.config/colibri/history`. Permisos 600.
- Formato de registro: `<segundos Unix>\x1f<carpeta>\x1f<comando>[\x1f<campo futuro>…]\0`. Se leen los tres primeros campos y el resto se ignora.
- Recorte al arrancar: si el archivo pasa de 2 MiB (`2_097_152`), se queda con el último 1 MiB (`1_048_576`), cortado en un límite de registro, escrito en un temporal y renombrado.
- «Esta carpeta» es la carpeta exacta (sin subcarpetas): la de la marca del prompt; si no hay marca, `Session::cwd`. Se compara igual o por ruta canónica.
- Lo que no trae hora va detrás de lo que sí, en el orden del archivo. Empates de hora: gana el posterior en el archivo.
- Al probar no se toca nada real (regla 7 de AGENTS.md): siempre `COLIBRI_CONFIG`, `COLIBRI_CMDLOG`, `HISTFILE` y `COLIBRI_HISTFILE` apuntando a temporales.
- Antes de cada commit: `cargo fmt`, `cargo clippy --all-targets -- -D warnings` y `cargo test`, todos sin fallos.
- Trailer de los commits: `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Lo que más puede fallar (Review Focus)

1. **Comandos privados:** lo que empieza por espacio no debe acabar en el archivo. Lo comprueba el guion de la tarea 2 con ` echo secreto`.
2. **Comando pegado de varias líneas:** es el caso de partida (el `npx concurrently …`). Tiene que registrarse entero, como un solo comando, y salir el primero de su carpeta. Lo comprueba el guion de la tarea 2 con `key paste`.
3. **Ruta lógica y ruta física:** `/tmp` frente a `/private/tmp`, o una carpeta con enlace simbólico, tienen que contar como la misma carpeta. Lo comprueban la prueba `symlinked_here_matches` (tarea 1) y el guion de la tarea 2, que trabaja bajo `/tmp`.
4. **Archivo cortado o dañado:** un corte a mitad de escritura o basura en el archivo no debe estropear el resto. Lo comprueba `log_skips_damaged_and_partial` (tarea 1).
5. **Prefijo escrito antes de ↑:** se mantienen los grupos, la raya y la cuenta «N en esta carpeta». Lo comprueba la segunda captura del guion de la tarea 3.

---

## Preparación (antes de la tarea 1)

- [ ] Crea un worktree desde `main`, sin tocar `feat/panel-diff` ni sus cambios sin guardar:
  ```bash
  git worktree add ../colibri-historial -b feat/historial-carpeta main
  ```
- [ ] Copia al worktree el spec y este plan (están sin commit en la copia principal) y haz commit:
  ```bash
  cp docs/superpowers/specs/2026-12-14-historial-por-carpeta-design.md ../colibri-historial/docs/superpowers/specs/
  cp docs/superpowers/plans/2026-12-14-historial-por-carpeta.md ../colibri-historial/docs/superpowers/plans/
  cd ../colibri-historial && git add docs/superpowers && git commit -m "docs: diseño y plan del historial de ↑ por carpeta"
  ```
- [ ] Todo lo que sigue se hace dentro de `../colibri-historial`.

---

### Task 1: `history.rs` lee el registro, agrupa por carpeta y ordena por hora

**Archivos:**
- Modificar: `src/history.rs` (todo el módulo; las pruebas, en su `mod tests`)
- Modificar: `src/session.rs:1119` (`typed`) y `src/session.rs:1316-1325` (`track`)
- Modificar: `src/main.rs:938-955` (`load_history`)

**Interfaces:**
- Produce (en `history.rs`):
  ```rust
  /// Un uso de un comando: cuándo (segundos Unix) y en qué carpeta, si se sabe.
  #[derive(Clone, PartialEq, Debug)]
  pub struct Use { pub cmd: String, pub at: Option<u64>, pub dir: Option<PathBuf> }

  /// Una fila de la lista de ↑. `here`: se usó en la carpeta actual (esas van primero).
  /// `at` y `dir`: su último uso aquí si `here`; si no, su último uso en cualquier sitio.
  #[derive(Clone, PartialEq, Debug)]
  pub struct Entry { pub cmd: String, pub at: Option<u64>, pub dir: Option<PathBuf>, pub here: bool }

  pub fn log_path() -> Option<PathBuf>
  pub fn ensure_log(path: &Path)
  pub fn trim_log(path: &Path)
  /// Primero las de `here` (la más reciente primero), luego el resto, por hora real.
  pub fn load(shell: &str, log: Option<&Path>, typed: &[Use], here: &Path) -> Vec<Entry>
  ```
- Privadas: `parse(bytes, kind) -> Vec<Use>` (antes devolvía `Entry`), `parse_log(bytes: &[u8]) -> Vec<Use>`, `rank(uses: Vec<Use>, here: &Path) -> Vec<Entry>`, `tail(path: &Path, max: u64, sep: u8) -> Option<Vec<u8>>`, y las constantes `TRIM_AT: u64 = 2_097_152` y `TRIM_KEEP: u64 = 1_048_576`.
- `Session::typed` pasa a ser `Vec<history::Use>`.

- [ ] **Paso 1: escribe las pruebas que fallan**, en `mod tests` de `src/history.rs`, con dos ayudas:
  - `u(cmd: &str, at: Option<u64>, dir: Option<&str>) -> Use`
  - `order(e: &[Entry]) -> Vec<(&str, bool)>`

  ```rust
  #[test]
  fn log_records() {
      let uses = parse_log(b"1700000000\x1f/tmp/a\x1fgit status\x001700000005\x1f/tmp/b\x1fecho uno\necho dos\x00");
      assert_eq!(uses, vec![
          u("git status", Some(1700000000), Some("/tmp/a")),
          u("echo uno\necho dos", Some(1700000005), Some("/tmp/b")),
      ]);
  }

  #[test]
  fn log_skips_damaged_and_partial() {
      // Hora no numérica, registro sin comando, campos de más (se ignoran) y el último a medias.
      let bytes = b"x\x1f/tmp\x1fls\x001700000001\x1f/tmp\x001700000002\x1f/tmp\x1fls -a\x1f0\x1f15\x001700000003\x1f/tmp\x1fmak";
      assert_eq!(parse_log(bytes), vec![u("ls -a", Some(1700000002), Some("/tmp"))]);
  }

  #[test]
  fn here_first_then_rest_by_time() {
      let uses = vec![
          u("gl", Some(300), None),
          u("npx run", Some(100), Some("/a")),
          u("zed .", Some(200), Some("/b")),
          u("cd pkg", Some(150), Some("/a")),
      ];
      assert_eq!(order(&rank(uses, Path::new("/a"))),
          vec![("cd pkg", true), ("npx run", true), ("gl", false), ("zed .", false)]);
  }

  #[test]
  fn repeated_command_once_with_latest_use() {
      let uses = vec![u("git pull", Some(100), Some("/a")), u("git pull", Some(500), Some("/b"))];
      let here = rank(uses.clone(), Path::new("/a"));
      assert_eq!((here.len(), here[0].here, here[0].at), (1, true, Some(100)));
      let other = rank(uses, Path::new("/c"));
      assert_eq!((other.len(), other[0].here, other[0].at, other[0].dir.as_deref()),
          (1, false, Some(500), Some(Path::new("/b"))));
  }

  #[test]
  fn typed_goes_by_time_not_on_top() {
      // El fallo de partida: lo tecleado (al final de la entrada) iba siempre encima.
      let uses = vec![u("npx concurrently", Some(200), None), u("cd ..", Some(100), None)];
      assert_eq!(order(&rank(uses, Path::new("/a")))[0].0, "npx concurrently");
  }

  #[test]
  fn untimed_go_last_in_file_order() {
      let uses = vec![u("old1", None, None), u("old2", None, None), u("new", Some(100), Some("/x"))];
      let got: Vec<_> = order(&rank(uses, Path::new("/y"))).into_iter().map(|(c, _)| c).collect();
      assert_eq!(got, vec!["new", "old2", "old1"]);
  }

  #[test]
  fn same_second_keeps_file_order() {
      let uses = vec![u("echo uno", Some(100), Some("/a")), u("echo dos", Some(100), Some("/a"))];
      assert_eq!(order(&rank(uses, Path::new("/a"))), vec![("echo dos", true), ("echo uno", true)]);
  }

  #[test]
  fn symlinked_here_matches() {
      // En macOS `temp_dir()` está en /var/folders, que es un enlace a /private/var/folders.
      let real = std::env::temp_dir().join(format!("colibri-hist-{}", std::process::id()));
      std::fs::create_dir_all(&real).unwrap();
      let canon = std::fs::canonicalize(&real).unwrap();
      let got = rank(vec![u("ls", Some(1), real.to_str())], &canon);
      std::fs::remove_dir_all(&real).ok();
      assert!(got[0].here);
  }

  #[test]
  fn trim_keeps_whole_records_at_the_end() {
      // Escribe 80_000 registros «1700000000\x1f/tmp/a\x1fecho <i>\0» (> 2 MiB) en un
      // temporal de `temp_dir()` con el pid en el nombre; luego `trim_log`.
      // len <= TRIM_KEEP; parse_log(contenido): el primero empieza por "echo " y el
      // último es "echo 79999"; permisos & 0o777 == 0o600.
  }

  #[test]
  fn trim_leaves_small_files_alone() {
      // Un registro; tras `trim_log`, el contenido es idéntico byte a byte.
  }

  #[test]
  fn ensure_log_creates_private_file() {
      // Ruta en una subcarpeta que no existe: `ensure_log` la crea con permisos 600.
      // Con contenido escrito, otro `ensure_log` no lo vacía.
  }
  ```
  Las pruebas existentes (`zsh_extended_and_multiline`, `stamps`…) siguen sin cambios: usan `.cmd` y `.at`, que `Use` conserva.

- [ ] **Paso 2: comprueba que fallan.** `cargo test history::` debe dar error de compilación (no existen `parse_log`, `rank`, `Use`…).

- [ ] **Paso 3: implementa en `src/history.rs`.**
  - `parse` devuelve `Vec<Use>`, con `dir: None`.
  - `parse_log`:
    - Parte por `\0` y descarta el último trozo si no acaba en `\0`.
    - Cada registro se parte por `0x1f`. Campo 1: hora numérica. Campo 2: carpeta (bytes → `OsString::from_vec`, no vacía y empezando por `/`). Campo 3: comando (UTF-8 con pérdida, sin `\n` finales). Los campos 4 y siguientes se ignoran.
    - Si falta un campo o alguno es inválido, el registro se salta.
  - `tail(path, max, sep)` generaliza la actual: si corta, descarta hasta el primer `sep` inclusive. El historial del shell usa `(TAIL_BYTES, b'\n')`; el registro, `(TAIL_BYTES, 0)`.
  - `rank`:
    - Clave de orden de cada uso: `(at.is_some(), at.unwrap_or(0), posición en la entrada)`, de mayor a menor.
    - Por cada comando guarda su mejor clave en cualquier sitio, con el `dir` de su último uso que lo tenga, y su mejor clave entre los usos en `here`.
    - `here` coincide si `dir == here` o si las rutas canónicas son iguales. Canonicaliza `here` una sola vez y guarda en un `HashMap` el resultado de cada carpeta distinta.
    - Salida: primero los que tienen uso aquí (por esa clave) y luego el resto (por la suya), cortado a `MAX_ENTRIES`.
  - `load`: concatena los usos del historial del shell, luego los del registro (si `log` es `Some`) y luego `typed`, y llama a `rank`.
  - `log_path`, según las Restricciones globales; una variable vacía cuenta como no puesta.
  - `ensure_log`: `create_dir_all` del padre y `OpenOptions` con `create` + `append` + `mode(0o600)`. Los errores se ignoran.
  - `trim_log`: si `len > TRIM_AT`, `tail(path, TRIM_KEEP, 0)`, escribe en `path.with_extension("tmp")` con modo 600 y hace `rename` sobre `path`.

- [ ] **Paso 4: adapta las llamadas.**
  - En `Session::track`, `typed` guarda `history::Use { cmd, at: Some(now_ms() / 1000), dir: None }`.
  - `App::load_history` llama a `history::load(&shell, history::log_path().as_deref(), &typed, &here)`. Provisionalmente, `here` es `cwd` de la pestaña activa (o `home_dir()` si no hay); la tarea 2 lo cambia por `prompt_dir`.
  - `history_ui` sigue igual: usa `entry.cmd` y `entry.at`.

- [ ] **Paso 5: comprueba que pasan.** `cargo test history::` en verde. Después, `cargo fmt`, `cargo clippy --all-targets -- -D warnings` y `cargo test`, sin avisos ni fallos.

- [ ] **Paso 6: commit.**
  ```bash
  git add src/history.rs src/session.rs src/main.rs
  git commit -m "feat: el historial de ↑ ordena por hora y agrupa por carpeta"
  ```

---

### Task 2: zsh apunta cada comando con su carpeta y Colibrí lo usa

**Archivos:**
- Modificar: `assets/shell/zshenv.zsh` (comentario de cabecera, parte de arriba y `_colibri_preexec`)
- Modificar: `src/session.rs`: rama de la integración en `Session::new` (~1172-1190), campo nuevo junto a `typed` (~1119), `track` (~1321) y un método nuevo cerca de `prompt_line`
- Modificar: `src/main.rs`: `load_history` (~938) y la creación de `App` (~548, junto a `state_path`)
- Modificar: `AGENTS.md`: regla 7, lista de variables (tras `COLIBRI_HISTFILE`, línea ~69) y los apartados «Integración con zsh» (~139) y «Comandos que fallan» (~146)

**Interfaces:**
- Usa: `history::log_path`, `history::ensure_log`, `history::trim_log`, `history::load` y `history::Use` (tarea 1).
- Produce:
  - `Session::logs_history: bool`: la integración apunta los comandos de esta pestaña en el registro.
  - `Session::prompt_dir(&self) -> PathBuf`: carpeta del prompt en el que está el cursor.

- [ ] **Paso 1: cambia `assets/shell/zshenv.zsh`.**
  - Arriba, fuera de `if [[ -o interactive ]]`, justo después del bloque de `ZDOTDIR`, guarda la ruta y quita la variable del entorno. Así no la heredan los programas de la pestaña, ni un Colibrí lanzado desde ella:
    ```zsh
    typeset -g _colibri_log=${COLIBRI_CMDLOG-}
    unset COLIBRI_CMDLOG
    ```
  - En `_colibri_preexec`, tras anotar `_colibri_t0`:
    ```zsh
    [[ -n $_colibri_log && -n $1 && $1 != ' '* ]] &&
      print -rN -- "$EPOCHSECONDS"$'\x1f'"$PWD"$'\x1f'"$1" >> "$_colibri_log" 2>/dev/null
    ```
  - Todo va entre comillas: `preexec` no corre bajo `emulate -L zsh`, así que con `sh_word_split` del usuario una ruta con espacios se partiría.
  - Añade un comentario que explique que es para la lista de ↑ (`history.rs`), que solo usa builtins y por qué se salta lo que empieza por espacio.
  - Actualiza el comentario de cabecera, que hoy dice «Lo único que añade es un gancho `precmd`…».

- [ ] **Paso 2: cambia `Session::new`.** Dentro de la rama de la integración:
  - `let log = history::log_path();`
  - Si es `Some`, `history::ensure_log(p)`. El archivo tiene que existir: con `noclobber`, `>>` no lo crearía.
  - Siempre `env.insert("COLIBRI_CMDLOG", ruta o "")`. La cadena vacía apaga el registro aunque la variable venga heredada.
  - `logs_history = log.is_some()`. Fuera de la rama, `false`.
  - En `track`, no hagas `push` a `typed` cuando `logs_history`.

- [ ] **Paso 3: implementa `Session::prompt_dir(&self) -> PathBuf`.**
  - Toma la marca de prompt de la columna 0 de la fila del cursor (`prompt_tag` sobre `grid[cursor.line][Column(0)]`) y la decodifica con `tag_dir`.
  - Si no hay marca, devuelve `self.cwd.clone()`.
  - Doc: es el mismo `$PWD` que apunta zsh (ruta lógica).

- [ ] **Paso 4: cambia `App::load_history` y la creación de `App`.**
  - En `load_history`, `typed` solo se recoge de las pestañas con `!s.logs_history`, la activa la última, como ahora.
  - `here` pasa a ser `prompt_dir()` de la pestaña activa (o `home_dir()`).
  - Al crear `App`, junto a `state_path`: `if let Some(p) = history::log_path() { history::trim_log(&p); }`.

- [ ] **Paso 5: actualiza AGENTS.md.**
  - Viñeta nueva `COLIBRI_CMDLOG` tras `COLIBRI_HISTFILE`: qué es, el formato, que con `COLIBRI_SCRIPT` y sin ella no se registra nada, y que la integración la quita del entorno.
  - Regla 7: añade «y `COLIBRI_CMDLOG` si pruebas la lista de ↑».
  - «Integración con zsh» y «Comandos que fallan»: `preexec` además apunta el comando en el registro.

- [ ] **Paso 6: comprueba de punta a punta con un guion.** Usa `S=/private/tmp/claude-501/-Users-robinfood-Desktop-proyects-colibri/b99ff007-3d75-4bf2-8aa8-36c25f0d6cbb/scratchpad/h2` (créalo vacío). Escribe `$S/pasos.txt`:
  ```
  wait 2500
  type mkdir -p /tmp/colibri-h/a /tmp/colibri-h/b && cd /tmp/colibri-h/a\n
  wait 400
  type echo uno\n
  wait 300
  type \secho secreto\n
  wait 300
  key paste
  wait 300
  key enter
  wait 400
  type cd ../b\n
  wait 300
  type echo otra\n
  wait 300
  type cd ../a\n
  wait 600
  key up
  wait 400
  shot $S/t2.bmp
  quit
  ```
  Escribe `$S/pasos.txt` con la ruta real en lugar de `$S`: el guion no expande variables. Luego ejecuta:
  ```bash
  : > $S/zhist
  COLIBRI_SCRIPT=$S/pasos.txt COLIBRI_CONFIG=$S/config.toml COLIBRI_CMDLOG=$S/cmdlog \
    HISTFILE=$S/zhist COLIBRI_HISTFILE=$S/zhist COLIBRI_CLIPBOARD='echo pegado\necho dos' cargo run
  tr '\000\037' '\n|' < $S/cmdlog
  ```
  Resultado esperado de `tr`, en este orden, con las horas reales delante:
  - `|<carpeta de inicio>|mkdir -p …`
  - `|/tmp/colibri-h/a|echo uno`
  - `|/tmp/colibri-h/a|echo pegado`, seguido de `echo dos` en la línea siguiente
  - `|/tmp/colibri-h/a|cd ../b`
  - `|/tmp/colibri-h/b|echo otra`
  - `|/tmp/colibri-h/b|cd ../a`

  Además:
  - No aparece `secreto`. `\s` es el espacio inicial del paso `type`.
  - La carpeta es `/tmp/…` (ruta lógica), no `/private/tmp/…`.
  - Convierte la captura con `sips -s format png $S/t2.bmp --out $S/t2.png` y míralo. Abajo, por este orden: `cd ../b`, `echo pegado ↵ echo dos` y `echo uno` (los de `a`); encima, `cd ../a`, `echo otra` y `mkdir …`. La raya llega en la tarea 3.
  - `ls -l $S/cmdlog` muestra `-rw-------`.

- [ ] **Paso 7: comprueba con las herramientas.** `cargo fmt`, `cargo clippy --all-targets -- -D warnings` y `cargo test`, sin avisos ni fallos.

- [ ] **Paso 8: commit.**
  ```bash
  git add assets/shell/zshenv.zsh src/session.rs src/main.rs AGENTS.md
  git commit -m "feat: la integración de zsh apunta cada comando con su carpeta para ↑"
  ```

---

### Task 3: la lista separa «esta carpeta» del resto

**Archivos:**
- Modificar: `src/overlay.rs` (`history_ui`, ~851-1030; función nueva `history_window` y su prueba en el `mod tests` del archivo)
- Modificar: `src/i18n/overlay.rs` (campos en el bloque «Historial de comandos», ~118-124, en `ES` (~357) y `EN` (~507), y prueba)
- Modificar: `AGENTS.md` (descripción de `history.rs`, ~95, y el apartado «Historial con `↑`», ~137)

**Interfaces:**
- Usa: `Entry::here`, `Entry::dir` (tarea 1). Las entradas `here` van siempre primero, así que su número es `history.iter().take_while(|e| e.here).count()`.
- Produce:
  - `Overlay` (i18n): `pub other_dirs: &'static str` («Otras carpetas» / «Other folders») y `pub here_count: fn(usize) -> String` («{n} en esta carpeta» / «{n} in this folder»).
  - En `overlay.rs`: `fn history_window(sel: usize, n: usize, here: usize) -> (usize, usize, bool)`, que devuelve `(first, last, raya visible)`.

- [ ] **Paso 1: escribe las pruebas que fallan.**
  ```rust
  // src/overlay.rs, mod tests
  #[test]
  fn history_window_separator() {
      assert_eq!(history_window(0, 20, 3), (0, 9, true));
      assert_eq!(history_window(0, 20, 0), (0, 9, false));   // nada en esta carpeta
      assert_eq!(history_window(12, 20, 3), (4, 13, false)); // la raya quedó abajo, fuera de vista
      assert_eq!(history_window(0, 3, 3), (0, 3, false));    // todo es de esta carpeta
      assert_eq!(history_window(8, 20, 9), (0, 9, false));   // solo se ven filas de aquí
  }

  // src/i18n/overlay.rs, mod tests
  #[test]
  fn here_count_es_en() {
      assert_eq!((ES.here_count)(1), "1 en esta carpeta");
      assert_eq!((EN.here_count)(3), "3 in this folder");
  }
  ```
  Si `src/overlay.rs` no tiene `mod tests`, créalo al final del archivo.

- [ ] **Paso 2: comprueba que fallan.** `cargo test history_window` y `cargo test here_count` dan error de compilación.

- [ ] **Paso 3: implementa.**
  - `history_window`: con `VISIBLE = 9` (súbela a constante del módulo), `first = sel.saturating_sub(VISIBLE - 1)` y `last = (first + VISIBLE).min(n)`. La raya es visible si `here > first && here < last`.
  - `history_ui`:
    - Altura: `(last - first) * ROW + if raya { SEP } else { 0 } + FOOT + 8`, con `const SEP: f32 = 22.0`. La lista ya se ancla por abajo cuando va encima del cursor.
    - Las filas se pintan de `last - 1` a `first`. Justo antes de la fila `here - 1`, si la raya es visible, pinta la raya: `allocate_exact_size(ancho, SEP)`, línea de 1 px en `pal.border` a media altura y, encima, el rótulo `o.other_dirs` en `small`, con `pal.muted` y fondo `pal.panel` a 14 px de la izquierda.
    - En las filas `!entry.here` con `entry.dir` conocido: a la derecha, antes de la hora, el nombre de la carpeta (`~` si es la carpeta de inicio; si no, `proc::base_name`). En `small`, con `pal.muted.gamma_multiply(0.8)`, recortado con `elided` a 140 px como máximo. Resta su ancho más 16 px al ancho del comando.
    - Pie: `(o.of)(sel + 1, n)`; si `here > 0`, añade `"  ·  "` + `(o.here_count)(here)`; después, como hoy, `starting_with`.
  - i18n: los dos campos nuevos con su doc en el bloque «Historial de comandos», más `here_count_es` y `here_count_en`.

- [ ] **Paso 4: comprueba que pasan.** `cargo test history_window` y `cargo test here_count` en verde.

- [ ] **Paso 5: captura de la lista (regla 8).** Reutiliza el guion de la tarea 2 en un `$S` nuevo (`…/scratchpad/h3`, vacío). Al final, antes de `quit`, añade:
  ```
  key esc
  wait 300
  type echo
  wait 300
  key up
  wait 400
  shot $S/t3-prefijo.bmp
  ```
  Convierte las dos capturas con `sips` y míralas.
  - **`t2`:** abajo, los tres de `a`; encima, la raya «Otras carpetas» y luego `cd ../a`, `echo otra` y `mkdir …`, con `b` (o la carpeta de inicio) en gris antes de la hora. El pie dice «1 de 6  ·  3 en esta carpeta».
  - **`t3-prefijo`:** solo comandos que empiezan por `echo`: abajo, `echo pegado ↵ echo dos` y `echo uno`; la raya; encima, `echo otra`. El pie dice «… · 2 en esta carpeta · empiezan por «echo»».

- [ ] **Paso 6: actualiza AGENTS.md.**
  - `history.rs`: además del historial del shell, lee el registro de la integración (`COLIBRI_CMDLOG`) y agrupa por la carpeta del prompt.
  - «Historial con `↑`»:
    - Explica los dos grupos: `Entry::here`, `Session::prompt_dir`, la raya y la carpeta en gris.
    - Lo que no trae hora va detrás.
    - Sustituye la frase de `Session::track` por: lo tecleado solo se usa sin la integración (`logs_history`) y lleva la hora en que se tecleó.

- [ ] **Paso 7: comprueba con las herramientas.** `cargo fmt`, `cargo clippy --all-targets -- -D warnings` y `cargo test`, sin avisos ni fallos.

- [ ] **Paso 8: commit.**
  ```bash
  git add src/overlay.rs src/i18n/overlay.rs AGENTS.md
  git commit -m "feat: la lista de ↑ separa los comandos de esta carpeta del resto"
  ```

---

## Al terminar

Revisión de toda la rama y PR según el flujo habitual del proyecto: el PR solo se abre si el usuario lo pide.
