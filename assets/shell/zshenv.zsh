# Integración de Colibrí con zsh.
#
# Colibrí arranca zsh con ZDOTDIR apuntando a la carpeta de este archivo, así que zsh lo
# lee como si fuera tu .zshenv. Lo primero que hace es devolver ZDOTDIR a su valor y
# cargar tu .zshenv de verdad: el resto del arranque (.zprofile, .zshrc, .zlogin) es el
# tuyo, sin tocar.
#
# Añade un gancho `precmd` que envuelve el prompt en un hiperenlace (OSC 8)
# «colibri-prompt:<carpeta>». No se ve, pero las celdas del prompt quedan marcadas en la
# terminal: Colibrí sabe así qué celdas son prompt y en qué carpeta se pintó, sin
# adivinarlo por el texto. Y un gancho `preexec` que apunta cada comando con su hora y su
# carpeta en el registro que indica Colibrí, para la lista de ↑. En otra terminal esto no
# se carga.

if [[ -n ${COLIBRI_ZDOTDIR+x} ]]; then
  export ZDOTDIR=$COLIBRI_ZDOTDIR
  unset COLIBRI_ZDOTDIR
else
  unset ZDOTDIR
fi
# Dónde apuntar los comandos (vacío: en ninguna parte). Se guarda en una variable del shell
# y se quita del entorno: así no la heredan los programas de la pestaña, ni otro Colibrí
# que se lance desde ella.
typeset -g _colibri_log=${COLIBRI_CMDLOG-}
unset COLIBRI_CMDLOG
if [[ -r ${ZDOTDIR:-$HOME}/.zshenv ]]; then
  builtin source -- ${ZDOTDIR:-$HOME}/.zshenv
fi

if [[ -o interactive ]]; then
  # Deja en REPLY el texto codificado byte a byte (%XX), con el % doblado porque va
  # dentro de PROMPT. Así ningún carácter de la ruta puede cortar la secuencia ni
  # expandirse como parte del prompt.
  _colibri_encode() {
    emulate -L zsh
    unsetopt multibyte
    local s=$1 c
    local -i i
    REPLY=
    for (( i = 1; i <= $#s; i++ )); do
      c=$s[i]
      if [[ $c == [A-Za-z0-9/._~-] ]]; then
        REPLY+=$c
      else
        REPLY+=%%${(l:2::0:)$(( [##16] #c ))}
      fi
    done
  }

  # Envuelve PROMPT con la marca de la carpeta actual.
  _colibri_mark() {
    emulate -L zsh
    local open=$'%{\e]8;;colibri-prompt:' close=$'%{\e]8;;\a%}' REPLY
    # Quita la marca del prompt anterior, si el tema no ha vuelto a escribir PROMPT.
    if [[ $PROMPT == ${open}* ]]; then
      PROMPT=${PROMPT#${open}*'%}'}
      PROMPT=${PROMPT%${close}}
    fi
    if [[ -n $PROMPT ]]; then
      # La carpeta solo se vuelve a codificar cuando cambia.
      if [[ $PWD != ${_colibri_pwd-} ]]; then
        _colibri_encode $PWD
        typeset -g _colibri_pwd=$PWD _colibri_enc=$REPLY
      fi
      # Tras la carpeta, cómo acabó el comando anterior: «;s=<código>;t=<milisegundos>».
      PROMPT=${open}${_colibri_enc}${_colibri_result-}$'\a%}'${PROMPT}${close}
    fi
  }

  # Anota cuándo empieza cada comando, para saber cuánto duró.
  _colibri_preexec() {
    typeset -gF _colibri_t0=$EPOCHREALTIME
    # Apunta el comando para la lista de ↑ (ver `history.rs`): hora, carpeta y el comando
    # tal cual, separados por 0x1f y acabados en NUL. No se guarda lo que zsh tampoco
    # guardaría: con `$1` vacío (historial apagado), lo que empieza por espacio (como
    # `hist_ignore_space`) y lo que encaja con `HISTORY_IGNORE`. Lo que rechace un gancho
    # `zshaddhistory` sí se apunta: no hay forma de saberlo desde aquí.
    [[ -n $_colibri_log && -n $1 && $1 != ' '* ]] || return 0
    [[ -n ${HISTORY_IGNORE-} && $1 == ${~HISTORY_IGNORE} ]] && return 0
    # `sysopen`/`syswrite` (zsh/system) en vez de `print >>`: crea el archivo con 600 aunque
    # lo hayan borrado y sin mirar `noclobber`, falla en silencio (`2>/dev/null` no calla un
    # `>>` que no se puede abrir) y escribe de una vez, así que dos pestañas a la vez no
    # mezclan registros largos. Solo builtins: nada de procesos que retrasen el comando.
    # Todo entre comillas: aquí no rige `emulate -L zsh` y con `sh_word_split` una ruta con
    # espacios se partiría.
    local fd
    sysopen -a -m 600 -o creat -u fd -- "$_colibri_log" 2>/dev/null || return 0
    syswrite -o $fd -- "$EPOCHSECONDS"$'\x1f'"$PWD"$'\x1f'"$1"$'\0' 2>/dev/null
    exec {fd}>&-
  }

  # La marca hay que ponerla después del último gancho: los temas escriben PROMPT en el
  # suyo. Ponerse el último no basta, porque powerlevel10k se recoloca al final en cada
  # prompt; así que, si el último gancho es de otro, se envuelve esa función (una vez)
  # para que marque el prompt al terminar, conservando su código de salida.
  _colibri_precmd() {
    local -i colibri_status=$?
    emulate -L zsh
    if (( ! ${+_colibri_ready} )); then
      typeset -g _colibri_ready=1
      _colibri_sel_setup
      # Para probar sin tocar el historial real: `/etc/zshrc` de macOS pone
      # HISTFILE=~/.zsh_history después de leer el entorno, así que se aplica aquí, en el
      # primer prompt (tras `/etc/zshrc` y el `.zshrc`), antes de que se ejecute nada.
      [[ -n ${COLIBRI_HISTFILE-} ]] && HISTFILE=$COLIBRI_HISTFILE
    fi
    # Comandos, alias y órdenes internas que conoce el shell, para que Colibrí los sugiera
    # con Tab en la primera palabra; a qué equivale cada alias (`gco` → `git checkout`, para
    # ofrecer ramas) y la ruta de cada orden (para el panel de detalles), en pares separados
    # por NUL; y en `names`, funciones y palabras reservadas. Solo se reescriben si cambia el PATH (el primer prompt, tras el `.zshrc`, ya
    # cuenta como cambio).
    if [[ $PATH != ${_colibri_path-} ]]; then
      typeset -g _colibri_path=$PATH
      { print -rl -- ${(k)commands} ${(k)aliases} ${(k)builtins} \
          >| $HOME/Library/Caches/colibri/zsh/commands
        print -rN -- ${(kv)aliases} >| $HOME/Library/Caches/colibri/zsh/aliases
        print -rN -- ${(kv)commands} >| $HOME/Library/Caches/colibri/zsh/paths
        # Funciones y palabras reservadas: también son órdenes válidas (para no marcarlas
        # como inexistentes); no se sugieren con Tab.
        print -rl -- ${(k)functions} ${(k)reswords} \
          >| $HOME/Library/Caches/colibri/zsh/names } 2>/dev/null
    fi
    # Solo si de verdad se ejecutó algo (un Enter vacío o un ^C no cuentan).
    typeset -g _colibri_result=
    if (( ${+_colibri_t0} )); then
      # Entero al asignarlo (`typeset -i` trunca): `int()` es de zsh/mathfunc, que no
      # siempre está cargado, y sin él cada comando imprimía «unknown function: int».
      typeset -i _colibri_ms=$(( (EPOCHREALTIME - _colibri_t0) * 1000 ))
      _colibri_result=";s=$colibri_status;t=$_colibri_ms"
      unset _colibri_t0
    fi
    local last=$precmd_functions[-1]
    if [[ $last == _colibri_precmd ]]; then
      _colibri_mark
    elif [[ $last =~ '^[A-Za-z0-9_.:-]+$' ]] && (( ! $+functions[_colibri_wrapped_$last] )) &&
      functions -c -- $last _colibri_wrapped_$last 2>/dev/null; then
      eval "$last() { _colibri_wrapped_$last \"\$@\"; local -i ret=\$?; _colibri_mark; return ret }"
    fi
  }

  # ── Selección en la línea de comandos ──────────────────────────────────────────────
  # Shift+flechas, ⌘A y el ratón seleccionan texto del comando como en un editor: escribir
  # lo sustituye, borrar lo borra, ⌘C/⌘X lo copian o cortan. La selección es la «región»
  # de zle (marca + cursor), que el propio zsh pinta. Mientras hay selección manda el mapa
  # de teclas `colibri-sel`: lo que no sea de la selección la suelta y repite la tecla en
  # el mapa normal, así que ningún widget tuyo se entera.

  _colibri_sel_on() {
    REGION_ACTIVE=1
    if [[ $KEYMAP != colibri-sel ]]; then
      typeset -g _colibri_keymap=$KEYMAP
      zle -K colibri-sel
    fi
  }
  _colibri_sel_off() {
    REGION_ACTIVE=0
    [[ $KEYMAP == colibri-sel ]] && zle -K ${_colibri_keymap:-main}
    return 0
  }
  # Mueve el cursor con el widget dado, dejando la marca donde empezó la selección.
  _colibri_sel_move() {
    (( REGION_ACTIVE )) || MARK=$CURSOR
    _colibri_sel_on
    zle $1
  }
  _colibri_sel_left() { _colibri_sel_move .backward-char }
  _colibri_sel_right() { _colibri_sel_move .forward-char }
  _colibri_sel_word_left() { _colibri_sel_move .backward-word }
  _colibri_sel_word_right() { _colibri_sel_move .forward-word }
  # Entre las líneas de un comando de varias (Shift+↑/↓) y hasta su principio o su final
  # (Shift+⌥+↑/↓). Sin esto zle dejaba escrito el resto de la secuencia («[1;4A»).
  _colibri_sel_up() { _colibri_sel_move .up-line }
  _colibri_sel_down() { _colibri_sel_move .down-line }
  _colibri_sel_top() {
    (( REGION_ACTIVE )) || MARK=$CURSOR
    _colibri_sel_on
    CURSOR=0
  }
  _colibri_sel_bottom() {
    (( REGION_ACTIVE )) || MARK=$CURSOR
    _colibri_sel_on
    CURSOR=$#BUFFER
  }
  _colibri_sel_home() { _colibri_sel_move .beginning-of-line }
  _colibri_sel_end() { _colibri_sel_move .end-of-line }
  _colibri_sel_all() {
    (( $#BUFFER )) || return 0
    MARK=0
    CURSOR=$#BUFFER
    _colibri_sel_on
  }
  # Deja en REPLY el texto seleccionado y en `reply` sus dos extremos.
  _colibri_sel_text() {
    local -i a=MARK b=CURSOR
    (( a > b )) && { a=CURSOR; b=MARK }
    reply=($a $b)
    REPLY=${BUFFER[a+1,b]}
  }
  _colibri_sel_erase() {
    local REPLY
    local -a reply
    _colibri_sel_text
    BUFFER=${BUFFER[1,reply[1]]}${BUFFER[reply[2]+1,-1]}
    CURSOR=$reply[1]
    _colibri_sel_off
  }
  _colibri_sel_delete() { (( ! REGION_ACTIVE )) || _colibri_sel_erase }
  # Escribir (o pegar) con algo seleccionado: se borra y la tecla sigue su camino.
  _colibri_sel_replace() {
    _colibri_sel_erase
    zle -U "$KEYS"
  }
  # Cualquier otra tecla: se suelta la selección y la tecla se repite en el mapa normal.
  _colibri_sel_leave() {
    _colibri_sel_off
    zle -U "$KEYS"
  }
  _colibri_sel_copy() {
    (( REGION_ACTIVE )) || return 0
    local REPLY
    local -a reply
    _colibri_sel_text
    print -rn -- $REPLY | command pbcopy
  }
  _colibri_sel_cut() {
    (( REGION_ACTIVE )) || return 0
    _colibri_sel_copy
    _colibri_sel_erase
  }
  # Vacía el comando entero (y suelta la selección, si la hay): Colibrí lo manda antes de
  # escribir uno del historial. `^U` (kill-whole-line) solo borra la línea del cursor, y
  # de un comando de varias líneas quedaban las de arriba.
  _colibri_sel_clear() {
    BUFFER=
    _colibri_sel_off
  }

  # Se instala en el primer prompt, después de tu .zshrc, para que este no pise las teclas.
  _colibri_sel_setup() {
    emulate -L zsh
    local w map
    for w in left right up down top bottom word_left word_right home end all delete replace \
      leave copy cut clear; do
      zle -N _colibri_sel_$w
    done
    bindkey -N colibri-sel
    bindkey -M colibri-sel -R '^@'-'^?' _colibri_sel_leave
    bindkey -M colibri-sel -R ' '-'~' _colibri_sel_replace
    bindkey -M colibri-sel -R '\M-^@'-'\M-^?' _colibri_sel_replace
    bindkey -M colibri-sel '^?' _colibri_sel_delete '^H' _colibri_sel_delete \
      '^[[3~' _colibri_sel_delete '^[[200~' _colibri_sel_replace
    for map in emacs viins colibri-sel; do
      bindkey -M $map '^[[1;2D' _colibri_sel_left '^[[1;2C' _colibri_sel_right \
        '^[[1;2A' _colibri_sel_up '^[[1;2B' _colibri_sel_down \
        '^[[1;4A' _colibri_sel_top '^[[1;4B' _colibri_sel_bottom \
        '^[[1;4D' _colibri_sel_word_left '^[[1;4C' _colibri_sel_word_right \
        '^[[1;2H' _colibri_sel_home '^[[1;2F' _colibri_sel_end \
        '^[[77;a~' _colibri_sel_all '^[[77;c~' _colibri_sel_copy '^[[77;x~' _colibri_sel_cut \
        '^[[77;k~' _colibri_sel_clear
    done
    # La selección, del color de selección del tema de Colibrí.
    if [[ -n ${COLIBRI_SELECTION-} ]]; then
      typeset -ga zle_highlight
      zle_highlight=(${zle_highlight:#region:*} region:bg=$COLIBRI_SELECTION)
    fi
  }

  zmodload zsh/datetime
  # Para apuntar los comandos (`_colibri_preexec`); sin el módulo no se apunta nada.
  if [[ -n $_colibri_log ]] && ! zmodload -F zsh/system b:sysopen b:syswrite 2>/dev/null; then
    _colibri_log=
  fi
  typeset -ga precmd_functions preexec_functions
  precmd_functions+=(_colibri_precmd)
  preexec_functions+=(_colibri_preexec)
fi
