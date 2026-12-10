# Retomar sesiones de Claude Code (⌘O)

## Por qué

No recordabas en qué carpeta tenías una conversación de Claude Code, le pediste a Claude que la
buscara y no la encontró: no había ningún registro a mano. La idea vino de otra sesión de Claude
que tuvo que reconstruirlo leyendo `~/.claude/projects`. Se quiere ver las sesiones recientes con su
título y su carpeta, filtrarlas escribiendo y retomar la elegida en su carpeta sin acordarse de
nada más.

## Qué se ve (elegido: cuadro flotante, opción A del boceto)

Un cuadro centrado arriba como la paleta (`modal` en `overlay.rs`), con el fondo atenuado:

```
┌──────────────────────────────────────────────────────────┐
│ 🔍 notif▏                                       4 de 331 │
│ HOY                                                      │
│▌Reintentos de notificaciones de entrega        hace 2 h  │  ← elegida (acento)
│ deliverynotifications-or · feat/reintentos               │
│ ● Plantillas de notificación por país          hace 5 h  │  ← abierta en una pestaña
│ deliverynotifications-or · abierta en una pestaña        │
│ ÚLTIMOS 7 DÍAS                                           │
│ Notificaciones nativas con clic a la pestaña   hace 3 d  │
│ colibri · main                                           │
│ «arregla el envío de notificaciones push…»     hace 6 d  │  ← atenuada
│ app-repartidores-wt2 · la carpeta ya no existe           │
│ ↵ retomar   ↑↓ moverse   esc cerrar                      │
└──────────────────────────────────────────────────────────┘
```

- **Fila**: arriba el título; abajo la carpeta (su nombre, o la ruta abreviada con `~` si
  otra fila tiene una carpeta con el mismo nombre, como `agents::groups`) y la rama si se
  sabe; a la derecha cuánto hace de la última actividad (`i18n::t().chrome.ago`).
- **Título**: el que puso la persona con `/rename` (`customTitle`); si no, el que generó
  Claude (`aiTitle`); si no, el primer mensaje entre comillas «…» en una línea, recortado.
  Las sesiones sin título ni primer mensaje no salen.
- **Orden y grupos**: de más reciente a más antigua por última actividad, en grupos «Hoy»,
  «Ayer», «Últimos 7 días» y «Anteriores».
- **Contador** arriba a la derecha: «4 de 331» al filtrar; sin filtro, el total.
- **Estado de cada fila**: se decide en este orden y gana el primero que se cumpla (lo que
  hace Enter en cada caso está en «Retomar»):
  1. **Abierta en una pestaña** de cualquier ventana de Colibrí: alguna pestaña tiene en
     `Session::claude` ese `sessionId` y su agente sigue en marcha. Lleva un punto verde
     (`pal.done`) y «abierta en una pestaña» en vez de la rama. El pie dice «↵ ir a la
     pestaña».
  2. **Abierta en otra terminal**: en `claude::running()` hay un proceso **interactivo**
     (no `bg`) con ese `sessionId` cuyo pid no es el de ninguna pestaña de Colibrí. Lleva
     «abierta en otra terminal». Gana a la 3 aunque la sesión también siga en segundo plano,
     para no conectar dos veces.
  3. **En segundo plano**: en `claude::running()` hay un proceso `bg` con ese `sessionId`
     (o cuya tarea es la suya). Lleva «en segundo plano». El pie dice «↵ abrir». No hace
     falta que la carpeta exista.
  4. **Carpeta que ya no existe** (un worktree borrado, por ejemplo): fila atenuada con
     «la carpeta ya no existe». Sigue en la lista porque saber cuál era la carpeta es
     justo lo que se buscaba.
  5. **Normal**: carpeta y rama. El pie dice «↵ retomar».
- **Mientras lee** por primera vez y aún no hay filas: «Leyendo sesiones…». **Sin sesiones**:
  «No hay sesiones de Claude Code». **Sin coincidencias**: «Nada coincide».

## Objetivos

1. Acción nueva `ClaudeSessions` (texto «Retomar sesión de Claude…»), tecla por defecto
   `cmd+o` (campo `claude_sessions` en `config::Keys`), en la paleta, en el menú Archivo tras
   «Reabrir pestaña cerrada» y en un botón con un reloj en la franja superior del panel de
   agentes, junto al de carpeta.
2. Filtro instantáneo mientras se escribe: cada palabra (sin tildes ni mayúsculas,
   `agents::fold`) tiene que aparecer en el título, el primer mensaje, el nombre de la carpeta
   o la rama. Con varias palabras, todas (como la paleta). La fila elegida vuelve a la primera
   cuando cambia lo escrito.
3. ↑/↓ mueven la elegida dando la vuelta y desplazan la lista para que se vea; Enter retoma;
   Esc cierra. Clic en una fila = elegirla y retomar.
4. **Retomar** (según el estado de la fila, ver «Qué se ve»):
   1. Abierta en una pestaña → `focus_session` a esa pestaña, también si está en otra ventana.
   2. Abierta en otra terminal → no se abre nada.
   3. En segundo plano → pestaña nueva con `run_when_ready("claude attach <tarea>")`, en su
      carpeta si existe y, si no, en la carpeta por defecto (`new_tab(ctx, None)`).
   4. Carpeta que ya no existe → no se abre nada.
   5. Normal → pestaña nueva en la ventana en curso con esa carpeta como cwd
      (`new_tab(ctx, Some(dir))`) y `run_when_ready("claude --resume <id>")`.

   Las órdenes de 3 y 5 salen de `claude::resume_command(id, "", &claude::running())`, que ya
   elige entre las dos. Se ejecutan sin esperar Enter, como el lanzador de agentes, porque ya
   se pulsó Enter en el cuadro.
5. Funciona con el panel de agentes oculto y en cualquier ventana (el cuadro es de la
   ventana en curso, como la paleta).

## No objetivos

- Buscar dentro de las respuestas del asistente o en todo el texto de la conversación (la
  persona dijo que con título, primer mensaje y carpeta le basta). Si se pide más adelante,
  los datos están en «Medidas».
- Número de mensajes por sesión (obliga a leer los archivos enteros; ver «Enfoques»).
- Filtros aparte por proyecto o por rango de fechas: el texto ya filtra por carpeta y los
  grupos dan la fecha.
- Borrar, renombrar o exportar sesiones; ver la conversación dentro de Colibrí.
- Historiales de otros agentes (Codex, Gemini…).
- Ir más allá de lo que guarda Claude: Claude Code borra las sesiones de más de
  `cleanupPeriodDays` días (30 por defecto; la más antigua de este Mac tiene 30 días justos).
  Para ver más atrás hay que subir ese valor en `~/.claude/settings.json`, y eso lo decide la
  persona, no Colibrí.

## Anti-objetivos (aunque funcione, sería un fallo)

- Escribir en `~/.claude` o guardar en otro sitio una copia de títulos, mensajes o rutas
  (ni caché en disco): Colibrí no debe conservar lo que Claude ya borró.
- Abrir conexiones de red (regla 2 de AGENTS.md).
- Leer en el hilo de la interfaz o dejar un hilo despierto con el cuadro cerrado (regla 5).
- Ejecutar algo que venga de los archivos sin filtrar: el id pasa por `claude::safe_id` (solo
  letras, cifras y «-») antes de llegar a una orden; la carpeta va como cwd de la pestaña, no
  dentro de la orden, así que un nombre de carpeta raro no puede inyectar nada.
- Lanzar una segunda copia de una conversación que sigue abierta (en una pestaña o en otra
  terminal).

## Enfoques

Dónde va (lo eligió la persona con bocetos):

1. **Elegido: cuadro flotante como la paleta.** Cabe el título entero con carpeta, rama y
   fecha; no ocupa sitio cuando no se usa; va con el panel oculto.
2. Sección «Recientes» en el panel de agentes: todo en un sitio, pero el panel mide 260 px
   (los títulos se cortan), mezcla agentes vivos con cientos de sesiones cerradas y se parece
   al «Archived» que se descartó al diseñar el panel.

Cómo se leen los datos (decisión mía):

1. **Elegido: principio y final de cada archivo.** Del principio salen el primer `cwd`, la
   rama y el primer mensaje; de los últimos 64 KB, el último título. Medido: el último título
   está siempre en los últimos 32 KB (Claude Code lo repite al final) y el primer mensaje, en
   los primeros 18 KB en el 90 % de los archivos. Son ~30 MB para 331 sesiones en vez de 1,4 GB.
2. Leer los archivos enteros: daría el número de mensajes, pero lee 1,4 GB en cada arranque
   de Colibrí (solo leerlos con `cat` ya tarda 1,1–1,7 s con la caché caliente) y crece.
3. Caché en disco con lo extraído: arranque instantáneo, pero deja una copia fuera de
   `~/.claude` (anti-objetivo) y con el enfoque 1 no hace falta.

## Formato de los datos (lo que hay que saber de `~/.claude/projects`)

- Una sesión = `~/.claude/projects/<carpeta codificada>/<sessionId>.jsonl`. Solo ese nivel:
  `<sessionId>/subagents/*.jsonl` (transcripciones de subagentes) y `tool-results/` no cuentan.
- **El id es el nombre del archivo.** Medido: en los 331 archivos el `sessionId` de dentro es
  igual al nombre y no hay archivos con dos ids distintos. Por eso se usa el nombre y no hace
  falta leerlo de las líneas, que tampoco cambiarían nada. Una conversación bifurcada tiene su
  propio archivo: no se agrupan ni se quitan duplicados. Solo un par de archivos comparte
  primer mensaje y carpeta, y se distinguen por el título y la fecha.
- El nombre de la carpeta codificada pierde información (`/`, `.` y otros pasan a `-`): la
  carpeta se saca del **primer** campo `cwd` del archivo, nunca del nombre. Es la carpeta donde
  arrancó la sesión, que es donde `claude --resume` la encuentra; 84 de 331 sesiones cambian de
  `cwd` a mitad y la última no vale.
- Una línea = un objeto JSON compacto (`"type":"user"` sin espacios). Líneas que importan:
  - `"type":"user"` con `message.content` cadena o lista de bloques `{type:"text", text}`; el
    primer mensaje es el primero con texto que no empiece por `<` (avisos de órdenes locales y
    metadatos) y sin `"isSidechain":true`. Lleva también `cwd`, `gitBranch` y `timestamp`.
  - `"type":"ai-title"` con `aiTitle`; `"type":"custom-title"` con `customTitle`. Se repiten a
    lo largo del archivo; vale el último de cada tipo y `customTitle` gana a `aiTitle`.
- La última actividad es el mtime del archivo.
- Claude escribe los archivos solo añadiendo al final; la última línea puede estar a medias
  mientras escribe (hay que ignorar una línea que no se pueda leer).

## Cómo (decisiones mías, el que lo construya puede ajustar el detalle)

- **Módulo `src/recent.rs`** con la parte pura y sus pruebas, como `agents.rs`:
  `struct Past { id, dir: PathBuf, branch: Option<String>, title: Option<String>,
  first: Option<String>, modified: SystemTime }`; `head(&[u8]) -> Head` (primer cwd, rama,
  primer mensaje recortado a una línea de ~200 caracteres), `tail_title(&[u8]) -> Option<String>`
  (descarta la primera línea, que puede estar cortada), `matches(&Past, &str)`,
  `day_group(modified, now)`, y el orden.
- **JSON**: dependencia nueva `serde_json` (sin red, solo lee). Antes de leer una línea como
  JSON se mira con bytes si puede interesar (`"type":"user"`, `"ai-title"`, `"custom-title"`,
  `"cwd"`); el resto se salta sin leer.
- **Lectura del principio**: línea a línea hasta tener el primer cwd y el primer mensaje, con
  un tope (1 MB; medido: el primer mensaje más lejano está a 822 KB y el primer cwd a 126 KB).
  **Final**: los últimos 64 KB.
- **Hilo**: al abrir el cuadro, un hilo de fondo recorre `~/.claude/projects/*/*.jsonl` y
  publica las filas en un `Arc<Mutex<…>>` con `ctx.request_repaint()`. Guarda en memoria por
  archivo `(mtime, tamaño, Past)`: en las siguientes aperturas solo vuelve a leer los archivos
  que cambiaron y quita los que ya no están. Con el cuadro cerrado no hace nada (`Switch`, como
  `procs.rs`/`ports.rs`, o un hilo por apertura; lo que sea más simple). En memoria solo queda
  lo que se ve (estimado ~170 KB para 331 sesiones).
- **Ruta de prueba**: `COLIBRI_CLAUDE_PROJECTS` cambia `~/.claude/projects`, como
  `COLIBRI_CLAUDE_SESSIONS` en `claude.rs` (regla 7: las pruebas no leen la carpeta real).
- **`claude::safe_id`** pasa a `pub(crate)` y filtra el id (el nombre del archivo); los que no
  pasan no salen.
- **«hace 3 d»**: `chrome.ago` llega hoy solo hasta horas («720 h»). Se le añaden días a
  partir de 24 h en los dos idiomas. Esto cambia también el tiempo que enseña el panel de
  agentes, y para bien.
- **Guion y filtro**: el paso `type` escribe en la terminal, no en el cuadro, así que para
  filtrar en el guion se usa `key <letra>`, o se enseña a `type` a escribir en el cuadro
  abierto. Lo que sea más simple.
- **Overlay**: variante `Overlay::Sessions { query: String, sel: usize }` en `overlay.rs` con
  su `sessions_ui`, sobre `modal` y con el mismo aspecto que la paleta (filas de dos líneas).
- **Textos** en `i18n/overlay.rs` (es/en): título de la acción, «Leyendo sesiones…», «No hay
  sesiones de Claude Code», «Nada coincide», «N de M», los cuatro grupos, «abierta en una
  pestaña», «abierta en otra terminal», «la carpeta ya no existe», los pies. Entrada del menú en
  `i18n/menu.rs`.
- **Acción nueva**: todo lo que pide «Una acción nueva» en AGENTS.md (`Cmd`, `App::run`,
  `config::Keys` + valor por defecto, tabla de `Keys::new`, paleta, `App::menu_spec`).
- **Guion de depuración**: `open sessions` (variante de `open`); el resto ya existe (`type`,
  `key down`, `key enter`, `shot`). Probar con `COLIBRI_CLAUDE_PROJECTS` apuntando a una
  carpeta de prueba con sesiones inventadas y un `claude` falso (script con `sleep`).
- **AGENTS.md**: `recent.rs` en «Arquitectura», el paso en el guion, `COLIBRI_CLAUDE_PROJECTS`
  en las variables, y una entrada en «Cosas que no se ven…» con el formato de los datos y por qué
  se leen solo el principio y el final.

## Pruebas y medidas

- Unitarias en `recent.rs`: contenido como cadena y como lista; se salta lo que empieza por
  `<` y lo de `isSidechain`; `customTitle` gana a `aiTitle` y vale el último; línea cortada al
  principio del final y al final del archivo; vale el primer `cwd` y no el último; ids raros
  rechazados; filtro con tildes y varias palabras; grupos por día alrededor de medianoche.
- Captura del guion con el cuadro abierto, filtrado y con una fila de cada tipo (normal,
  abierta en pestaña, carpeta inexistente).
- Medir (regla 6): cuánto tarda la primera lectura y la segunda (archivos sin cambios), la
  memoria con `footprint` antes y después de abrir el cuadro, y que con el cuadro cerrado no
  haya despertares (`top -stats csw`). **Quién y con qué datos** (decisión mía): lo mide el
  agente que lo construya, contra la `~/.claude/projects` real y **solo leyendo**. La regla 7
  prohíbe escribir ahí, no leer, y es la misma lectura que hace la función. De esa carpeta no
  se imprime ni se guarda contenido: solo tiempos y memoria. Las capturas del guion se hacen
  siempre con sesiones inventadas (`COLIBRI_CLAUDE_PROJECTS`), para que no salgan títulos
  reales. Cada medida dice con qué datos se tomó.

## Medidas de partida (2026-12-09, este Mac, scripts de Python de solo lectura)

- 331 sesiones, 1,4 GB (más 0,9 GB de subagentes, fuera). Mediana 1,7 MB, máximo 74 MB.
- 265 con título (`ai-title`/`custom-title`); solo 3 cambian de título dentro del archivo.
- 297 con primer mensaje de texto. Todas con `entrypoint: "cli"` (no hay que filtrar sesiones
  de `claude -p`).
- Texto de usuario y asistente: 17,5 MB en total (por si algún día se busca dentro).
