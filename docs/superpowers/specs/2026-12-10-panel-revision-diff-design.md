# Panel de revisión de cambios (diff)

## Por qué

Cuando un agente termina un cambio hoy hay que abrir el IDE para ver qué tocó y retocarlo. Se
quiere revisar y ajustar desde Colibrí: ver lo que entra y lo que sale archivo por archivo,
preparar bloques para el commit, pedir cambios al agente señalando una línea y corregir a mano
una línea suelta, sin salir de la terminal. Warp tiene algo parecido (su panel de revisión) y
sirve de referencia de técnica, nunca de código (AGPL, regla 3 de `AGENTS.md`).

**Éxito**: tras un turno de un agente, abrir el panel, recorrer los cambios con el teclado,
mandar dos o tres comentarios al agente, arreglar una línea y preparar lo bueno, sin abrir otro
programa.

**No es**: un IDE (sin árbol de proyecto, sin buscar en el repo, sin LSP, sin abrir archivos
sin cambios), ni un cliente de git (sin commit, push, ramas ni historial), ni una vista de lo
que falta por traer o subir del remoto (queda para más adelante).

**Sería un fracaso aunque funcione** si: el panel cerrado cuesta algo; abierto en reposo
despierta hilos o repinta; un diff grande traba la terminal; guardar pisa lo que un agente
acaba de escribir.

## Qué se ve

Un panel a la derecha de la terminal (en el lado contrario al de los agentes), redimensionable,
que se puede ampliar a toda la zona de la terminal. Ocupa el mismo hueco que Puertos y Procesos:
en una pestaña con el diff abierto, el diff ocupa ese hueco (Puertos y Procesos, que son de toda
la app, no se cierran: solo no se ven en esa pestaña), y abrir Puertos o Procesos estando en ella
cierra su diff (*decisión propia*: dos paneles apilados en el mismo lado dejarían la terminal
demasiado estrecha). El cuadro de uso a toda la ventana (⌘⇧U) se dibuja por encima del panel ampliado:

```
 ⑂ main  ~/Desktop/proyects/colibri       21 archivos +3148 −175   ⤢  ✕
 ⌄ Cargo.toml  +1 −1
 ⌄ README.md   +7 −3                                   ● sin guardar
   ⇕  1 línea sin cambios
   3     App de notas nativa…
       − Cada nota es un archivo…          ← fondo rojo tenue, barra roja a la izquierda
   5   + Cada nota es un archivo…          ← fondo verde tenue, barra verde
   ⇕  37 líneas sin cambios   impl App {   ← el contexto: la línea de cabecera del bloque
 › src/git.rs  +40 −2   preparado           ← plegado
 ──────────────────────────────────────────────────────────────────────
 ↑↓ desplazar   n p cambio   c comentar   s preparar   ⌘S guardar   esc cerrar
```

- **Cabecera**: rama, carpeta (con `~`), total de archivos y de líneas `+N −M`, botón ampliar
  (⤢, alterna panel / toda la zona de la terminal) y cerrar (✕).
- **Archivo**: cabecera plegable con su ruta relativa y `+N −M`. Los archivos nuevos sin
  seguir por git salen enteros como añadidos; los borrados, enteros como quitados; los
  renombrados, `viejo → nuevo`. Los binarios dicen «binario» sin contenido.
- **Bloques**: diff unificado con 3 líneas de contexto, número de línea del lado nuevo, `+`/`−`
  y colores de la paleta (`pal.done` para lo que entra, `pal.ansi[1]` para lo que sale, con
  fondo tenue). El estado de preparado se lleva **por línea**; un bloque cuyas líneas están
  todas en el índice lleva la marca «preparado», y uno con unas sí y otras no, «parcial».
- **Tramos sin cambios** entre bloques: una fila «⇕ N líneas sin cambios» con el contexto de
  git (la función que los contiene). Clic o Enter los despliega leyendo el archivo.
- **Pie**: las teclas disponibles, en el idioma de la interfaz.
- **Barra de estado**: la caja `± N` pasa a `± N +A −B` y se puede pulsar (abre el panel), como
  ya pasa con las de carpeta y rama. `+A −B` cuenta solo los archivos seguidos por git (sale de
  `--numstat` sin leer archivos); la cabecera del panel suma además los sin seguir
  (*decisión propia*: así el panel cerrado no lee archivos).
- **Atajo** para abrir y cerrar: `toggle_diff`, por defecto `cmd+shift+d` (libre hoy), en
  `config.rs`, la barra de menús (Visualización) y la paleta.

**El panel es de cada pestaña** (pedido por la persona el 2026-12-11, tras probar la fase 1, en la
que era uno para toda la app). Cada pestaña recuerda si su panel está abierto o cerrado, si está
ampliado, qué archivos y tramos tiene plegados o desplegados y por dónde iba; al volver a ella se
encuentra igual, con la misma línea a la vista. Abrirlo en una pestaña no lo abre en las demás ni en
otras ventanas, y una pestaña que pasa a otra ventana se lo lleva. Solo se calcula el diff de la
pestaña activa: las de fondo guardan su estado de vista, pero no el diff ni lo leído para los tramos,
ni lanzan consultas; al volver se recalcula al momento. Cerrar una pestaña suelta todo lo de su panel.
El panel muestra el repositorio de la carpeta de su pestaña. Fuera de un repositorio dice «Esta carpeta no es un repositorio git»; sin
cambios, «Sin cambios».

## Qué se compara

Los cambios locales sin commit contra el último commit: `git diff HEAD` (lo preparado y lo no
preparado juntos) más los archivos sin seguir (`git ls-files --others --exclude-standard`). En
un repositorio sin commits todavía, contra el árbol vacío.

## Teclado y acciones

El teclado es del panel cuando tiene el foco (clic en él o al abrirlo con el atajo); `esc` o un
clic en la terminal se lo devuelve a la terminal.

- `↑ ↓` desplazan; `n` / `p` saltan al bloque siguiente / anterior (cruzando archivos); `⌘↑ ⌘↓`
  al archivo siguiente / anterior. Hay siempre una **línea elegida** (resaltada), que es sobre la
  que actúan `c`, `s` y la edición.
- `s` **prepara** el bloque de la línea elegida (`git apply --cached` con el parche de ese
  bloque contra el índice); si estaba **parcial**, prepara lo que falta; si ya estaba entero
  preparado, lo **quita** del índice (`git apply --cached --reverse`). Es lo que hacen los
  editores habituales (*decisión propia*). Tras la acción se vuelve a calcular el diff sin esperar.
- `c` abre un campo de una línea bajo la línea elegida. Enter **escribe en el prompt del agente
  de la pestaña activa**, sin pulsar Enter por él, como un pegado (`Session::paste`, que respeta
  el modo de pegado entre corchetes):
  `src/git.rs:120 <comentario>` (con rango `src/git.rs:120-125` si hay varias líneas elegidas
  con ⇧↑↓). La ruta va relativa a la carpeta de la pestaña si el archivo cuelga de ella y, si
  no, absoluta. Una línea quitada no tiene número en el lado nuevo: se cita el de la línea nueva
  donde estaba y su texto, `src/git.rs:120 (línea quitada: «…») <comentario>` (*decisión
  propia*: así el agente sabe a qué se refiere sin ambigüedad). Varios comentarios se van sumando en el prompt; la persona decide cuándo mandarlo.
  Si la pestaña activa no tiene un agente en marcha, `c` no hace nada y el pie lo dice
  («sin agente en esta pestaña»).
- **Edición**: ver la fase 4.

## Cómo se construye (enfoque A, elegido)

Se consideraron tres caminos:

- **A. Panel propio en Colibrí** (elegido): datos del `git` del sistema, dibujo propio con egui,
  resaltado con tree-sitter, editor de líneas propio. Es lo único que permite editar en el
  diff y mandar comentarios al agente, sin dependencias externas para el usuario.
- **B. Herramienta externa en un panel** (lazygit, tig, delta): casi gratis, pero sin edición
  ni comentarios al agente y obliga a tener esas herramientas. Descartado: no cumple el porqué.
- **C. Panel propio solo de lectura con «abrir en el editor»**: la mitad de coste, pero vuelve
  a abrir el IDE. Queda absorbido como la fase 1 de A.

### Datos (`src/diff.rs`, nuevo)

- Todo sale de `git` por la línea de órdenes, como `git.rs` (`--no-optional-locks`, stdin y
  stderr a null), en un hilo aparte que se lanza solo cuando hace falta y termina: **sin hilos
  vivos en reposo** (regla 5). Al acabar, `shell::wake_all()`.
- `git diff HEAD --numstat -z` da los totales (también para la caja de la barra de estado,
  junto al `git status` que ya corre en `git::Watch`, en la misma pasada del hilo para no lanzar
  dos procesos cada vez). `git diff HEAD -U3 --no-color --no-ext-diff` da los bloques, que se
  parsean a una estructura propia (archivo → bloques → líneas con su tipo y números).
- Para saber qué está preparado: `git diff --cached` (HEAD → índice) y cruzar sus bloques con
  los del diff mostrado. Para `s`, el parche se construye contra el índice (`git diff` índice →
  árbol de trabajo) con los bloques que solapan el elegido.
- **Cuándo se recalcula**: al abrir el panel, al cambiar de pestaña o carpeta, tras una acción
  propia (`s`, guardar) y, con el panel abierto, cuando hay salida en la pestaña, con el mismo
  hueco mínimo de 3 s (`MIN_GAP`). Ojo: `Session::git_activity` (la señal de la caja `±`) se
  congela mientras hay un programa delante del shell, que es justo cuando trabaja un agente, así
  que con el panel abierto se usa la actividad **sin congelar**: el diff se ve crecer mientras el
  agente escribe, como mucho un `git diff` cada 3 s y ninguno si no hay salida. Además, al pasar
  el agente a «terminó» se recalcula sin esperar. Con el panel cerrado no cambia nada respecto a
  hoy. (Elegido por la persona: en vivo, frente a recalcular solo al terminar el turno.)
- El resultado nuevo sustituye al anterior conservando qué archivos estaban plegados, qué tramos
  desplegados y la posición (por archivo y número de línea, no por fila).

### Límites para que nada se trabe

- Un archivo con más de 3.000 líneas cambiadas, o de más de 1 MB, sale plegado con «diff grande:
  mostrar». Un archivo sin seguir de más de 1 MB, o binario (NUL en los primeros 8 KB), no se
  lee.
- Se pinta solo lo visible: la lista se aplana en filas de alto fijo (una por línea de diff,
  cabecera o tramo plegado) y se dibujan las que caben en pantalla. Ni el parseo ni el pintado
  pasan por todas las filas en cada cuadro.

### Dibujo

- Panel con `egui::Panel::right("diff")` (o `left`, según el lado de los agentes), declarado
  como el de Puertos y Procesos. Ampliado, ocupa el `CentralPanel` en lugar de la terminal (la
  sesión sigue viva y recibiendo salida; solo no se dibuja).
- Fuente monoespaciada de la terminal (`term` / `term-bold`), a un tamaño algo menor que el de
  la rejilla. Iconos a mano con `Painter`, como el resto del cromo.
- Textos en `src/i18n/` (español e inglés).
- Repintado bajo demanda: se pide cuadro al llegar un diff nuevo, al mover la selección y al
  escribir; nada continuo.

### Resaltado de sintaxis (fase 3)

- `tree-sitter` + `tree-sitter-highlight` con un juego de gramáticas: Rust, TypeScript/TSX,
  JavaScript, JSON, TOML, Markdown, Python, Go, Swift, Bash, YAML, CSS y HTML. Por extensión del
  archivo; sin gramática, texto plano.
- Se resalta el archivo entero del lado nuevo (y el viejo para las líneas quitadas) una sola vez
  por versión del diff, en el hilo del diff, no en el de la interfaz; los colores salen de la
  paleta ANSI del tema para casar con la terminal.
- Se mide el aumento del binario y del tiempo de compilación y se dice en el PR (regla 6). Si
  alguna gramática dispara el tamaño, se quita y se dice.

### Edición en el diff (fase 4)

- Editables: las líneas del lado nuevo (contexto y añadidas). Las quitadas no.
- Mientras se edita, el diff **no se recalcula en memoria**: la línea tocada se ve en su sitio
  con una marca de «editada», y el diff real llega al guardar (*decisión propia*: recalcular sin
  `git` exige un diff propio, caro para lo que aporta).
- Escribir con la línea elegida entra en modo edición (cursor de texto). Enter parte la línea,
  Retroceso al principio la une con la anterior, ⌘Z / ⇧⌘Z deshacen y rehacen dentro del archivo.
  Método de entrada y teclas muertas como en la terminal (`preedit`).
- La edición va sobre una copia en memoria del archivo entero; la cabecera del archivo muestra
  «● sin guardar». ⌘S escribe el archivo (a un temporal en la misma carpeta y `rename`) y
  recalcula el diff.
- **No pisar al agente**: al empezar a editar se anotan tamaño y fecha de modificación; si al
  guardar han cambiado, no se escribe y se pregunta «El archivo cambió fuera. ¿Sobrescribir o
  descartar tus cambios?». Mientras hay cambios sin guardar en un archivo, los diffs nuevos no
  sustituyen ese archivo (los demás sí).
- Cerrar el panel, cambiar de pestaña o salir con cambios sin guardar pregunta antes.

## Fases (cada una útil por sí sola)

1. **Solo lectura**: `diff.rs` (datos, parseo, límites), panel con cabecera, archivos
   plegables, tramos plegados y desplegables, ampliar y cerrar, caja `± N +A −B` pulsable,
   atajo, menú y paleta, `↑ ↓ n p ⌘↑ ⌘↓`, y **un panel por pestaña**.

Todas las fases van en la misma rama (`feat/panel-diff`) y se fusionan a `main` juntas
(decisión de la persona, 2026-12-11), en vez de un PR por fase.
2. **Acciones**: `s` preparar / quitar, marca «preparado», `c` comentar al agente, selección
   de varias líneas.
3. **Resaltado** con tree-sitter.
4. **Edición** con guardado y protección.

## Verificación

- Pruebas de unidad en `diff.rs`: parseo de diffs (renombrados, binarios, sin salto de línea
  final, archivos nuevos y borrados, rutas con espacios y acentos), construcción del parche de
  `s` y su aplicación sobre un repositorio temporal real.
- Pasos de guion (regla 8), con capturas: `diff open|close|expand`, `diff fold <n>`,
  `diff unfold <n>` (tramo sin cambios), y el resto por los `key` que ya existen (`key n`,
  `key s`, `key c`, `type …`, `key cmd+s`).
- Medido y dicho en cada PR: cuadros por segundo con el panel abierto en reposo
  (`COLIBRI_FPS`, debe ser 0), cambios de contexto con `top … -stats csw`, tiempo de un diff de
  ~20.000 líneas y, en la fase 3, tamaño del binario antes y después.

## Lo que queda al constructor

- La forma exacta de la estructura del diff, de las filas aplanadas y de cómo se reparte el
  código entre `diff.rs` y `main.rs` (o un `diff_view.rs`).
- Los tamaños, márgenes y colores exactos dentro de la paleta, a juego con el resto del cromo.
- El texto exacto de los mensajes, en los dos idiomas.
