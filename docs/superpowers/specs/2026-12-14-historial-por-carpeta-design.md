# Historial de ↑ por carpeta — diseño corto

Fecha: 2026-12-14. Tamaño: cambio mediano (integración de zsh, `history.rs`, la lista de `overlay.rs` y textos).

## Por qué

Con el prompt vacío, ↑ abre la lista del historial, pero el orden no tiene sentido. En `~/Desktop/dev/modular`, el `npx concurrently …` que se acababa de ejecutar no aparecía, y arriba salían `cd ..` (de hace 1 h), `zed .` y `claude` (de otra pestaña).

La causa está en `history::load`. Pone lo que Colibrí vio teclear en cada pestaña (`Session::typed`) siempre encima de `~/.zsh_history`, pestaña por pestaña y sin mirar la hora. Además, lo pegado nunca entra en `typed` (el pegado entre corchetes rompe `Session::track`), así que el `npx` quedaba enterrado aunque zsh sí lo había guardado. Y la carpeta no se usa porque zsh no la apunta.

El usuario quiere lo que recuerda de Warp: con ↑, ver primero lo que ya ejecutó **en esa carpeta**, para volver a lanzarlo sin reescribirlo. Warp en realidad no filtra por carpeta: pone primero lo de la pestaña actual (`up_arrow.rs`). Se eligió ir por carpeta porque sirve también en una pestaña nueva y días después, y así mejora la experiencia.

## Objetivos

- ↑ muestra primero los comandos ejecutados en la carpeta actual, del más reciente al más antiguo, vengan de la pestaña que vengan y aunque sean de días atrás.
- Debajo de ellos, el resto del historial, ordenado por la hora real de uso.
- Se registra todo lo que se ejecuta de verdad: lo tecleado, lo pegado, lo de varias líneas y lo que sale de ^R, de las sugerencias o del propio ↑.

## No objetivos

- La sugerencia gris del prompt vacío (zsh-autosuggestions, o el `resume` de Claude): no se toca.
- Las subcarpetas: no cuentan como «esta carpeta» (ver Decisiones).
- Buscar dentro del historial: ya está ^R, y escribir antes de ↑ filtra por prefijo como hoy.
- Recuperar la carpeta de los comandos antiguos de `~/.zsh_history`. La sección «esta carpeta» empieza vacía y se llena desde que salga la función.
- El código de salida y la duración: no se guardan en v1, aunque el formato debe admitirlos más adelante.
- bash, fish y las sesiones por ssh no ganan la agrupación por carpeta (no tienen la integración).

## Anti-objetivos (sería un fracaso aunque funcione)

- Que el prompt se note más lento: el registro no puede lanzar procesos (nada de subshells ni `date`), solo builtins de zsh.
- Que se guarde lo que zsh no guarda por convención: lo que empieza por espacio.
- Que las pruebas o los guiones de depuración escriban en el historial real (regla 7 de AGENTS.md).
- Tocar el `~/.zsh_history` del usuario: Colibrí solo lo lee, como ahora.

## Enfoques considerados

1. **zsh lo anota en un archivo de Colibrí al ejecutar** (elegido). `_colibri_preexec` añade un registro con hora, carpeta y comando a un archivo propio. Colibrí lo lee al abrir la lista, igual que hoy lee `~/.zsh_history`. Así registra todo lo que se ejecuta de verdad y sigue el patrón de la integración, que ya escribe archivos en cada prompt.
2. **zsh se lo cuenta a Colibrí por la terminal y Colibrí lo guarda.** Daría más control del formato, pero el comando tendría que viajar en secuencias de escape: hay que codificarlo letra a letra en zsh, lo que es lento con comandos largos, y se pierde si la pestaña se cierra antes de leerlo. Descartado por tener más piezas para el mismo resultado.
3. **Deducir la carpeta cruzando las horas de `~/.zsh_history` con la carpeta de cada pestaña.** Descartado: falla con pestañas cerradas y con comandos de otras terminales.

## Decisiones

**Registro (zsh).**
- `_colibri_preexec` escribe solo si se cumplen tres condiciones: la variable de entorno con la ruta del archivo está puesta (provisionalmente `COLIBRI_CMDLOG`), `$1` no está vacío (si está vacío, el historial de zsh está apagado) y `$1` no empieza por espacio.
- Escribe un registro por comando con tres datos: la hora en segundos Unix (`$EPOCHSECONDS`, de `zsh/datetime`, que ya se carga), la carpeta (`$PWD`) y el comando tal cual (`$1`, con saltos de línea incluidos).
- La escritura es un único añadido al final (`>>`), sin forks. Así varias pestañas a la vez no se pisan.

**Dónde y quién decide la ruta.** Colibrí le pasa la ruta a zsh en el entorno al abrir la pestaña:
- Por defecto, `~/.config/colibri/history`, junto a `config.toml` y `session.toml`.
- Si la variable ya viene puesta desde fuera, se respeta. Así la usan las pruebas y los guiones.
- Con un guion de depuración activo y sin esa variable, no se pasa nada y no se registra, igual que hace `state::path`.
- El archivo se crea con permisos 600, como el historial de zsh.

**Formato.**
- Tiene que aguantar comandos con saltos de línea y cualquier carácter.
- Un registro dañado (por ejemplo, cortado a medias) se salta sin estropear el resto.
- Debe admitir campos nuevos más adelante (código de salida, duración) sin romper la lectura de lo ya escrito.
- Los bytes concretos los decide el plan. Por ejemplo, campos separados por un carácter de control y el registro terminado en NUL.

**Tamaño.** Al abrir la lista se lee solo el final del archivo, como ya se hace con `~/.zsh_history` (`TAIL_BYTES`). Al arrancar, si el archivo pasa de cierto tamaño, Colibrí lo reescribe conservando solo el final. Lo reescribe en un temporal y luego lo renombra, para que no quede nunca a medias. Las cifras las fija el plan (orientativo: recortar a partir de 2 MB y quedarse con el último 1 MB).

**Qué es «esta carpeta».**
- Es la carpeta exacta de la pestaña, sin subcarpetas: un `cd packages/login && yarn start` solo tiene sentido desde donde se ejecutó.
- Se compara con la misma fuente que se registra: el `$PWD` de zsh, que Colibrí ya recibe en la marca del prompt (`colibri-prompt:<carpeta>`).
- Si esa marca no está, se compara con rutas canónicas. `Session::cwd` sale de `proc::cwd`, que resuelve los enlaces simbólicos, así que no siempre coincide con `$PWD`.

**Cómo se ordena.**
- Cada comando aparece una sola vez.
- Si se ejecutó en esta carpeta, va en el grupo de la carpeta, con la hora de su último uso aquí.
- Si no, va en «otras», con la hora de su último uso en cualquier sitio.
- «Otras» junta el archivo de Colibrí, `~/.zsh_history` y, solo sin la integración (bash, fish), lo tecleado en las pestañas.
- Todo se ordena por la hora real. Lo tecleado (`typed`) pasa a llevar la hora en que se tecleó, en vez de ir siempre arriba: esto corrige el fallo de hoy también en bash y fish.
- Con la integración de zsh activa, `typed` ya no hace falta: el archivo se escribe antes de ejecutar, así que siempre está al día.

**Qué se ve.** La lista sigue creciendo hacia arriba desde el prompt: el más reciente queda abajo y ↑ va hacia los antiguos.

```
  yarn install                                     ~/dev/web     5 h
  git pull                                         ~/colibri     1 d
  ── Otras carpetas ─────────────────────────────────────────────────
  gco master                                                     3 h
  cd packages/login && yarn start                                1 h
▸ npx concurrently -n wrap,commons,… ↵ "cd packages/…         1 min
  ───────────────────────────────────────────────────────────────────
  1 de 214 · 3 en esta carpeta        ↑↓ elegir · ↵ ejecutar · → editar · esc cancelar
```

- El grupo de esta carpeta va pegado al prompt.
- Encima va una raya fina con el rótulo «Otras carpetas», y después el resto.
- Las filas de otras carpetas muestran, en gris y antes de la hora, el nombre corto de la carpeta donde se usaron, si se conoce. Lo que viene solo de `~/.zsh_history` no lo lleva.
- El pie añade «N en esta carpeta».
- ↑ y ↓ cruzan la raya sin saltos.
- El filtro por prefijo (lo escrito antes de pulsar ↑) se aplica a los dos grupos.
- Si la carpeta no tiene nada, no hay raya y la lista queda ordenada por hora.
- Los textos van en español e inglés (`src/i18n/overlay.rs`).

## Restricciones del repo

- Español en código, comentarios y commits.
- Sin red.
- Las pruebas no tocan el archivo real: se usa la variable de entorno apuntando a un temporal (regla 7).
- Paso de guion y captura: `open history` + `shot`, con un archivo de historial falso (regla 8).
- `cargo fmt`, `clippy -D warnings` y `cargo test` (regla 9).
- AGENTS.md se actualiza en el mismo PR: la variable nueva junto a `COLIBRI_HISTFILE` y la descripción de `history.rs` (regla 10).
- Se trabaja en una rama nueva desde `main`, sin tocar `feat/panel-diff` ni sus cambios sin guardar.

## Lo que queda al constructor

- Los bytes exactos del formato, el nombre definitivo de la variable de entorno y las cifras del recorte.
- Cómo pasa la carpeta actual de la pestaña a `history::load`, y si `typed` se deja de recoger con la integración activa o solo deja de usarse.
- Cómo se abrevia la carpeta en las filas (último componente, o `~/…` acortado) y su ancho máximo.
