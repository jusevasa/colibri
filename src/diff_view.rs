//! Modelo de la vista del panel de revisión: aplana un `Diff` en filas de alto fijo
//! (cabeceras, tramos sin cambios, líneas), con plegado, tramos desplegables, navegación
//! y un ancla que sobrevive a un diff nuevo; la edición de las líneas del lado nuevo (con
//! un `diff_edit::Buffer` por archivo); y `show`, que lo dibuja.

use crate::config::Palette;
use crate::diff::{self, Diff, File, Hunk, Kind, Loaded, Stage, Status};
use crate::diff_edit::{Buffer, Cursor, SaveError};
use crate::highlight::Span;
use crate::i18n;
use egui::{Align2, Color32, FontFamily, FontId, Key, Modifiers, Pos2, Rect, Sense, Stroke, Vec2};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Row {
    /// Cabecera del archivo i.
    File(usize),
    /// Tramo sin cambios antes del bloque `hunk`.
    Gap {
        file: usize,
        hunk: usize,
        lines: u32,
    },
    /// Línea de un tramo desplegado (número del lado nuevo).
    Shown {
        file: usize,
        new: u32,
    },
    Line {
        file: usize,
        hunk: usize,
        line: usize,
    },
    /// «Diff grande: mostrar».
    Big(usize),
    Binary(usize),
    /// Sin seguir y sin leer (demasiado grande, fuera de los topes o un enlace): solo texto.
    Unread(usize),
    /// Línea escrita en el panel (partir una línea, pegar varias), sin línea del disco: va
    /// tras su vecina de arriba. `line` es su índice en el `Buffer` del archivo.
    Written {
        file: usize,
        line: usize,
    },
}

/// Un archivo en edición: su copia en memoria y la del diff con que se empezó (o la del
/// último diff que llegó sin cambios sin guardar). Mientras haya cambios sin guardar, los
/// diffs nuevos no sustituyen este archivo: se ve `file`, con las líneas del `Buffer`.
struct Edit {
    root: PathBuf,
    buf: Buffer,
    file: File,
    /// Tras guardar, hasta que llega un diff pedido después: el mapa de líneas con el disco
    /// de antes de guardar, que es el de `file` (`save` reinicia el del `Buffer`).
    hold: Option<Hold>,
}

/// El mapa con el disco anterior a un guardado: `to[m - 1]` es la línea de antes de la que
/// viene la línea m del disco guardado, y `from` al revés. `launched`: `diff::launched()` al
/// guardar; un diff de una consulta posterior ya enseña lo guardado.
struct Hold {
    to: Vec<Option<u32>>,
    from: Vec<Option<u32>>,
    launched: u64,
    /// Ya llegó una consulta posterior y no se pudo soltar (el archivo no sale en ella y
    /// tiene cambios nuevos): `held_since` deja de pedir que se mezcle en cada pasada; se
    /// vuelve a intentar con el próximo diff distinto.
    tried: bool,
}

impl Edit {
    /// Línea del `Buffer` de la línea `n` del disco con que se hizo `file`.
    fn line_of(&self, n: u32) -> Option<usize> {
        match &self.hold {
            None => self.buf.from_disk(n),
            Some(h) => {
                let m = h
                    .from
                    .get((n as usize).checked_sub(1)?)
                    .copied()
                    .flatten()?;
                self.buf.from_disk(m)
            }
        }
    }

    /// Línea del disco con que se hizo `file` de la que viene la línea `b` del `Buffer`.
    fn disk_of(&self, b: usize) -> Option<u32> {
        let m = self.buf.to_disk(b)?;
        match &self.hold {
            None => Some(m),
            Some(h) => h.to.get((m as usize).checked_sub(1)?).copied().flatten(),
        }
    }

    /// Guarda y, si escribió, anota el mapa de antes (ver `Hold`).
    fn save(&mut self, force: bool) -> Result<(), SaveError> {
        let to: Vec<Option<u32>> = (0..self.buf.lines().len())
            .map(|b| self.disk_of(b))
            .collect();
        self.buf.save(force)?;
        let max = to.iter().flatten().max().copied().unwrap_or(0) as usize;
        let mut from = vec![None; max];
        for (b, o) in to.iter().enumerate() {
            if let Some(o) = o {
                from[*o as usize - 1] = Some(b as u32 + 1);
            }
        }
        self.hold = Some(Hold {
            to,
            from,
            launched: diff::launched(),
            tried: false,
        });
        Ok(())
    }
}

/// Lo que se puede hacer con el texto en edición (las teclas, ya traducidas).
#[derive(Clone, Debug, PartialEq)]
pub enum EditOp {
    /// Escribe o pega (con `\n` parte la línea).
    Insert(String),
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    /// Enter: parte la línea; la nueva lleva la sangría de la partida (si se parte después
    /// de ella).
    Newline,
    /// A la línea editable de arriba o de abajo, con la columna de partida (`State::goal`).
    Up,
    Down,
    Undo,
    Redo,
    /// ⌘X sin nada elegido: quita la línea del cursor (ya copiada).
    CutLine,
}

/// Espacios y tabuladores al principio de `text`.
fn leading_indent(text: &str) -> &str {
    let end = text
        .find(|c: char| c != ' ' && c != '\t')
        .unwrap_or(text.len());
    &text[..end]
}

/// Por qué `State::try_edit` no empezó a editar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Refusal {
    /// La fila o el archivo no se pueden editar.
    Cant,
    /// El archivo cambió en el disco desde el diff que se ve: hay que esperar al nuevo.
    Stale,
}

/// El disco (`lines`, el archivo recién leído) tiene lo que el diff enseña de `f` en su lado
/// nuevo: cada línea de contexto o añadida, en su número. Si no, el agente lo escribió desde
/// la consulta y las filas del diff caerían en otras líneas del `Buffer`.
fn matches_disk(f: &File, lines: &[String]) -> bool {
    f.hunks.iter().flat_map(|h| &h.lines).all(|l| match l.new {
        None => true,
        Some(n) => lines
            .get((n as usize).wrapping_sub(1))
            // Un `\r` suelto al final de un archivo sin salto final: el `Buffer` lo conserva y
            // el diff (`str::lines` sobre «\r\n\\ No newline…») no.
            .is_some_and(|t| {
                diff::cut(t) == l.text || diff::cut(t.trim_end_matches('\r')) == l.text
            }),
    })
}

/// Se puede editar el archivo: ni binario, ni grande, ni sin leer, ni pesado, ni en conflicto,
/// ni borrado (y luego, que no pase de `BIG_LINES` líneas, al abrirlo).
fn editable_file(f: &File) -> bool {
    !(f.binary || f.big || f.unread || f.heavy || f.conflict || f.status == Status::Deleted)
}

#[derive(Default)]
pub struct State {
    pub folded: HashSet<String>,
    pub opened: HashSet<(String, u32)>,
    pub shown_big: HashSet<String>,
    pub sel: usize,
    /// Otro extremo de la selección de varias líneas (⇧↑ ⇧↓), siempre en el archivo de `sel`;
    /// `None` = solo la fila `sel`. Cualquier otro movimiento la deshace.
    mark: Option<usize>,
    /// La selección se empezó con `V` (al estilo de vim): las flechas la amplían, como j y k,
    /// en vez de deshacerla.
    visual: bool,
    /// Fila donde empezó a arrastrarse el puntero (elige filas enteras hasta la de debajo).
    drag: Option<usize>,
    pub focus: bool,
    pub full: bool,
    /// La próxima pasada desplaza la lista para que se vea `sel` (tras moverla con el teclado
    /// o desde el guion).
    pub follow: bool,
    /// Desplazamiento de la lista en la última pasada.
    offset: f32,
    /// Alto de una fila en la última pasada (0 = aún no se dibujó).
    row_h: f32,
    /// Desplazamiento que aplicará la próxima pasada (lo fija `replace` para que lo que se
    /// estaba viendo no se mueva al llegar un diff nuevo).
    pending_offset: Option<f32>,
    /// Se desplazó con la rueda después del último movimiento con el teclado: la vista manda
    /// sobre la línea elegida (que puede haber quedado fuera) a la hora de anclar.
    wheel: bool,
    rows: Vec<Row>,
    valid: bool,
    texts: HashMap<String, Vec<String>>,
    /// Anclas de la línea elegida y de la vista que guardó `park` (la pestaña pasó al fondo):
    /// el primer `replace` sin diff viejo las usa para recolocar la vista.
    parked: Option<Anchors>,
    /// Lo escrito en el campo de comentario (`c`); `None` = cerrado. El campo no es una
    /// fila de `rows`: `rows_ui` lo intercala al dibujar bajo la última elegida, así los
    /// índices de las filas (la selección, las anclas) no cambian mientras se escribe.
    pub comment: Option<String>,
    /// El campo se acaba de abrir: la próxima pasada le da el foco de egui.
    comment_focus: bool,
    /// Lo escrito en un campo que se cerró sin enviar ni Esc (perdió el foco: un clic en otra
    /// parte, se desplazó fuera de la vista, la pestaña pasó al fondo): el próximo `c` lo
    /// abre con esto.
    draft: String,
    /// Archivos en edición, por ruta absoluta (la pestaña puede cambiar de carpeta y de repo
    /// con cambios sin guardar en el anterior): siguen aquí al salir de la edición con
    /// cambios sin guardar y al pasar la pestaña al fondo (`park`/`shed` no los sueltan).
    edits: HashMap<PathBuf, Edit>,
    /// Archivo con el cursor (ruta absoluta); `None` = el panel no está editando (las teclas
    /// son las suyas).
    editing: Option<PathBuf>,
    /// Columna a la que vuelven ↑↓ (la de la primera de una serie); otra tecla la olvida.
    goal: Option<usize>,
    /// Texto a medio componer (método de entrada, tecla muerta) y la pasada en que llegó.
    preedit: String,
    preedit_frame: u64,
    /// Dónde se dibujó el cursor de edición en la última pasada (para la ventana de
    /// composición del sistema).
    pub caret: Option<Rect>,
    /// Un archivo volvió a quedar sin cambios (⌘Z hasta el principio): mientras tuvo cambios
    /// su diff no se tocó, así que la ventana tiene que volver a mezclar (`take_remerge`).
    remerge: bool,
}

/// Anclas (ruta, línea nueva) de la fila elegida y de la que fija la vista.
type Anchors = (Option<(String, u32)>, Option<(String, u32)>);

/// Primera línea nueva del bloque y la siguiente a su final (un bloque que solo borra
/// tiene `new_len == 0` y `new_start` es la línea anterior al borrado).
fn span(h: &Hunk) -> (u32, u32) {
    if h.new_len == 0 {
        (h.new_start + 1, h.new_start + 1)
    } else {
        (h.new_start, h.new_start + h.new_len)
    }
}

/// Rango `[desde, hasta)` de líneas nuevas del tramo anterior al bloque `h` de `f`.
fn gap_range(f: &File, h: usize) -> Option<(u32, u32)> {
    if matches!(f.status, Status::Deleted | Status::Untracked) {
        return None;
    }
    let from = if h == 0 { 1 } else { span(&f.hunks[h - 1]).1 };
    let to = span(&f.hunks[h]).0;
    (to > from).then_some((from, to))
}

/// Número de línea nueva que representa una fila, si lo tiene.
fn row_new(diff: &Diff, row: Row) -> Option<u32> {
    match row {
        Row::Line { file, hunk, line } => {
            let h = &diff.files[file].hunks[hunk];
            // una línea quitada se ancla a la siguiente con número nuevo
            h.lines[line..]
                .iter()
                .find_map(|l| l.new)
                .or(Some(span(h).1))
        }
        Row::Shown { new, .. } => Some(new),
        Row::Gap { file, hunk, .. } => gap_range(&diff.files[file], hunk).map(|g| g.0),
        _ => None,
    }
}

/// ¿Los dos diffs dan las mismas filas? Iguales salvo, quizá, en lo del índice.
fn same_lines(a: &Diff, b: &Diff) -> bool {
    a.root == b.root
        && a.files.len() == b.files.len()
        && a.files.iter().zip(&b.files).all(|(x, y)| {
            x.path == y.path
                && x.status == y.status
                && x.binary == y.binary
                && x.big == y.big
                && x.unread == y.unread
                && x.heavy == y.heavy
                && x.hunks == y.hunks
        })
}

fn row_file(row: Row) -> usize {
    match row {
        Row::File(i) | Row::Big(i) | Row::Binary(i) | Row::Unread(i) => i,
        Row::Gap { file, .. }
        | Row::Shown { file, .. }
        | Row::Line { file, .. }
        | Row::Written { file, .. } => file,
    }
}

/// Recorta `text` a `max` caracteres con «…» al final si los pasa.
fn trimmed(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}\u{2026}", &text[..at]),
        None => text.to_string(),
    }
}

/// El texto que se pega. `cwd`: carpeta de la pestaña.
///
/// `ruta:N comentario` (`ruta:N-M` si la selección abarca varias líneas), con la ruta relativa
/// a `cwd` si el archivo cuelga de ella y absoluta si no. Una línea quitada sola lleva su
/// texto, porque su número es el de la línea nueva donde estaba: `ruta:N (línea quitada:
/// «texto») comentario`. Un tramo sin cambios plegado, las líneas que tapa (`ruta:N-M`). Una
/// cabecera o una fila sin líneas, solo la ruta. Vacío: `None`.
pub fn comment_text(
    diff: &Diff,
    rows: &[Row],
    sel: (usize, usize),
    cwd: &Path,
    comment: &str,
) -> Option<String> {
    let comment = comment.trim();
    if comment.is_empty() {
        return None;
    }
    let picked = rows.get(sel.0..=sel.1)?;
    let f = diff.files.get(row_file(*picked.first()?))?;
    let full = diff.root.join(&f.path);
    let path = full
        .strip_prefix(cwd)
        .unwrap_or(&full)
        .display()
        .to_string();
    // Una cabecera no tiene número: con ella en la selección no se cuenta. Un tramo sin
    // cambios plegado cuenta por todas las líneas que tapa.
    let spans: Vec<(u32, u32)> = picked
        .iter()
        .filter_map(|&r| match r {
            Row::File(_) => None,
            Row::Gap { file, hunk, .. } => {
                gap_range(&diff.files[file], hunk).map(|(from, to)| (from, to - 1))
            }
            r => row_new(diff, r).map(|n| (n, n)),
        })
        .collect();
    let place = match (
        spans.iter().map(|s| s.0).min(),
        spans.iter().map(|s| s.1).max(),
    ) {
        (Some(a), Some(b)) if a == b => format!("{path}:{a}"),
        (Some(a), Some(b)) => format!("{path}:{a}-{b}"),
        _ => path,
    };
    let removed = match picked {
        [Row::Line { file, hunk, line }] => {
            let l = &diff.files[*file].hunks[*hunk].lines[*line];
            (l.kind == Kind::Removed).then(|| trimmed(l.text.trim(), 80))
        }
        _ => None,
    };
    let t = &i18n::t().chrome;
    Some(match removed {
        Some(text) => format!(
            "{place} ({}: \u{ab}{text}\u{bb}) {comment}",
            t.diff_removed_line
        ),
        None => format!("{place} {comment}"),
    })
}

/// El pie con las teclas, `text` (pistas separadas por tres espacios), en el ancho que
/// admite `fits`: si no cabe, quita pistas enteras del medio, nunca la última («esc …»).
/// Si ni la última cabe sola, la devuelve igual (la recorta quien dibuja).
fn fit_hints(text: &str, fits: impl Fn(&str) -> bool) -> String {
    let mut segs: Vec<&str> = text.split("   ").collect();
    loop {
        let joined = segs.join("   ");
        if segs.len() <= 1 || fits(&joined) {
            return joined;
        }
        let droppable = segs.len() - 1;
        segs.remove(droppable / 2);
    }
}

/// Fila que sirve de ancla al llegar un diff nuevo: la elegida o, si se desplazó con la
/// rueda desde el último movimiento con el teclado, la primera visible.
fn view_row(sel: usize, offset: f32, row_h: f32, wheel: bool) -> usize {
    if wheel && row_h > 0.0 {
        (offset / row_h).floor().max(0.0) as usize
    } else {
        sel
    }
}

/// Desplazamiento con el que la fila `new_row` queda a la misma altura en pantalla que tenía
/// `old_row` con el desplazamiento `offset`.
fn kept_offset(old_row: usize, new_row: usize, row_h: f32, offset: f32) -> f32 {
    let y = old_row as f32 * row_h - offset;
    (new_row as f32 * row_h - y).max(0.0)
}

impl State {
    /// Marca las filas y los contenidos leídos como caducos (llegó un diff nuevo).
    pub fn invalidate(&mut self) {
        self.valid = false;
        self.texts.clear();
    }

    fn build(&self, diff: &Diff) -> Vec<Row> {
        let cap = diff
            .files
            .iter()
            .map(|f| 2 + f.hunks.iter().map(|h| h.lines.len() + 1).sum::<usize>())
            .sum();
        let mut rows = Vec::with_capacity(cap);
        for (i, f) in diff.files.iter().enumerate() {
            rows.push(Row::File(i));
            if self.folded.contains(&f.path) {
                continue;
            }
            if f.unread {
                rows.push(Row::Unread(i));
                continue;
            }
            if f.binary {
                rows.push(Row::Binary(i));
                continue;
            }
            if f.big && !self.shown_big.contains(&f.path) {
                rows.push(Row::Big(i));
                continue;
            }
            if let Some(e) = self.edit_of(diff, i) {
                self.build_edited(f, i, e, &mut rows);
                continue;
            }
            for (h, hunk) in f.hunks.iter().enumerate() {
                if let Some((from, to)) = gap_range(f, h) {
                    if self.opened.contains(&(f.path.clone(), span(hunk).0)) {
                        rows.extend((from..to).map(|new| Row::Shown { file: i, new }));
                    } else {
                        rows.push(Row::Gap {
                            file: i,
                            hunk: h,
                            lines: to - from,
                        });
                    }
                }
                rows.extend((0..hunk.lines.len()).map(|line| Row::Line {
                    file: i,
                    hunk: h,
                    line,
                }));
            }
        }
        rows
    }

    /// Filas de un archivo en edición: las del diff, con las líneas nuevas que se unieron a
    /// otra fuera y las escritas en el panel (`Row::Written`) tras su vecina. Un tramo sin
    /// cambios con algo editado dentro se ve abierto (si no, el cursor se perdería en él).
    fn build_edited(&self, f: &File, i: usize, e: &Edit, rows: &mut Vec<Row>) {
        let len = e.buf.lines().len();
        let new_at = |b: usize| b < len && e.disk_of(b).is_none();
        // La fila de la línea `n` del disco, si sigue en el Buffer, y tras ella las escritas.
        let push = |rows: &mut Vec<Row>, n: u32, row: Row| {
            let Some(b) = e.line_of(n) else {
                return;
            };
            // Escritas antes de la primera línea del archivo: no tienen vecina de arriba.
            if b > 0 && new_at(b - 1) && (0..b).all(new_at) {
                rows.extend((0..b).map(|line| Row::Written { file: i, line }));
            }
            rows.push(row);
            let mut k = b + 1;
            while new_at(k) {
                rows.push(Row::Written { file: i, line: k });
                k += 1;
            }
        };
        for (h, hunk) in f.hunks.iter().enumerate() {
            if let Some((from, to)) = gap_range(f, h) {
                let touched = || {
                    (from..to).any(|n| match e.line_of(n) {
                        None => true,
                        Some(b) => e.buf.touched(b) || new_at(b + 1) || (b > 0 && new_at(b - 1)),
                    })
                };
                if self.opened.contains(&(f.path.clone(), span(hunk).0)) || touched() {
                    for new in from..to {
                        push(rows, new, Row::Shown { file: i, new });
                    }
                } else {
                    rows.push(Row::Gap {
                        file: i,
                        hunk: h,
                        lines: to - from,
                    });
                }
            }
            for (k, l) in hunk.lines.iter().enumerate() {
                let row = Row::Line {
                    file: i,
                    hunk: h,
                    line: k,
                };
                match l.new.filter(|_| l.kind != Kind::Removed) {
                    Some(n) => push(rows, n, row),
                    None => rows.push(row),
                }
            }
        }
    }

    /// La edición del archivo `i` de `diff`, si la hay.
    fn edit_of(&self, diff: &Diff, i: usize) -> Option<&Edit> {
        let f = diff.files.get(i)?;
        self.edits.get(&diff.root.join(&f.path))
    }

    /// Línea del `Buffer` que enseña la fila, si el archivo está en edición y es del lado
    /// nuevo (no una quitada ni una cabecera).
    fn buf_line(&self, diff: &Diff, row: Row) -> Option<usize> {
        let e = self.edit_of(diff, row_file(row))?;
        match row {
            Row::Written { line, .. } => Some(line),
            Row::Shown { new, .. } => e.line_of(new),
            Row::Line { file, hunk, line } => {
                let l = &diff.files[file].hunks[hunk].lines[line];
                e.line_of(l.new.filter(|_| l.kind != Kind::Removed)?)
            }
            _ => None,
        }
    }

    /// La fila se puede editar: del lado nuevo, de un archivo que se puede editar.
    fn editable_row(diff: &Diff, row: Row) -> bool {
        let Some(f) = diff.files.get(row_file(row)) else {
            return false;
        };
        editable_file(f)
            && match row {
                Row::Shown { .. } | Row::Written { .. } => true,
                Row::Line { hunk, line, .. } => {
                    let l = &f.hunks[hunk].lines[line];
                    l.kind != Kind::Removed && l.new.is_some()
                }
                _ => false,
            }
    }

    /// La fila lleva la marca de «editada»: escrita en el panel o con su texto cambiado
    /// (respecto del disco al abrir o al guardar).
    #[cfg(test)]
    pub fn marked(&self, diff: &Diff, row: Row) -> bool {
        match row {
            Row::Written { .. } | Row::Line { .. } | Row::Shown { .. } => self
                .buf_line(diff, row)
                .zip(self.edit_of(diff, row_file(row)))
                .is_some_and(|(b, e)| e.buf.touched(b)),
            _ => false,
        }
    }

    /// Texto de una fila de línea: el del `Buffer` si el archivo está en edición; si no, el
    /// del diff (o el del disco en un tramo abierto).
    pub fn row_text(&mut self, diff: &Diff, row: Row) -> Option<String> {
        if let Some(b) = self.buf_line(diff, row) {
            let e = self.edit_of(diff, row_file(row))?;
            return e.buf.lines().get(b).cloned();
        }
        match row {
            Row::Line { file, hunk, line } => {
                Some(diff.files[file].hunks[hunk].lines[line].text.clone())
            }
            Row::Shown { file, new } => Some(self.gap_text(diff, file, new)),
            _ => None,
        }
    }

    /// El archivo `i` tiene cambios sin guardar.
    #[cfg(test)]
    pub fn file_unsaved(&self, diff: &Diff, i: usize) -> bool {
        self.edit_of(diff, i).is_some_and(|e| e.buf.dirty())
    }

    /// El archivo `path` de la carpeta `root` tiene cambios sin guardar (`s` no lo prepara:
    /// prepararía lo del disco, no lo que se ve).
    pub fn unsaved_at(&self, root: &Path, path: &str) -> bool {
        self.edits
            .get(&root.join(path))
            .is_some_and(|e| e.buf.dirty())
    }

    /// Algún archivo con cambios sin guardar (sin ordenar ni copiar rutas: se mira en cada
    /// pasada para «Salir»).
    pub fn has_unsaved(&self) -> bool {
        self.edits.values().any(|e| e.buf.dirty())
    }

    /// Rutas absolutas con cambios sin guardar, de cualquier carpeta.
    pub fn unsaved(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .edits
            .iter()
            .filter(|(_, e)| e.buf.dirty())
            .map(|(p, _)| p.display().to_string())
            .collect();
        v.sort();
        v
    }

    /// `diff::launched()` del guardado más antiguo que aún espera su diff (`Hold`): la ventana
    /// vuelve a pasar el diff por `merge` en cuanto `Watch::seen()` lo pasa, aunque el diff no
    /// haya cambiado (una consulta en marcha al guardar pudo leer ya lo guardado, y la que se
    /// pidió después da lo mismo y no sube la versión).
    /// Solo cuentan las de `root` (las de otra carpeta no se mezclan con su diff) y, de las
    /// que ya no se pudieron soltar (`tried`), las que vuelven a estar sin cambios (se
    /// sueltan aunque el archivo no salga en el diff).
    pub fn held_since(&self, root: &Path) -> Option<u64> {
        self.edits
            .values()
            .filter(|e| e.root == root)
            .filter_map(|e| {
                e.hold
                    .as_ref()
                    .filter(|h| !h.tried || !e.buf.dirty())
                    .map(|h| h.launched)
            })
            .min()
    }

    /// Un archivo volvió a quedar sin cambios desde la última llamada: la ventana pide el
    /// diff en el acto y lo vuelve a mezclar aunque llegue igual (como tras «Descartar»).
    pub fn take_remerge(&mut self) -> bool {
        std::mem::take(&mut self.remerge)
    }

    /// Hay un archivo con el cursor: las teclas van al texto.
    pub fn editing(&self) -> bool {
        self.editing.is_some()
    }

    /// Se dejó de ver la carpeta del archivo con el cursor (la pestaña cambió de carpeta):
    /// deja de editar, sin soltar nada. Si no, lo escrito iría a un archivo que no se ve.
    pub fn check_root(&mut self, diff: &Diff) {
        if let Some(path) = &self.editing
            && self.edits.get(path).is_none_or(|e| e.root != diff.root)
        {
            self.editing = None;
            self.preedit.clear();
            self.goal = None;
        }
    }

    /// `try_edit` sin el porqué.
    #[cfg(test)]
    pub fn start_edit(&mut self, diff: &Diff, col: Option<usize>) -> bool {
        self.try_edit(diff, col).is_ok()
    }

    /// `e` o doble clic: edita la fila elegida, con el cursor en `col` (o al final de la
    /// línea). `Refusal::Cant` si la fila no se puede editar o el archivo no se puede abrir
    /// (no es UTF-8, pasa de `BIG_LINES` líneas…); `Refusal::Stale` si el disco ya no es el
    /// del diff que se ve (las filas caerían en otras líneas): hay que esperar al diff nuevo.
    pub fn try_edit(&mut self, diff: &Diff, col: Option<usize>) -> Result<(), Refusal> {
        self.clear_mark();
        self.goal = None;
        self.check_root(diff);
        let sel = self.sel;
        let Some(&row) = self.rows(diff).get(sel) else {
            return Err(Refusal::Cant);
        };
        if !Self::editable_row(diff, row) {
            return Err(Refusal::Cant);
        }
        let f = &diff.files[row_file(row)];
        let path = diff.root.join(&f.path);
        if self.edit_of(diff, row_file(row)).is_none() {
            let Ok(buf) = Buffer::open(&path) else {
                return Err(Refusal::Cant);
            };
            if buf.lines().len() > diff::BIG_LINES {
                return Err(Refusal::Cant);
            }
            if !matches_disk(f, buf.lines()) {
                return Err(Refusal::Stale);
            }
            self.edits.insert(
                path.clone(),
                Edit {
                    root: diff.root.clone(),
                    buf,
                    file: f.clone(),
                    hold: None,
                },
            );
            // Sus filas salen ahora del Buffer (las mismas: el lado nuevo del diff es el del
            // disco): si aun así la elegida no está en su sitio, se busca por su ancla.
            let anchor = self.anchor_at(diff, sel);
            self.valid = false;
            if self.rows(diff).get(sel) != Some(&row)
                && let Some(a) = anchor
            {
                self.restore(diff, a);
            }
        }
        let sel = self.sel;
        let Some(&row) = self.rows(diff).get(sel) else {
            return Err(Refusal::Cant);
        };
        let Some(b) = self.buf_line(diff, row) else {
            return Err(Refusal::Cant);
        };
        let Some(e) = self.edits.get_mut(&path) else {
            return Err(Refusal::Cant);
        };
        let col = col.unwrap_or_else(|| e.buf.lines()[b].chars().count());
        e.buf.set_cursor(Cursor { line: b, col });
        self.editing = Some(path);
        self.preedit.clear();
        self.follow = true;
        Ok(())
    }

    /// Esc: deja de editar (los cambios siguen sin guardar). Un archivo sin cambios (y sin
    /// un guardado esperando su diff) suelta su copia.
    pub fn stop_edit(&mut self) {
        self.preedit.clear();
        self.goal = None;
        if let Some(path) = self.editing.take()
            && self
                .edits
                .get(&path)
                .is_some_and(|e| !e.buf.dirty() && e.hold.is_none())
        {
            self.edits.remove(&path);
            self.valid = false;
        }
    }

    /// Una tecla de edición sobre el archivo con el cursor. La elegida sigue al cursor.
    pub fn edit(&mut self, diff: &Diff, op: EditOp) {
        self.check_root(diff);
        let Some(path) = self.editing.clone() else {
            return;
        };
        if !self.edits.contains_key(&path) {
            self.editing = None;
            return;
        }
        if matches!(op, EditOp::Up | EditOp::Down) {
            self.vertical(diff, &path, op == EditOp::Down);
            return;
        }
        self.goal = None;
        let Some(e) = self.edits.get_mut(&path) else {
            return;
        };
        let b = &mut e.buf;
        let was = b.dirty();
        match op {
            EditOp::Insert(t) => b.insert(&t),
            EditOp::Newline => {
                let c = b.cursor();
                let text = b.lines().get(c.line).map_or("", String::as_str);
                let indent = leading_indent(text);
                if c.col >= indent.chars().count() {
                    let s = format!("\n{indent}");
                    b.insert(&s);
                } else {
                    b.insert("\n");
                }
            }
            EditOp::Backspace => b.backspace(),
            EditOp::Delete => b.delete(),
            EditOp::Left => b.left(),
            EditOp::Right => b.right(),
            EditOp::Home => b.home(),
            EditOp::End => b.end(),
            EditOp::Undo => {
                b.undo();
            }
            EditOp::Redo => {
                b.redo();
            }
            EditOp::CutLine => {
                b.cut_line();
            }
            EditOp::Up | EditOp::Down => {}
        }
        // Mientras tuvo cambios su diff se quedó como estaba: si el agente lo escribió
        // entretanto, se vería el texto de antes sin «● sin guardar». Se vuelve a mezclar.
        if was && !b.dirty() {
            self.remerge = true;
        }
        self.valid = false;
        self.follow_cursor(diff, &path);
    }

    /// ↑↓: a la fila editable anterior o siguiente del mismo archivo, con la columna en que
    /// empezó la serie de ↑↓ (una línea corta no la pierde).
    fn vertical(&mut self, diff: &Diff, path: &Path, down: bool) {
        let Some(k) = self.cursor_row(diff, path) else {
            return;
        };
        let fi = row_file(self.rows[k]);
        let step = |k: usize| {
            if down {
                k.checked_add(1)
            } else {
                k.checked_sub(1)
            }
        };
        let mut at = step(k);
        while let Some(j) = at.filter(|&j| j < self.rows.len()) {
            let row = self.rows[j];
            if row_file(row) != fi {
                break;
            }
            if let Some(line) = self.buf_line(diff, row) {
                if let Some(e) = self.edits.get_mut(path) {
                    let col = *self.goal.get_or_insert(e.buf.cursor().col);
                    e.buf.set_cursor(Cursor { line, col });
                }
                self.sel = j;
                self.follow = true;
                self.wheel = false;
                return;
            }
            at = step(j);
        }
    }

    /// Fila (en las filas al día) de la línea del cursor del archivo `path`.
    fn cursor_row(&mut self, diff: &Diff, path: &Path) -> Option<usize> {
        let line = self.edits.get(path)?.buf.cursor().line;
        let fi = diff
            .files
            .iter()
            .position(|f| diff.root.join(&f.path) == path)?;
        self.rows(diff);
        (0..self.rows.len()).find(|&k| {
            row_file(self.rows[k]) == fi && self.buf_line(diff, self.rows[k]) == Some(line)
        })
    }

    /// La elegida pasa a la fila del cursor y la vista la sigue.
    fn follow_cursor(&mut self, diff: &Diff, path: &Path) {
        if let Some(k) = self.cursor_row(diff, path) {
            self.sel = k;
            self.follow = true;
            self.wheel = false;
        }
    }

    /// Clic sobre una fila mientras se edita: si es editable y del mismo archivo, el cursor
    /// va ahí (columna `col`). Falso si no (quien llama deja de editar).
    pub fn click_edit(&mut self, diff: &Diff, k: usize, col: usize) -> bool {
        self.check_root(diff);
        let Some(path) = self.editing.clone() else {
            return false;
        };
        let Some(&row) = self.rows(diff).get(k) else {
            return false;
        };
        if diff
            .files
            .get(row_file(row))
            .is_none_or(|f| diff.root.join(&f.path) != path)
        {
            return false;
        }
        let Some(line) = self.buf_line(diff, row) else {
            return false;
        };
        if let Some(e) = self.edits.get_mut(&path) {
            e.buf.set_cursor(Cursor { line, col });
        }
        self.clear_mark();
        self.goal = None;
        self.sel = k;
        self.preedit.clear();
        true
    }

    /// El diff que se verá: `new`, salvo los archivos con cambios sin guardar, que se quedan
    /// como estaban (sus filas siguen saliendo del `Buffer`), y los recién guardados hasta
    /// que llega un diff de una consulta posterior al guardado (`seen`: la consulta que dio
    /// `new`). Los archivos en edición sin cambios toman el diff nuevo y, si el disco cambió,
    /// vuelven a leerse; si ya no salen en el diff o no se pueden leer, dejan de editarse.
    /// Si `new` es de otra carpeta, se deja de editar (`check_root`) y las ediciones de la
    /// otra esperan, sin tocarse.
    pub fn merge(&mut self, new: Arc<Diff>, seen: u64) -> Arc<Diff> {
        self.check_root(&new);
        if self.edits.is_empty() {
            return new;
        }
        let mut out: Option<Diff> = None;
        let mut gone = Vec::new();
        for (key, e) in self.edits.iter_mut() {
            if e.root != new.root {
                continue;
            }
            let path = e.file.path.clone();
            let fresh = new.files.iter().find(|f| f.path == path);
            // Llegó lo guardado: el diff ya es el del disco guardado, como el mapa del Buffer.
            if let Some(h) = e.hold.as_mut()
                && seen > h.launched
            {
                if fresh.is_some() || !e.buf.dirty() {
                    e.hold = None;
                    if let Some(f) = fresh {
                        e.file = f.clone();
                    }
                } else {
                    h.tried = true;
                }
            }
            // Sin cambios, sin guardado pendiente y sin el cursor (Esc durante la espera):
            // ya no hace falta.
            if !e.buf.dirty() && e.hold.is_none() && self.editing.as_ref() != Some(key) {
                gone.push(key.clone());
                continue;
            }
            if e.buf.dirty() || e.hold.is_some() {
                let files = &mut out.get_or_insert_with(|| (*new).clone()).files;
                match files.iter().position(|f| f.path == path) {
                    Some(k) => files[k] = e.file.clone(),
                    None => {
                        let at = files
                            .iter()
                            .position(|f| f.path > path)
                            .unwrap_or(files.len());
                        files.insert(at, e.file.clone());
                    }
                }
                continue;
            }
            match fresh {
                Some(f) if editable_file(f) => {
                    e.file = f.clone();
                    // Se relee si el disco ya no es el leído (tamaño, fecha o inodo), aunque el
                    // texto sea el mismo: el agente pudo cambiar solo los finales de línea o el
                    // salto final, y con la huella vieja el próximo ⌘S diría que cambió fuera
                    // (y «Sobrescribir» desharía ese cambio sin verse).
                    if !e.buf.on_disk() {
                        match Buffer::open(key) {
                            Ok(mut fresh) => {
                                fresh.set_cursor(e.buf.cursor());
                                e.buf = fresh;
                            }
                            Err(_) => gone.push(key.clone()),
                        }
                    }
                }
                _ => gone.push(key.clone()),
            }
        }
        for key in gone {
            self.edits.remove(&key);
            if self.editing.as_ref() == Some(&key) {
                self.editing = None;
                self.preedit.clear();
            }
        }
        out.map(Arc::new).unwrap_or(new)
    }

    /// ⌘S: guarda el archivo con el cursor o, sin edición, el de la fila elegida si tiene
    /// cambios. `Ok(Some(ruta absoluta))` si escribió, `Ok(None)` si no había nada que
    /// guardar; el error lleva la ruta absoluta.
    pub fn save_current(&mut self, diff: &Diff) -> Result<Option<String>, (String, SaveError)> {
        self.check_root(diff);
        let path = match &self.editing {
            Some(p) => p.clone(),
            None => {
                let sel = self.sel;
                let Some(&row) = self.rows(diff).get(sel) else {
                    return Ok(None);
                };
                match self.edit_of(diff, row_file(row)) {
                    Some(_) => diff.root.join(&diff.files[row_file(row)].path),
                    None => return Ok(None),
                }
            }
        };
        let shown = path.display().to_string();
        match self.save_file(&path, false) {
            Ok(true) => Ok(Some(shown)),
            Ok(false) => Ok(None),
            Err(err) => Err((shown, err)),
        }
    }

    /// Guarda el archivo `path` (absoluta) si tiene cambios sin guardar (con `force`, aunque
    /// haya cambiado fuera). `Ok(false)`: nada que guardar.
    pub fn save_file(&mut self, path: &Path, force: bool) -> Result<bool, SaveError> {
        let Some(e) = self.edits.get_mut(path) else {
            return Ok(false);
        };
        if !e.buf.dirty() {
            return Ok(false);
        }
        e.save(force)?;
        self.saved(path);
        Ok(true)
    }

    /// Tras guardar `path`: sin cursor en él, suelta su copia (su diff ya no se congela); las
    /// marcas cambian.
    fn saved(&mut self, path: &Path) {
        if self.editing.as_deref() != Some(path) {
            self.edits.remove(path);
        }
        self.valid = false;
    }

    /// Guarda todos los archivos con cambios sin guardar, de cualquier carpeta (con `force`,
    /// aunque hayan cambiado fuera). Devuelve los que no se pudieron guardar (ruta absoluta)
    /// y por qué.
    pub fn save_all(&mut self, force: bool) -> Vec<(String, SaveError)> {
        let mut errors = Vec::new();
        let mut done = Vec::new();
        for (path, e) in self.edits.iter_mut() {
            if !e.buf.dirty() {
                continue;
            }
            match e.save(force) {
                Ok(()) => done.push(path.clone()),
                Err(err) => errors.push((path.display().to_string(), err)),
            }
        }
        for path in done {
            self.saved(&path);
        }
        errors.sort_by(|a, b| a.0.cmp(&b.0));
        errors
    }

    /// Tira todos los cambios sin guardar, de cualquier carpeta, y deja de editar.
    pub fn discard_all(&mut self) {
        self.edits.clear();
        self.editing = None;
        self.goal = None;
        self.preedit.clear();
        self.valid = false;
    }

    /// Tira los cambios sin guardar del archivo `path` (absoluta): suelta su copia y, si
    /// tenía el cursor, deja de editar. El archivo vuelve a verse como en el disco.
    pub fn discard_file(&mut self, path: &Path) {
        if self.edits.remove(path).is_none() {
            return;
        }
        if self.editing.as_deref() == Some(path) {
            self.editing = None;
            self.goal = None;
            self.preedit.clear();
        }
        self.valid = false;
    }

    pub fn rows(&mut self, diff: &Diff) -> &[Row] {
        if !self.valid {
            self.rows = self.build(diff);
            self.valid = true;
            if self.sel >= self.rows.len() {
                self.sel = self.rows.len().saturating_sub(1);
            }
            if self.mark.is_some_and(|m| m >= self.rows.len()) {
                self.clear_mark();
            }
        }
        &self.rows
    }

    /// (ruta, línea nueva) de la fila elegida; la línea es 0 en cabeceras y filas sin número.
    #[cfg(test)]
    pub fn anchor(&self, diff: &Diff) -> Option<(String, u32)> {
        self.anchor_at(diff, self.sel)
    }

    fn anchor_at(&self, diff: &Diff, k: usize) -> Option<(String, u32)> {
        let row = *self.rows.get(k)?;
        let path = diff.files.get(row_file(row))?.path.clone();
        Some((path, row_new(diff, row).unwrap_or(0)))
    }

    pub fn restore(&mut self, diff: &Diff, anchor: (String, u32)) {
        match self.find(diff, &anchor) {
            Some(k) => self.sel = k,
            None => self.sel = self.sel.min(self.rows.len().saturating_sub(1)),
        }
    }

    /// La pestaña pasa al fondo: suelta las filas y el texto leído de los tramos y guarda
    /// las anclas de la línea elegida y de la vista, tomadas con `diff` (con el que se
    /// construyeron las filas). Plegados, tramos abiertos y desplazamiento se quedan; al
    /// volver, `replace(None, nuevo)` reconstruye y deja la vista donde estaba.
    pub fn park(&mut self, diff: &Diff) {
        let view = view_row(self.sel, self.offset, self.row_h, self.wheel);
        self.rows(diff);
        self.parked = Some((self.anchor_at(diff, self.sel), self.anchor_at(diff, view)));
        self.shed();
    }

    /// Suelta filas y texto leído de los tramos (lo pesado), sin tocar las anclas guardadas.
    pub fn shed(&mut self) {
        self.clear_mark();
        self.drag = None;
        self.close_comment(true);
        self.rows = Vec::new();
        self.texts = HashMap::new();
        self.valid = false;
    }

    /// Sustituye el diff que se ve (`old`, con el que se construyeron las filas) por `new`:
    /// la línea elegida sigue siendo la misma y lo que se estaba viendo no se mueve en
    /// pantalla aunque cambien filas por encima.
    pub fn replace(&mut self, old: Option<&Diff>, new: &Diff) {
        // Solo cambió el índice (un `s`, un `git add` desde la terminal): las filas son las
        // mismas y se quedan elegida, selección y vista tal cual. Anclar movería la fila
        // elegida si es la añadida tras una quitada (las dos se anclan a la misma línea nueva).
        if let Some(o) = old
            && same_lines(o, new)
        {
            self.parked = None;
            self.invalidate();
            self.rows(new);
            self.sel_to_cursor(new);
            return;
        }
        let old_sel = self.sel;
        let view = view_row(old_sel, self.offset, self.row_h, self.wheel);
        // Las anclas se toman con el diff viejo y sus filas al día (un plegado reciente las
        // deja caducas).
        // Sin diff viejo tras `park`, las que se guardaron al pasar al fondo.
        let parked = self.parked.take();
        let restoring = old.is_none() && parked.is_some();
        let (sel_anchor, view_anchor) = match (old, parked) {
            (Some(o), _) => {
                self.rows(o);
                (self.anchor_at(o, old_sel), self.anchor_at(o, view))
            }
            (None, Some(p)) => p,
            (None, None) => (None, None),
        };
        // El otro extremo de la selección, anclado igual (preparar un bloque trae un diff
        // nuevo y la selección sigue ahí para quitarlo con otra `s`).
        let visual = std::mem::take(&mut self.visual);
        // La fila donde empezó un arrastre en curso, anclada igual (si no, saltaría).
        let drag_anchor = match (old, self.drag.take()) {
            (Some(o), Some(k)) => self.anchor_at(o, k),
            _ => None,
        };
        let mark_anchor = match (old, self.mark.take()) {
            (Some(o), Some(m)) => self.anchor_at(o, m),
            _ => None,
        };
        self.invalidate();
        let anchored = sel_anchor.is_some();
        match sel_anchor {
            Some(a) => self.restore(new, a),
            None => self.sel = self.sel.min(self.rows(new).len().saturating_sub(1)),
        }
        if let Some(a) = mark_anchor
            && let Some(m) = self.find(new, &a)
            && self.rows.get(self.sel).map(|&r| row_file(r)) == Some(row_file(self.rows[m]))
        {
            self.mark = Some(m);
            self.visual = visual;
        }
        self.drag = drag_anchor.and_then(|a| self.find(new, &a));
        let new_view = if view == old_sel {
            anchored.then_some(self.sel)
        } else {
            view_anchor.and_then(|a| self.find(new, &a))
        };
        if let Some(k) = new_view.filter(|_| self.row_h > 0.0) {
            self.pending_offset = Some(kept_offset(view, k, self.row_h, self.offset));
        } else if restoring {
            // La lista de la ventana es una para todas las pestañas: sin ancla, al menos el
            // desplazamiento que tenía esta, no el de la que se vio antes.
            self.pending_offset = Some(self.offset);
        }
        self.sel_to_cursor(new);
    }

    /// Editando, la elegida es la fila del cursor (el ancla por número de línea nueva
    /// caería en la quitada que va antes de una añadida).
    fn sel_to_cursor(&mut self, diff: &Diff) {
        if let Some(path) = self.editing.clone()
            && let Some(k) = self.cursor_row(diff, &path)
        {
            self.sel = k;
            self.clear_mark();
        }
    }

    /// Fila de `diff` que corresponde a un ancla (ruta, línea nueva): la exacta, la primera
    /// posterior del mismo archivo o su cabecera. None si el archivo ya no está.
    fn find(&mut self, diff: &Diff, anchor: &(String, u32)) -> Option<usize> {
        let (path, new) = anchor;
        let new = *new;
        self.rows(diff);
        let fi = diff.files.iter().position(|f| f.path == *path)?;
        let mut best = None;
        for (k, &row) in self.rows.iter().enumerate() {
            if row_file(row) != fi {
                continue;
            }
            if matches!(row, Row::File(_)) {
                best.get_or_insert(k);
                if new == 0 {
                    break;
                }
                continue;
            }
            match row_new(diff, row) {
                Some(n) if n == new => {
                    best = Some(k);
                    break;
                }
                // la primera fila posterior sirve si la exacta ya no existe
                Some(n) if n > new && best.is_none_or(|b| matches!(self.rows[b], Row::File(_))) => {
                    best = Some(k);
                }
                _ => {}
            }
        }
        best
    }

    pub fn next_change(&mut self, diff: &Diff, forward: bool) {
        self.clear_mark();
        self.rows(diff);
        let is_change = |row: Row| match row {
            Row::Line { file, hunk, line } => {
                diff.files[file].hunks[hunk].lines[line].kind != Kind::Context
            }
            _ => false,
        };
        let starts: Vec<usize> = (0..self.rows.len())
            .filter(|&k| is_change(self.rows[k]) && (k == 0 || !is_change(self.rows[k - 1])))
            .collect();
        let target = if forward {
            starts.into_iter().find(|&k| k > self.sel)
        } else {
            starts.into_iter().rev().find(|&k| k < self.sel)
        };
        if let Some(k) = target {
            self.sel = k;
        }
    }

    pub fn next_file(&mut self, diff: &Diff, forward: bool) {
        self.clear_mark();
        self.rows(diff);
        let heads = |k: &usize| matches!(self.rows[*k], Row::File(_));
        let target = if forward {
            (self.sel + 1..self.rows.len()).find(heads)
        } else {
            (0..self.sel).rev().find(heads)
        };
        if let Some(k) = target {
            self.sel = k;
        }
    }

    pub fn step(&mut self, diff: &Diff, delta: isize) {
        self.clear_mark();
        let len = self.rows(diff).len();
        let last = len.saturating_sub(1) as isize;
        self.sel = (self.sel as isize + delta).clamp(0, last) as usize;
    }

    /// Elige la fila `k` sola (clic, guion): deshace la selección de varias líneas.
    pub fn pick(&mut self, diff: &Diff, k: usize) {
        self.clear_mark();
        self.sel = k.min(self.rows(diff).len().saturating_sub(1));
    }

    /// ⇧↑ ⇧↓: amplía la selección desde la fila elegida sin salir de su archivo (ni subir a
    /// su cabecera, salvo que se empezara en ella).
    pub fn extend(&mut self, diff: &Diff, delta: isize) {
        let len = self.rows(diff).len();
        if len == 0 {
            return;
        }
        let mark = self.mark.unwrap_or(self.sel).min(len - 1);
        let fi = row_file(self.rows[mark]);
        let mut lo = mark;
        while lo > 0 && row_file(self.rows[lo - 1]) == fi {
            lo -= 1;
        }
        // `lo` es la cabecera del archivo
        if lo != mark {
            lo += 1;
        }
        let mut hi = mark;
        while hi + 1 < len && row_file(self.rows[hi + 1]) == fi {
            hi += 1;
        }
        self.mark = Some(mark);
        self.sel = (self.sel as isize + delta).clamp(lo as isize, hi as isize) as usize;
    }

    /// `c`: abre el campo de comentario bajo la selección (la ventana ya miró que hay agente).
    /// Con lo que quedó de la última vez, si se cerró sin enviar ni Esc.
    pub fn open_comment(&mut self) {
        self.comment = Some(std::mem::take(&mut self.draft));
        self.comment_focus = true;
        self.follow = true;
    }

    /// Cierra el campo. `keep`: lo escrito queda de borrador para el próximo `c`; si no
    /// (Esc, enviado), se tira.
    pub fn close_comment(&mut self, keep: bool) {
        if let Some(text) = self.comment.take() {
            self.draft = if keep { text } else { String::new() };
        }
    }

    /// Lo escrito vuelve a ser el borrador (se envió, pero no se pudo pegar).
    pub fn set_draft(&mut self, text: String) {
        self.draft = text;
    }

    fn clear_mark(&mut self) {
        self.mark = None;
        self.visual = false;
    }

    /// Hay una selección de varias filas en marcha (con `V`, ⇧↑↓ o arrastrando).
    pub fn has_selection(&self) -> bool {
        self.mark.is_some_and(|m| m != self.sel)
    }

    /// `V`: empieza una selección de líneas enteras en la fila elegida.
    pub fn visual(&mut self) {
        self.mark = Some(self.sel);
        self.visual = true;
    }

    /// `j`/`k`: como ↓/↑, o amplían la selección si hay una.
    pub fn jk(&mut self, diff: &Diff, delta: isize) {
        if self.mark.is_some() {
            self.extend(diff, delta);
        } else {
            self.step(diff, delta);
        }
    }

    /// ↑↓: mueven la fila elegida (y deshacen la selección), salvo con una empezada con `V`,
    /// que amplían.
    pub fn arrows(&mut self, diff: &Diff, delta: isize) {
        if self.visual && self.mark.is_some() {
            self.extend(diff, delta);
        } else {
            self.step(diff, delta);
        }
    }

    /// ⇧clic en la fila `k` fuera de la edición: amplía la selección desde la elegida. Devuelve
    /// si lo hizo (editando, el clic es del cursor).
    pub fn shift_click(&mut self, diff: &Diff, k: usize) -> bool {
        if self.editing() {
            return false;
        }
        self.extend_to(diff, k);
        true
    }

    /// ⇧clic en la fila `k`: amplía la selección desde la fila elegida hasta ella.
    pub fn extend_to(&mut self, diff: &Diff, k: usize) {
        self.extend(diff, k as isize - self.sel as isize);
    }

    /// Arrastrar el puntero desde la fila `from` hasta la `to`: elige las filas entre medias
    /// (sin salir del archivo de `from`).
    pub fn drag_select(&mut self, diff: &Diff, from: usize, to: usize) {
        self.pick(diff, from);
        if to != self.sel {
            self.extend_to(diff, to);
        }
    }

    /// Esc: primero quita la selección; sin ella, devuelve el teclado a la terminal (y,
    /// ampliado, vuelve a su hueco).
    pub fn escape(&mut self) {
        // Una de una sola fila no se ve: no se gasta el Esc en ella.
        let shown = self.has_selection();
        self.clear_mark();
        if !shown {
            self.focus = false;
            self.full = false;
        }
    }

    /// ⌘E: el teclado pasa del panel a la terminal o al revés; al dejarlo, ampliado vuelve a
    /// su hueco, como con Esc.
    pub fn toggle_focus(&mut self) {
        self.focus = !self.focus;
        if !self.focus {
            self.full = false;
        }
    }

    /// `y` o ⌘C: el código de las filas elegidas (sin marcas ni números; las cabeceras y los
    /// tramos plegados no aportan nada), unido con `\n`, y cuántas líneas son. Deshace la
    /// selección. Sin líneas que copiar, `None`.
    pub fn yank(&mut self, diff: &Diff) -> Option<(String, usize)> {
        let (a, b) = self.selection();
        let picked: Vec<Row> = self.rows(diff).get(a..=b)?.to_vec();
        let lines: Vec<String> = picked
            .into_iter()
            .filter_map(|r| self.full_text(diff, r))
            .collect();
        // Como en vim: la elegida pasa a ser la primera de la selección.
        if self.mark.is_some() {
            self.clear_mark();
            self.sel = a;
        }
        (!lines.is_empty()).then(|| (lines.join("\n"), lines.len()))
    }

    /// Como `row_text`, pero entera: una línea de más de `MAX_LINE_CHARS` se ve cortada con
    /// «…» (`diff::cut`); se toma del disco (lado nuevo) o de HEAD (una quitada), si empieza
    /// por lo que se ve. Si no se puede leer, lo que se ve.
    fn full_text(&mut self, diff: &Diff, row: Row) -> Option<String> {
        let text = self.row_text(diff, row)?;
        let Row::Line { file, hunk, line } = row else {
            return Some(text);
        };
        let Some(seen) = text
            .strip_suffix('\u{2026}')
            .filter(|s| s.chars().count() == diff::MAX_LINE_CHARS)
        else {
            return Some(text);
        };
        let l = &diff.files[file].hunks[hunk].lines[line];
        let whole = match (l.new, l.old) {
            (Some(n), _) if self.buf_line(diff, row).is_none() => {
                Some(self.gap_text(diff, file, n))
            }
            (None, Some(o)) => diff::head_line(&diff.root, &diff.files[file], o),
            _ => None,
        };
        Some(whole.filter(|w| w.starts_with(seen)).unwrap_or(text))
    }

    /// Texto de la línea del cursor de edición, para ⌘C/⌘X sin nada elegido.
    fn caret_line(&self) -> Option<String> {
        let e = self.edits.get(self.editing.as_ref()?)?;
        e.buf.lines().get(e.buf.cursor().line).cloned()
    }

    /// Filas elegidas, de menor a mayor (una sola: las dos iguales).
    pub fn selection(&self) -> (usize, usize) {
        let m = self.mark.unwrap_or(self.sel);
        (m.min(self.sel), m.max(self.sel))
    }

    /// Lo que haría `s` ahora: los bloques que toca la selección, o el archivo entero si
    /// incluye su cabecera (o una fila sin líneas: binario, sin leer, diff grande). En un
    /// tramo sin cambios, nada. En un archivo en conflicto, el archivo desde cualquier fila
    /// (la ventana no toca git: avisa en el pie).
    pub fn stage_op(&mut self, diff: &Diff) -> Option<diff::StageOp> {
        let (a, b) = self.selection();
        let picked = self.rows(diff).get(a..=b)?;
        let f = diff.files.get(row_file(*picked.first()?))?;
        // En conflicto, cualquier fila: la ventana no toca git y lo dice en el pie.
        let whole = f.conflict
            || picked.iter().any(|r| {
                matches!(
                    r,
                    Row::File(_) | Row::Binary(_) | Row::Unread(_) | Row::Big(_)
                )
            });
        let mut hunks: Vec<usize> = picked
            .iter()
            .filter_map(|r| match r {
                Row::Line { hunk, .. } => Some(*hunk),
                _ => None,
            })
            .collect();
        hunks.dedup();
        if whole {
            hunks.clear();
        } else if hunks.is_empty() {
            return None;
        }
        Some(diff::StageOp {
            path: f.path.clone(),
            hunks,
        })
    }

    /// Enter/clic sobre la fila elegida: pliega el archivo, abre o cierra un tramo,
    /// muestra un diff grande.
    pub fn toggle(&mut self, diff: &Diff) {
        self.clear_mark();
        let sel = self.sel;
        let Some(&row) = self.rows(diff).get(sel) else {
            return;
        };
        let f = &diff.files[row_file(row)];
        match row {
            Row::File(_) => {
                if !self.folded.remove(&f.path) {
                    self.folded.insert(f.path.clone());
                }
            }
            // Un archivo de más de `MAX_FILE` no se lee en el hilo de la interfaz.
            Row::Gap { .. } if f.heavy => return,
            Row::Gap { hunk, .. } => {
                self.opened.insert((f.path.clone(), span(&f.hunks[hunk]).0));
            }
            Row::Shown { new, .. } => {
                let key = (0..f.hunks.len())
                    .find(|&h| gap_range(f, h).is_some_and(|(a, b)| (a..b).contains(&new)))
                    .map(|h| (f.path.clone(), span(&f.hunks[h]).0));
                if let Some(k) = key {
                    self.opened.remove(&k);
                }
                // la selección vuelve a la fila del tramo (la primera de las mostradas)
                if let Some((from, _)) = (0..f.hunks.len())
                    .find_map(|h| gap_range(f, h).filter(|(a, b)| (*a..*b).contains(&new)))
                {
                    self.sel -= (new - from) as usize;
                }
            }
            Row::Big(_) => {
                self.shown_big.insert(f.path.clone());
            }
            Row::Binary(_) | Row::Unread(_) | Row::Line { .. } | Row::Written { .. } => return,
        }
        self.valid = false;
    }

    /// Texto de la línea `new` (1 = primera) del archivo en el disco; el archivo se lee una vez,
    /// y no si pasa de `MAX_FILE` (pudo crecer después de `load`): se queda en blanco.
    pub fn gap_text(&mut self, diff: &Diff, file: usize, new: u32) -> String {
        let path = &diff.files[file].path;
        let lines = self.texts.entry(path.clone()).or_insert_with(|| {
            // Sin seguir enlaces ni abrir un FIFO o un dispositivo: colgarían la interfaz.
            let max = crate::diff::MAX_FILE as usize;
            match crate::diff::read_regular(&diff.root.join(path), max).flatten() {
                Some(b) if b.len() <= max => String::from_utf8_lossy(&b)
                    .lines()
                    .map(str::to_string)
                    .collect(),
                _ => Vec::new(),
            }
        });
        (new as usize)
            .checked_sub(1)
            .and_then(|i| lines.get(i))
            .cloned()
            .unwrap_or_default()
    }
}

/// Lo que pide el panel a la ventana tras dibujarse.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    None,
    Close,
    ToggleFull,
    /// `s`: preparar o quitar del índice (lo corre la ventana en un hilo).
    Stage(diff::StageOp),
    /// `c`: la ventana abre el campo de comentario (`State::open_comment`) si la pestaña
    /// tiene agente, o avisa en el pie si no.
    OpenComment,
    /// Enter en el campo de comentario: lo escrito, que la ventana pega en la pestaña
    /// (`comment_text` con la selección, que sigue en `State`).
    Comment(String),
    /// `e` o doble clic en algo que no se puede editar: la ventana lo dice en el pie.
    CantEdit,
    /// `e` o doble clic en un archivo que cambió en el disco desde el diff que se ve: la
    /// ventana lo dice en el pie y pide el diff en el acto.
    StaleEdit,
    /// ⌘S: la ventana guarda (`State::save_current`) y pide el diff en el acto.
    Save,
    /// Al guardar, el archivo (esta ruta) había cambiado en el disco: no se escribió.
    SaveConflict(String),
    /// `y` o ⌘C copiaron estas líneas: la ventana lo dice en el pie.
    Copied(usize),
    /// ⌘V editando con algo que no es texto en el portapapeles (una imagen): el pie lo dice.
    NoText,
}

/// La acción de un `try_edit`: nada si empezó a editar, o el aviso que toca.
fn refused(r: Result<(), Refusal>) -> Action {
    match r {
        Ok(()) => Action::None,
        Err(Refusal::Cant) => Action::CantEdit,
        Err(Refusal::Stale) => Action::StaleEdit,
    }
}

/// Pregunta antes de perder o pisar cambios sin guardar (la ventana la enseña como un
/// `Overlay::Ask`).
#[derive(Clone, Debug, PartialEq)]
pub enum Question {
    /// Cerrar el panel, la pestaña o la ventana, o salir: «Hay cambios sin guardar en N
    /// archivos.» (N entre todas las pestañas que se cierran).
    Unsaved(usize),
    /// Al guardar, el archivo (ruta absoluta) había cambiado en el disco: «El archivo cambió
    /// fuera…».
    Changed(String),
}

/// Una respuesta a una `Question`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Answer {
    Save,
    Discard,
    Cancel,
    Overwrite,
}

impl Question {
    /// Los botones, en el orden en que se ven (el marcado al abrir es `initial`).
    pub fn answers(&self) -> [Answer; 3] {
        match self {
            Question::Unsaved(_) => [Answer::Save, Answer::Discard, Answer::Cancel],
            Question::Changed(_) => [Answer::Overwrite, Answer::Discard, Answer::Cancel],
        }
    }

    /// Índice en `answers` del botón marcado al abrir: nunca uno que pierda algo con un Enter
    /// suelto. «Guardar» al cerrar; «Cancelar» si el archivo cambió fuera (un Enter pensado
    /// para partir una línea no debe pisar lo que escribió el agente).
    pub fn initial(&self) -> usize {
        match self {
            Question::Unsaved(_) => 0,
            Question::Changed(_) => 2,
        }
    }
}

/// Qué sigue tras una respuesta.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// Ya no queda nada sin guardar que se pierda: se cierra (o se sale) como se pidió.
    Go,
    /// Cancelar: no se cierra nada; lo que siga sin guardar se queda.
    Stop,
    /// Otra pregunta (un archivo cambió fuera al guardar).
    Ask(Question),
    /// No se pudo escribir un archivo (permisos, disco): no se cierra; el error, para el pie
    /// del panel de esa pestaña.
    Failed(u64, String),
}

/// Rutas absolutas con cambios sin guardar en las pestañas `ids`, por orden.
fn unsaved_in(tabs: &HashMap<u64, State>, ids: &[u64]) -> Vec<(u64, String)> {
    ids.iter()
        .filter_map(|id| Some((*id, tabs.get(id)?)))
        .flat_map(|(id, st)| st.unsaved().into_iter().map(move |p| (id, p)))
        .collect()
}

/// La pestaña `id`, cuyo shell terminó, se queda abierta: su panel tiene cambios sin guardar
/// (cerrarla pregunta, y en cuanto no quede nada sin guardar se cierra sola).
/// ⌘E en la pestaña `id`: sin panel, lo abre con el teclado; con él, el teclado pasa de la
/// terminal al panel o al revés (`State::toggle_focus`). Al dárselo al panel le da también el
/// foco de egui, que tenía la terminal: sin quitárselo, el panel no toma las teclas
/// (`diff_free`); al volver, la terminal lo pide sola (`view::show_grid`). Devuelve si el
/// panel se queda con el teclado.
pub fn hand_off(tabs: &mut HashMap<u64, State>, id: u64, ctx: &egui::Context) -> bool {
    let panel = match tabs.get_mut(&id) {
        Some(st) => {
            st.toggle_focus();
            st.focus
        }
        None => {
            tabs.entry(id).or_default().focus = true;
            true
        }
    };
    ctx.memory_mut(|m| {
        if panel {
            m.request_focus(keys_id());
        } else {
            m.surrender_focus(keys_id());
        }
    });
    ctx.request_repaint();
    panel
}

pub fn keeps_tab(tabs: &HashMap<u64, State>, id: u64) -> bool {
    tabs.get(&id).is_some_and(State::has_unsaved)
}

/// Antes de cerrar el panel, una pestaña o una ventana, o de salir, con las pestañas `ids`:
/// la pregunta que toca, o `None` si no hay nada sin guardar.
pub fn ask_close(tabs: &HashMap<u64, State>, ids: &[u64]) -> Option<Question> {
    let n = unsaved_in(tabs, ids).len();
    (n > 0).then_some(Question::Unsaved(n))
}

/// Aplica la respuesta `a` a la pregunta `q` sobre las pestañas `ids`. «Guardar» escribe
/// todo lo que no cambió fuera y pregunta por el primero que sí; «Sobrescribir» o «Descartar»
/// atienden ese archivo y, con `rest` (cerrar o salir, no ⌘S), siguen con el siguiente que
/// quede sin guardar. Una respuesta que no es de la pregunta la deja como estaba.
pub fn answer(
    tabs: &mut HashMap<u64, State>,
    ids: &[u64],
    q: &Question,
    a: Answer,
    rest: bool,
) -> Outcome {
    let next = |tabs: &HashMap<u64, State>| match unsaved_in(tabs, ids).into_iter().next() {
        Some((_, path)) if rest => Outcome::Ask(Question::Changed(path)),
        _ => Outcome::Go,
    };
    match (q, a) {
        (_, Answer::Cancel) => Outcome::Stop,
        (Question::Unsaved(_), Answer::Discard) => {
            for id in ids {
                if let Some(st) = tabs.get_mut(id) {
                    st.discard_all();
                }
            }
            Outcome::Go
        }
        (Question::Unsaved(_), Answer::Save) => {
            let mut changed = None;
            for id in ids {
                let Some(st) = tabs.get_mut(id) else {
                    continue;
                };
                for (path, err) in st.save_all(false) {
                    match err {
                        SaveError::Io(e) => return Outcome::Failed(*id, e),
                        SaveError::Changed => {
                            changed.get_or_insert(path);
                        }
                    }
                }
            }
            match changed {
                Some(path) => Outcome::Ask(Question::Changed(path)),
                None => Outcome::Go,
            }
        }
        (Question::Changed(path), Answer::Overwrite | Answer::Discard) => {
            let file = Path::new(path);
            // La pestaña donde el archivo tiene cambios sin guardar: otra puede tener una copia
            // limpia (la de su propio guardado, que espera su diff) y en ella no se escribiría
            // nada, con lo que la misma pregunta volvería sin fin.
            let owner = ids.iter().copied().find(|id| {
                tabs.get(id)
                    .and_then(|st| st.edits.get(file))
                    .is_some_and(|e| e.buf.dirty())
            });
            if let Some(id) = owner
                && let Some(st) = tabs.get_mut(&id)
            {
                if a == Answer::Discard {
                    st.discard_file(file);
                } else if let Err(SaveError::Io(e)) = st.save_file(file, true) {
                    return Outcome::Failed(id, e);
                }
            }
            next(tabs)
        }
        _ => Outcome::Ask(q.clone()),
    }
}

/// El campo de texto del comentario.
pub fn comment_id() -> egui::Id {
    egui::Id::unique("diff-panel-comment")
}

/// El foco de egui que toma el panel mientras tiene el teclado.
pub fn keys_id() -> egui::Id {
    egui::Id::unique("diff-panel-keys")
}

const HEAD_H: f32 = 40.0;
const FOOT_H: f32 = 26.0;

/// Una línea de texto recortada con «…» al final si no cabe en `max_w`.
fn clipped(
    ui: &egui::Ui,
    text: String,
    font: &FontId,
    color: Color32,
    max_w: f32,
) -> Arc<egui::Galley> {
    let mut job =
        egui::text::LayoutJob::single_section(text, egui::TextFormat::simple(font.clone(), color));
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_w.max(1.0));
    ui.ctx().fonts_mut(|f| f.layout_job(job))
}

/// Una línea de código como un solo `LayoutJob`: los tramos resaltados (`spans`, bytes de la
/// línea entera) con `pal.ansi[clase]` y el resto con `pal.fg`; los tabuladores, a cuatro
/// espacios. Los tramos se recortan a lo que queda de una línea cortada a `MAX_LINE_CHARS`
/// (el «…» sale sin color) y se saltan los que no caen en límites de carácter: el texto de un
/// tramo abierto se lee después que el resaltado y el archivo pudo cambiar entretanto.
fn colored(text: &str, spans: &[Span], font: &FontId, pal: &Palette) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let limit = text
        .char_indices()
        .nth(diff::MAX_LINE_CHARS)
        .map_or(text.len(), |(i, _)| i);
    let mut push = |from: usize, to: usize, color: Color32| {
        if from < to {
            let piece = &text[from..to];
            let format = egui::TextFormat::simple(font.clone(), color);
            if piece.contains('\t') {
                job.append(&piece.replace('\t', "    "), 0.0, format);
            } else {
                job.append(piece, 0.0, format);
            }
        }
    };
    let mut at = 0;
    for s in spans {
        let (start, end) = ((s.start as usize).min(limit), (s.end as usize).min(limit));
        if start < at
            || start >= end
            || !text.is_char_boundary(start)
            || !text.is_char_boundary(end)
        {
            continue;
        }
        push(at, start, pal.fg);
        push(start, end, pal.ansi[s.class.ansi() as usize]);
        at = end;
    }
    push(at, text.len(), pal.fg);
    job
}

/// Teclas del panel con el foco: las consume para que no lleguen a la terminal.
fn keys(ui: &egui::Ui, state: &mut State, diff: Option<&Diff>) -> Action {
    let none = Modifiers::NONE;
    let cmd = Modifiers::COMMAND;
    let shift = Modifiers::SHIFT;
    let k = ui.input_mut(|i| {
        // Primero con ⌘ y con ⇧: el patrón sin modificadores no mira ⇧ y se las llevaría.
        let file_up = i.consume_key(cmd, Key::ArrowUp);
        let file_down = i.consume_key(cmd, Key::ArrowDown);
        let ext_up = i.count_and_consume_key(shift, Key::ArrowUp);
        let ext_down = i.count_and_consume_key(shift, Key::ArrowDown);
        let visual = i.consume_key(shift, Key::V);
        // ⌘C llega ya como `Event::Copy` (`clip::translate`): es del panel, no de la terminal.
        let before = i.events.len();
        i.events.retain(|e| !matches!(e, egui::Event::Copy));
        let copy = i.events.len() != before;
        PanelKeys {
            file_up,
            file_down,
            ext_up,
            ext_down,
            visual,
            copy,
            up: i.count_and_consume_key(none, Key::ArrowUp),
            down: i.count_and_consume_key(none, Key::ArrowDown),
            j: i.count_and_consume_key(none, Key::J),
            k: i.count_and_consume_key(none, Key::K),
            next: i.count_and_consume_key(none, Key::N),
            prev: i.count_and_consume_key(none, Key::P),
            enter: i.consume_key(none, Key::Enter),
            esc: i.consume_key(none, Key::Escape),
            stage: i.consume_key(none, Key::S),
            comment: i.consume_key(none, Key::C),
            edit: i.consume_key(none, Key::E),
            yank: i.consume_key(none, Key::Y),
        }
    });
    if k.esc {
        // Quita la selección o, sin ella, devuelve el teclado a la terminal (ampliado,
        // además la vuelve a enseñar).
        state.escape();
    }
    let Some(d) = diff else {
        return Action::None;
    };
    let before = state.sel;
    if k.file_up {
        state.next_file(d, false);
    }
    if k.file_down {
        state.next_file(d, true);
    }
    if k.visual {
        // `V` otra vez la deja, como en vim.
        if state.visual && state.has_selection() {
            state.clear_mark();
        } else {
            state.visual();
        }
    }
    if k.up + k.down > 0 {
        state.arrows(d, k.down as isize - k.up as isize);
    }
    if k.j + k.k > 0 {
        state.jk(d, k.j as isize - k.k as isize);
    }
    if k.ext_up + k.ext_down > 0 {
        state.extend(d, k.ext_down as isize - k.ext_up as isize);
    }
    for _ in 0..k.next {
        state.next_change(d, true);
    }
    for _ in 0..k.prev {
        state.next_change(d, false);
    }
    if k.enter {
        state.toggle(d);
    }
    if state.sel != before || k.enter {
        state.follow = true;
        state.wheel = false;
    }
    if k.yank || k.copy {
        return match state.yank(d) {
            Some((text, n)) => {
                crate::clip::copy(ui.ctx(), text);
                Action::Copied(n)
            }
            None => Action::None,
        };
    }
    if k.comment && !state.rows(d).is_empty() {
        return Action::OpenComment;
    }
    if k.edit && !state.rows(d).is_empty() {
        return refused(state.try_edit(d, None));
    }
    // ⌘S sin edición: guarda el archivo de la fila elegida si tiene cambios.
    if ui.input_mut(|i| i.consume_key(cmd, Key::S)) {
        return Action::Save;
    }
    match state.stage_op(d).filter(|_| k.stage) {
        Some(op) => Action::Stage(op),
        None => Action::None,
    }
}

/// Lo que se pulsó para el panel en esta pasada (`keys`).
struct PanelKeys {
    file_up: bool,
    file_down: bool,
    ext_up: usize,
    ext_down: usize,
    visual: bool,
    copy: bool,
    up: usize,
    down: usize,
    j: usize,
    k: usize,
    next: usize,
    prev: usize,
    enter: bool,
    esc: bool,
    stage: bool,
    comment: bool,
    edit: bool,
    yank: bool,
}

/// Teclas mientras se edita: van al texto. Como en la terminal, el método de entrada manda
/// `Preedit` (se enseña en el cursor, subrayado) y luego `Commit` (se escribe); lo que se
/// compone deja de enseñarse en cuanto llega texto de verdad o se pulsa otra tecla después.
fn edit_keys(ui: &egui::Ui, state: &mut State, d: &Diff) -> Action {
    let frame = ui.ctx().cumulative_frame_nr();
    let events = ui.input(|i| i.events.clone());
    let committed = events.iter().any(|e| {
        matches!(
            e,
            egui::Event::Text(_)
                | egui::Event::Paste(_)
                | egui::Event::Ime(egui::ImeEvent::Commit(_))
        )
    });
    let later_key = frame > state.preedit_frame
        && events
            .iter()
            .any(|e| matches!(e, egui::Event::Key { pressed: true, .. }));
    let focused = ui.input(|i| i.viewport().focused.unwrap_or(true));
    if committed || later_key || !focused {
        state.preedit.clear();
    }
    let mut action = Action::None;
    let mut used = vec![false; events.len()];
    for (k, ev) in events.iter().enumerate() {
        if !state.editing() {
            break;
        }
        let op = match ev {
            egui::Event::Text(t) | egui::Event::Paste(t) => Some(EditOp::Insert(t.clone())),
            // ⌘C/⌘X sin nada elegido (el panel no elige caracteres): la línea del cursor
            // entera, con su salto, como en muchos editores.
            egui::Event::Copy | egui::Event::Cut => {
                used[k] = true;
                let line = state.caret_line();
                let cut = matches!(ev, egui::Event::Cut);
                line.and_then(|l| {
                    crate::clip::copy(ui.ctx(), format!("{l}\n"));
                    action = Action::Copied(1);
                    cut.then_some(EditOp::CutLine)
                })
            }
            // Una imagen no se escribe en un archivo de texto; tampoco va a la terminal.
            egui::Event::PasteImage(_) => {
                used[k] = true;
                action = Action::NoText;
                None
            }
            egui::Event::Ime(egui::ImeEvent::Commit(t)) => {
                state.preedit.clear();
                Some(EditOp::Insert(t.clone()))
            }
            egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => {
                state.preedit = text.clone();
                state.preedit_frame = frame;
                used[k] = true;
                None
            }
            egui::Event::Key {
                key,
                pressed: true,
                modifiers: m,
                ..
            } => {
                let cmd = m.command;
                match key {
                    Key::Escape => {
                        state.stop_edit();
                        used[k] = true;
                        None
                    }
                    Key::Enter => Some(EditOp::Newline),
                    Key::Tab if !cmd => Some(EditOp::Insert("\t".into())),
                    Key::Backspace => Some(EditOp::Backspace),
                    Key::Delete => Some(EditOp::Delete),
                    Key::ArrowLeft if cmd => Some(EditOp::Home),
                    Key::ArrowRight if cmd => Some(EditOp::End),
                    Key::ArrowLeft => Some(EditOp::Left),
                    Key::ArrowRight => Some(EditOp::Right),
                    Key::ArrowUp => Some(EditOp::Up),
                    Key::ArrowDown => Some(EditOp::Down),
                    Key::Home => Some(EditOp::Home),
                    Key::End => Some(EditOp::End),
                    Key::Z if cmd && m.shift => Some(EditOp::Redo),
                    Key::Z if cmd => Some(EditOp::Undo),
                    Key::S if cmd => {
                        action = Action::Save;
                        used[k] = true;
                        None
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(op) = op {
            used[k] = true;
            state.edit(d, op);
        }
    }
    // Lo usado no le llega a nadie más (ni las sueltas de las teclas que se usaron).
    if used.iter().any(|u| *u) {
        let mut k = 0;
        ui.ctx().input_mut(|i| {
            i.events.retain(|_| {
                let keep = !used.get(k).copied().unwrap_or(false);
                k += 1;
                keep
            })
        });
    }
    action
}

/// El panel de revisión: cabecera, lista de filas y pie con las teclas (o `notice`).
#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut egui::Ui,
    pal: &Palette,
    state: &mut State,
    loaded: &Loaded,
    branch: Option<&str>,
    font: &FontId,
    free: bool,
    notice: Option<&str>,
) -> Action {
    let t = &i18n::t().chrome;
    let full = ui.max_rect();
    // El panel mide lo que ocupa su contenido: sin esto, un cuadro sin filas («Calculando…»)
    // lo dejaría en su mínimo y ese ancho se guardaría.
    ui.expand_to_include_rect(full);
    // Un clic en el panel le da el teclado; no uno en un menú o una ventana que flota encima
    // (su capa es otra).
    let layer = ui.layer_id();
    if ui.input(|i| i.pointer.primary_pressed())
        && ui.rect_contains_pointer(full)
        && ui
            .input(|i| i.pointer.interact_pos())
            .and_then(|p| ui.ctx().layer_id_at(p))
            .is_none_or(|l| l == layer)
    {
        state.focus = true;
    }
    let diff = match loaded {
        Loaded::Ready(d) => Some(d.as_ref()),
        _ => None,
    };
    // El teclado es del panel si tiene el foco y nadie más lo tiene (`free`: ni un campo de
    // texto, como el buscador de agentes, ni un cuadro, como la paleta). Si no, sus teclas
    // también llegarían aquí: Enter elegiría el agente y además plegaría una fila.
    // Con el campo de comentario abierto, el teclado es suyo (su Esc lo cierra, no devuelve el
    // teclado a la terminal): en el cuadro del Esc, egui ya le quitó el foco y `free` es cierto.
    let active = state.focus && free && state.comment.is_none();
    // Con el teclado, el panel se queda el foco de egui con el filtro de la terminal
    // (`view::show`): sin él, Tab movería el foco a un botón y el panel dejaría de recibir
    // teclas (`free` exige que nadie lo tenga, salvo él).
    let keys_id = keys_id();
    // Enfocable (sin clic ni arrastre, así no tapa las filas): uno solo de paso no cuenta como
    // usado y egui le quitaría el foco en cuadros alternos.
    ui.interact(full, keys_id, Sense::FOCUSABLE);
    ui.memory_mut(|m| {
        if active {
            m.request_focus(keys_id);
            m.set_focus_lock_filter(
                keys_id,
                egui::EventFilter {
                    tab: true,
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    escape: true,
                },
            );
        } else {
            m.surrender_focus(keys_id);
        }
    });
    state.caret = None;
    if let Some(d) = diff {
        state.check_root(d);
    }
    let key_action = match diff {
        Some(d) if active && state.editing() => edit_keys(ui, state, d),
        _ if active => keys(ui, state, diff),
        _ => Action::None,
    };
    let head = Rect::from_min_size(full.min, Vec2::new(full.width(), HEAD_H));
    let foot = Rect::from_min_max(Pos2::new(full.left(), full.bottom() - FOOT_H), full.max);
    let body = Rect::from_min_max(head.left_bottom(), foot.right_top());
    let action = match header(ui, pal, head, diff, branch) {
        Action::None => key_action,
        a => a,
    };

    // Pie con las teclas o, mientras dure, un aviso (un `s` que falló).
    let p = ui.painter();
    p.line_segment(
        [foot.left_top(), foot.right_top()],
        Stroke::new(1.0, pal.border),
    );
    let (foot_text, foot_color) = match notice {
        Some(n) => (n, pal.fg),
        None if active && state.editing() => (t.diff_edit_keys, pal.muted),
        None => (t.diff_keys, pal.muted),
    };
    let foot_font = FontId::proportional(11.0);
    let foot_w = foot.width() - 28.0;
    // Las pistas que no caben salen enteras, del medio; la de Esc se queda siempre.
    let foot_text = if notice.is_some() {
        foot_text.to_string()
    } else {
        fit_hints(foot_text, |s| {
            ui.ctx().fonts_mut(|f| {
                f.layout_no_wrap(s.to_string(), foot_font.clone(), foot_color)
                    .size()
                    .x
                    <= foot_w
            })
        })
    };
    let keys_g = clipped(ui, foot_text, &foot_font, foot_color, foot_w);
    ui.painter().galley(
        Pos2::new(foot.left() + 14.0, foot.center().y - keys_g.size().y / 2.0),
        keys_g,
        foot_color,
    );

    let message = match loaded {
        Loaded::Pending => Some(t.diff_loading),
        Loaded::NotRepo => Some(t.diff_not_repo),
        Loaded::Ready(d) if d.files.is_empty() => Some(t.diff_clean),
        Loaded::Ready(_) => None,
    };
    if let Some(text) = message {
        ui.painter().text(
            body.center(),
            Align2::CENTER_CENTER,
            text,
            FontId::proportional(13.0),
            pal.muted,
        );
        return action;
    }
    let Some(d) = diff else {
        return action;
    };
    match rows_ui(ui, pal, state, d, font, body, active) {
        Some(a) => a,
        None => action,
    }
}

/// Cabecera: rama, carpeta, totales y los botones de ampliar y cerrar.
fn header(
    ui: &mut egui::Ui,
    pal: &Palette,
    rect: Rect,
    diff: Option<&Diff>,
    branch: Option<&str>,
) -> Action {
    let t = &i18n::t().chrome;
    let mut action = Action::None;
    let cy = rect.center().y;
    let close = Rect::from_center_size(Pos2::new(rect.right() - 20.0, cy), Vec2::splat(24.0));
    let expand = Rect::from_center_size(Pos2::new(rect.right() - 48.0, cy), Vec2::splat(24.0));
    let id = ui.scope_id();
    if crate::icon_button(
        ui,
        pal,
        close,
        id.with("diff-close"),
        crate::Icon::Close,
        t.diff_close,
    )
    .0
    {
        action = Action::Close;
    }
    if crate::icon_button(
        ui,
        pal,
        expand,
        id.with("diff-full"),
        crate::Icon::Expand,
        t.diff_full,
    )
    .0
    {
        action = Action::ToggleFull;
    }
    let p = ui.painter();
    let mut x = rect.left() + 14.0;
    let name_font = FontId::proportional(13.0);
    let small = FontId::proportional(12.0);
    if let Some(b) = branch {
        crate::branch_icon(p, Pos2::new(x + 5.0, cy), pal.done);
        x += 16.0;
        let g = clipped(ui, b.to_string(), &name_font, pal.done, 160.0);
        let w = g.size().x;
        ui.painter()
            .galley(Pos2::new(x, cy - g.size().y / 2.0), g, pal.done);
        x += w + 12.0;
    }
    // Totales, de derecha a izquierda desde los botones.
    let mut right = expand.left() - 10.0;
    if let Some(d) = diff.filter(|d| !d.files.is_empty()) {
        let (files, added, removed) = d.totals();
        let segs = [
            (format!("\u{2212}{removed}"), pal.ansi[1]),
            (format!("+{added}"), pal.done),
            ((t.diff_files)(files), pal.muted),
        ];
        for (text, color) in segs {
            let r = ui.painter().text(
                Pos2::new(right, cy),
                Align2::RIGHT_CENTER,
                text,
                small.clone(),
                color,
            );
            right = r.left() - 6.0;
        }
    }
    if let Some(d) = diff {
        let path = crate::proc::pretty_path(&d.root);
        let g = crate::elided(ui.ctx(), &path, &small, pal.muted, right - 6.0 - x);
        ui.painter()
            .galley(Pos2::new(x, cy - g.size().y / 2.0), g, pal.muted);
    }
    ui.painter().line_segment(
        [rect.left_bottom(), rect.right_bottom()],
        Stroke::new(1.0, pal.border),
    );
    action
}

/// La lista de filas, con solo las visibles dibujadas, y el campo de comentario (si está
/// abierto) intercalado bajo la selección. Devuelve lo que pida ese campo.
fn rows_ui(
    ui: &mut egui::Ui,
    pal: &Palette,
    state: &mut State,
    d: &Diff,
    font: &FontId,
    body: Rect,
    active: bool,
) -> Option<Action> {
    let t = &i18n::t().chrome;
    let (row_h, cw) = ui
        .ctx()
        .fonts_mut(|f| (f.row_height(font), f.glyph_width(font, '0')));
    let row_h = (row_h + 4.0).round();
    // La lista es una por ventana (`id_salt`) y la comparten sus pestañas: una vista que aún
    // no se dibujó empieza arriba, no donde dejó la lista otra pestaña.
    if state.row_h == 0.0 && state.pending_offset.is_none() {
        state.pending_offset = Some(0.0);
    }
    state.row_h = row_h;
    let bold = FontId::new(font.size, FontFamily::Name("term-bold".into()));
    let (sel_lo, sel_hi) = state.selection();
    // Fila de la lista donde va el campo de comentario: tras la última elegida.
    let field_at = state.comment.is_some().then_some(sel_hi + 1);
    let total = state.rows(d).len() + usize::from(field_at.is_some());
    let mut area = egui::ScrollArea::vertical()
        .id_salt("diff-rows")
        .auto_shrink([false, false]);
    // Lo que fijó un diff nuevo (`replace`) y, encima, lo que pida la selección.
    let mut offset = state.pending_offset.take();
    let anchored = offset.is_some();
    if std::mem::take(&mut state.follow) {
        // Lo justo para que la fila elegida (o el campo de comentario) quede dentro.
        let top = field_at.unwrap_or(state.sel) as f32 * row_h;
        let view = body.height();
        let mut o = offset.unwrap_or(state.offset);
        if top < o {
            o = top;
        } else if top + row_h > o + view {
            o = top + row_h - view;
        }
        offset = Some(o);
    }
    // Arrastrando una selección con el puntero por encima o por debajo de la lista: se
    // desplaza hacia ese lado (más deprisa cuanto más lejos) y pide la pasada siguiente solo
    // mientras dure; en reposo no pide nada.
    let held = state.drag.is_some() && ui.input(|i| i.pointer.primary_down());
    if held && let Some(p) = ui.input(|i| i.pointer.latest_pos()) {
        let dt = ui.input(|i| i.stable_dt).min(0.05);
        let dy = drag_scroll(body, p, dt);
        if dy != 0.0 {
            offset = Some(offset.unwrap_or(state.offset) + dy);
            ui.ctx().request_repaint();
        }
    }
    if let Some(o) = offset {
        area = area.vertical_scroll_offset(o.max(0.0));
    }
    // Desplazar con la rueda sobre el panel o navegar con el teclado: modo fluido del pintor,
    // como en la terminal (sin él, un cuadro cada tres refrescos: 20/s a 60 Hz).
    let (events, scroll_y) = ui.input(|i| (i.events.clone(), i.smooth_scroll_delta.y));
    let scrolling = scroll_y != 0.0 && ui.rect_contains_pointer(body);
    if scrolling {
        state.wheel = true;
    }
    if crate::view::wants_smooth(&events, active, scrolling, false) {
        crate::shell::animating(ui.ctx());
    }
    let mut clicked = None;
    let mut double = None;
    // Arrastre: fila donde empezó en esta pasada y fila bajo el puntero.
    let mut drag_from = None;
    let mut under = None;
    // Primera y última fila dibujadas, con su borde de arriba y de abajo: con el puntero por
    // encima o por debajo de ellas (fuera de la lista o tras la última fila), el arrastre
    // llega hasta ellas.
    let mut seen: Option<((usize, f32), (usize, f32))> = None;
    let pointer = ui.input(|i| i.pointer.latest_pos());
    let shift = ui.input(|i| i.modifiers.shift);
    // Fila del cursor de edición y cuánto se desplazó su texto (para los clics en ella).
    let mut caret_row = None;
    // El campo se dibuja con lo escrito fuera de `state` (la lista lo toma prestado).
    let mut comment = state.comment.take();
    let mut grab = std::mem::take(&mut state.comment_focus);
    let mut end = None;
    // La selección se ve también mientras se escribe el comentario (el panel no tiene el
    // teclado: lo tiene el campo).
    let lit = active || comment.is_some();
    let out = ui.scope_builder(egui::UiBuilder::new().max_rect(body), |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        // El desplazamiento anclado cae fuera de los límites del cuadro anterior (las filas
        // nuevas aún no contaban): con el rebote de los bordes, egui lo devolvería hacia arriba
        // poco a poco. Sin rebote, al final del cuadro se ajusta a los límites ya nuevos.
        if anchored {
            ui.spacing_mut().scroll.kinetic.rubber_band = false;
        }
        area.show_rows(ui, row_h, total, |ui, range| {
            for i in range {
                // Índice en `state.rows` (el campo desplaza una fila las de debajo).
                let k = match field_at {
                    Some(at) if i == at => {
                        let rect = ui
                            .allocate_exact_size(
                                Vec2::new(ui.available_width(), row_h),
                                Sense::hover(),
                            )
                            .0;
                        if let Some(text) = comment.as_mut() {
                            end = comment_field(ui, pal, rect, text, font, cw, &mut grab);
                        }
                        continue;
                    }
                    Some(at) if i > at => i - 1,
                    _ => i,
                };
                let Some(&row) = state.rows(d).get(k) else {
                    continue;
                };
                // Con arrastre: elegir filas enteras con el puntero (y así arrastrar no
                // desplaza la lista, que es lo que hacía la `ScrollArea` por defecto).
                let (rect, resp) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), row_h),
                    Sense::click_and_drag(),
                );
                if resp.drag_started() {
                    drag_from = Some(k);
                }
                if pointer.is_some_and(|p| rect.y_range().contains(p.y)) {
                    under = Some(k);
                }
                seen = Some(match seen {
                    None => ((k, rect.top()), (k, rect.bottom())),
                    Some((first, _)) => (first, (k, rect.bottom())),
                });
                // Columna del texto bajo el puntero (para el cursor de edición).
                let x = resp
                    .interact_pointer_pos()
                    .map_or(0.0, |p| p.x - (rect.left() + 10.0 + 8.0 * cw));
                if resp.double_clicked() {
                    double = Some((k, x));
                } else if resp.clicked() {
                    clicked = Some((k, x));
                }
                let selected = lit && (sel_lo..=sel_hi).contains(&k);
                if let Some(shift) = draw_row(
                    ui, pal, state, d, row, rect, selected, font, &bold, cw, t, active,
                ) {
                    caret_row = Some((k, shift));
                }
            }
        })
    });
    state.offset = out.inner.state.clamped_offset().y;
    // El campo perdió el foco sin que lo viera (se desplazó fuera de la vista y egui se lo
    // quitó): se cierra, o el panel se quedaría sin teclado (no lo toma con el campo abierto).
    // Lo escrito queda de borrador.
    if comment.is_some() && !grab && !ui.memory(|m| m.has_focus(comment_id())) {
        end.get_or_insert(FieldEnd::Blur);
        ui.ctx().request_repaint();
    }
    // Enviado o cancelado: se cierra y se tira lo escrito; perdió el foco: se cierra y se
    // guarda. Si el campo no se llegó a dibujar (fuera de la vista), el foco se pide en la
    // próxima pasada.
    state.comment = comment;
    let result = end.map(|e| match e {
        FieldEnd::Send(text) => {
            state.close_comment(false);
            Action::Comment(text)
        }
        FieldEnd::Cancel => {
            state.close_comment(false);
            Action::None
        }
        FieldEnd::Blur => {
            state.close_comment(true);
            Action::None
        }
    });
    state.comment_focus = grab && state.comment.is_some();
    let col_of = |state: &mut State, k: usize, x: f32| {
        let row = state.rows(d).get(k).copied();
        let text = row.and_then(|r| state.row_text(d, r)).unwrap_or_default();
        col_at(&text, x, cw)
    };
    // Arrastrar fuera de la edición elige filas enteras, desde la de partida hasta la que
    // queda bajo el puntero (sin salir de su archivo).
    if let Some(k) = drag_from
        && !state.editing()
    {
        state.drag = Some(k);
    }
    if let (None, Some(p), Some(((first, top), (last, bottom)))) = (under, pointer, seen) {
        if p.y < top {
            under = Some(first);
        } else if p.y > bottom {
            under = Some(last);
        }
    }
    if let Some(from) = state.drag {
        if ui.input(|i| i.pointer.primary_down()) {
            if let Some(to) = under {
                let before = state.selection();
                state.drag_select(d, from, to);
                if state.selection() != before {
                    ui.ctx().request_repaint();
                }
            }
        } else {
            state.drag = None;
        }
    }
    // ⇧clic fuera de la edición: amplía la selección hasta esa fila.
    if let Some((k, _)) = clicked
        && shift
        && state.shift_click(d, k)
    {
        state.wheel = false;
        ui.ctx().request_repaint();
        clicked = None;
    }
    if let Some((k, x)) = clicked {
        let col = col_of(state, k, click_x(x, k, caret_row));
        // Editando, un clic en una línea del mismo archivo lleva el cursor ahí; en otra
        // parte, deja de editar.
        if !state.click_edit(d, k, col) {
            state.stop_edit();
            state.pick(d, k);
            if let Some(&row) = state.rows(d).get(k)
                && matches!(row, Row::File(_) | Row::Gap { .. } | Row::Big(_))
            {
                state.toggle(d);
            }
        }
        state.wheel = false;
        ui.ctx().request_repaint();
    }
    let mut result = result;
    if let Some((k, x)) = double {
        let col = col_of(state, k, click_x(x, k, caret_row));
        state.pick(d, k);
        let moved = state.editing() && state.click_edit(d, k, col);
        if !moved && let Err(r) = state.try_edit(d, Some(col)) {
            result = Some(refused(Err(r)));
        }
        state.wheel = false;
        ui.ctx().request_repaint();
    }
    result
}

/// Cuánto desplazar la lista en una pasada de `dt` s mientras se arrastra una selección con
/// el puntero en `p`: hacia arriba (negativo) por encima de `body`, hacia abajo por debajo,
/// más deprisa cuanto más lejos y como mucho 40 puntos; dentro, nada.
fn drag_scroll(body: Rect, p: Pos2, dt: f32) -> f32 {
    let past = if p.y < body.top() {
        p.y - body.top()
    } else if p.y > body.bottom() {
        p.y - body.bottom()
    } else {
        return 0.0;
    };
    // 12 puntos/s por punto de distancia, al menos 120 puntos/s.
    let speed = (past.abs() * 12.0).max(120.0);
    (speed * dt).min(40.0).copysign(past)
}

/// Cómo se cerró el campo de comentario.
enum FieldEnd {
    /// Enter con texto.
    Send(String),
    /// Esc o Enter sin texto: se tira lo escrito.
    Cancel,
    /// Perdió el foco (un clic fuera, se desplazó fuera de la vista): queda de borrador.
    Blur,
}

/// El campo de comentario en su fila; `None` mientras sigue abierto.
fn comment_field(
    ui: &mut egui::Ui,
    pal: &Palette,
    rect: Rect,
    text: &mut String,
    font: &FontId,
    cw: f32,
    grab: &mut bool,
) -> Option<FieldEnd> {
    let t = &i18n::t().chrome;
    let p = ui.painter();
    p.rect_filled(rect, 0.0, pal.accent.gamma_multiply(0.10));
    let bar = Rect::from_min_size(rect.min, Vec2::new(2.0, rect.height()));
    p.rect_filled(bar, 0.0, pal.accent);
    // Alineado con el texto de las líneas (número, signo y dos espacios).
    let x = rect.left() + 10.0 + 8.0 * cw;
    let field = Rect::from_min_max(
        Pos2::new(x, rect.top()),
        rect.right_bottom() - Vec2::new(8.0, 0.0),
    );
    let id = comment_id();
    let resp = ui.put(
        field,
        egui::TextEdit::singleline(text)
            .id(id)
            .font(font.clone())
            .text_color(pal.fg)
            .hint_text(egui::RichText::new(t.diff_comment_hint).color(pal.muted))
            .frame(egui::Frame::NONE)
            .align(Align2::LEFT_CENTER)
            .desired_width(field.width()),
    );
    if std::mem::take(grab) {
        resp.request_focus();
        ui.ctx().request_repaint();
    }
    if !resp.lost_focus() {
        return None;
    }
    ui.ctx().request_repaint();
    let (enter, esc) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
    Some(match text.trim() {
        s if enter && !s.is_empty() => FieldEnd::Send(s.to_string()),
        _ if enter || esc => FieldEnd::Cancel,
        _ => FieldEnd::Blur,
    })
}

/// Ancho en pantalla de `text` (los tabuladores, a cuatro espacios, como al pintar).
fn text_width(ui: &egui::Ui, text: &str, font: &FontId) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let text = text.replace('\t', "    ");
    ui.ctx().fonts_mut(|f| {
        f.layout_no_wrap(text, font.clone(), Color32::WHITE)
            .size()
            .x
    })
}

/// Columna (en `char`s) de `text` más cercana a `x` puntos desde su inicio, contando los
/// tabuladores como cuatro espacios de ancho `cw` (una aproximación para el clic).
fn col_at(text: &str, x: f32, cw: f32) -> usize {
    let mut at = 0.0;
    for (i, c) in text.chars().enumerate() {
        let w = if c == '\t' { 4.0 * cw } else { cw };
        if x < at + w / 2.0 {
            return i;
        }
        at += w;
    }
    text.chars().count()
}

/// Cuánto desplazar a la izquierda la fila del cursor para que el cursor, a `caret` puntos
/// del inicio del texto, quede dentro de `width` con `margin` de holgura a la derecha.
fn scroll_x(caret: f32, width: f32, margin: f32) -> f32 {
    (caret + margin - width).max(0.0)
}

/// Lo que se pinta en una fila de línea.
struct LineLook<'a> {
    num: Option<u32>,
    sign: &'a str,
    text: &'a str,
    /// Color de la línea añadida o quitada (fondo, signo y barra); `None` en el contexto.
    color: Option<Color32>,
    /// Editada en el panel: la barra va en `pal.accent` en lugar de la verde o roja.
    marked: bool,
    staged: bool,
    spans: &'a [Span],
    /// Columna del cursor de edición, si está en esta fila.
    caret: Option<usize>,
}

#[allow(clippy::too_many_arguments)]
fn draw_row(
    ui: &egui::Ui,
    pal: &Palette,
    state: &mut State,
    d: &Diff,
    row: Row,
    rect: Rect,
    selected: bool,
    font: &FontId,
    bold: &FontId,
    cw: f32,
    t: &i18n::chrome::T,
    active: bool,
) -> Option<f32> {
    let p = ui.painter();
    let cy = rect.center().y;
    let x0 = rect.left() + 10.0;
    // Columnas de las líneas: número (5 cifras), signo y texto.
    let num_r = x0 + 5.0 * cw;
    let sign_x = num_r + cw;
    let text_x = sign_x + 2.0 * cw;
    let text_w = rect.right() - 8.0 - text_x;
    let dot_font = FontId::proportional((font.size * 0.55).round());
    let mut caret_rect = None;
    let mut caret_shift = None;
    let preedit = state.preedit.clone();
    let mut line = |look: LineLook| {
        let LineLook {
            num,
            sign,
            text,
            color,
            marked,
            staged,
            spans,
            caret,
        } = look;
        if let Some(c) = color {
            p.rect_filled(rect, 0.0, c.gamma_multiply(0.12));
        }
        if selected {
            p.rect_filled(rect, 0.0, pal.selection);
        }
        let bar = if marked { Some(pal.accent) } else { color };
        if let Some(c) = bar {
            let bar = Rect::from_min_size(rect.min, Vec2::new(2.0, rect.height()));
            p.rect_filled(bar, 0.0, c);
        }
        if let Some(n) = num {
            p.text(
                Pos2::new(num_r, cy),
                Align2::RIGHT_CENTER,
                n.to_string(),
                font.clone(),
                pal.muted,
            );
        }
        // En el índice: un punto entre el número y el signo.
        if staged {
            p.text(
                Pos2::new(num_r + cw * 0.55, cy),
                Align2::CENTER_CENTER,
                "\u{25cf}",
                dot_font.clone(),
                pal.accent,
            );
        }
        if let Some(c) = color {
            p.text(
                Pos2::new(sign_x, cy),
                Align2::LEFT_CENTER,
                sign,
                font.clone(),
                c,
            );
        }
        // La fila del cursor se desplaza a la izquierda lo justo para que el cursor (y lo
        // que se compone) se vea, sin «…»; las demás se cortan con «…» como siempre.
        let head_w = caret.map(|col| {
            let head: String = text.chars().take(col).collect();
            text_width(ui, &head, font)
        });
        let shift = head_w.map_or(0.0, |w| {
            scroll_x(w + text_width(ui, &preedit, font), text_w, 2.0 * cw)
        });
        if head_w.is_some() {
            caret_shift = Some(shift);
        }
        let mut job = colored(text, spans, font, pal);
        if caret.is_none() {
            job.wrap = egui::text::TextWrapping::truncate_at_width(text_w.max(1.0));
        }
        let g = ui.ctx().fonts_mut(|f| f.layout_job(job));
        let h = g.size().y.max(font.size);
        let clip = Rect::from_min_max(
            Pos2::new(text_x - 2.0, rect.top()),
            Pos2::new(text_x + text_w + 2.0, rect.bottom()),
        )
        .intersect(p.clip_rect());
        let p = p.with_clip_rect(clip);
        p.galley(Pos2::new(text_x - shift, cy - g.size().y / 2.0), g, pal.fg);
        // El cursor de edición: lo que se compone, subrayado, y la barra detrás (sin
        // parpadeo: no pide cuadros).
        if let Some(w) = head_w {
            let x = text_x + w - shift;
            let top = cy - h / 2.0;
            let mut cx = x;
            if !preedit.is_empty() {
                let w = text_width(ui, &preedit, font);
                let area = Rect::from_min_size(Pos2::new(x, top), Vec2::new(w, h));
                p.rect_filled(area, 0.0, pal.panel);
                p.text(
                    Pos2::new(x, cy),
                    Align2::LEFT_CENTER,
                    &preedit,
                    font.clone(),
                    pal.fg,
                );
                let under =
                    Rect::from_min_max(Pos2::new(area.left(), area.bottom() - 2.0), area.max);
                p.rect_filled(under, 0.0, pal.accent);
                cx += w;
            }
            let r = Rect::from_min_size(Pos2::new(cx, top), Vec2::new(2.0, h));
            p.rect_filled(r, 1.0, pal.cursor);
            caret_rect = Some(Rect::from_min_size(
                Pos2::new(cx, top),
                Vec2::new(cw.max(1.0), h),
            ));
        }
    };
    // Línea del Buffer que enseña la fila (archivo en edición) y si lleva el cursor.
    let buf_line = state.buf_line(d, row);
    let edit = state.edit_of(d, row_file(row));
    let caret_at = |b: usize| -> Option<usize> {
        let e = edit?;
        let c = e.buf.cursor();
        let here = d.root.join(&d.files[row_file(row)].path);
        (active && state.editing.as_deref() == Some(here.as_path()) && c.line == b).then_some(c.col)
    };
    match row {
        Row::File(i) => {
            let f = &d.files[i];
            p.rect_filled(rect, 0.0, pal.fg.gamma_multiply(0.04));
            if selected {
                p.rect_filled(rect, 0.0, pal.selection);
            }
            let folded = state.folded.contains(&f.path);
            p.text(
                Pos2::new(x0 + 5.0, cy),
                Align2::CENTER_CENTER,
                if folded { "\u{203a}" } else { "\u{2304}" },
                FontId::proportional(13.0),
                pal.muted,
            );
            // Lo de la derecha primero: la ruta se recorta para dejarle sitio.
            let mut tail: Vec<(String, Color32)> = Vec::new();
            if f.binary {
                tail.push((t.diff_binary.to_string(), pal.muted));
            } else if f.unread {
                // Sin leer no hay cuentas: «+0 −0» diría que está vacío.
            } else {
                tail.push((format!("+{}", f.added), pal.done));
                tail.push((format!("\u{2212}{}", f.removed), pal.ansi[1]));
            }
            if edit.is_some_and(|e| e.buf.dirty()) {
                tail.push((t.diff_unsaved.to_string(), pal.accent));
            }
            match f.stage() {
                _ if f.conflict => tail.push((t.diff_conflict.to_string(), pal.muted)),
                Stage::Full => tail.push((t.diff_staged.to_string(), pal.muted)),
                Stage::Partial => tail.push((t.diff_partial.to_string(), pal.muted)),
                Stage::None => {}
            }
            let galleys: Vec<_> = tail
                .into_iter()
                .map(|(text, c)| {
                    ui.ctx()
                        .fonts_mut(|fo| fo.layout_no_wrap(text, font.clone(), c))
                })
                .collect();
            let tail_w: f32 = galleys.iter().map(|g| g.size().x + 8.0).sum();
            let name = match &f.status {
                Status::Renamed { from } => format!("{from} \u{2192} {}", f.path),
                _ => f.path.clone(),
            };
            let name_x = x0 + 16.0;
            let g = crate::elided(
                ui.ctx(),
                &name,
                bold,
                pal.fg,
                rect.right() - 10.0 - tail_w - name_x,
            );
            let mut x = name_x + g.size().x + 10.0;
            p.galley(Pos2::new(name_x, cy - g.size().y / 2.0), g, pal.fg);
            for g in galleys {
                let w = g.size().x;
                p.galley(Pos2::new(x, cy - g.size().y / 2.0), g, pal.fg);
                x += w + 8.0;
            }
        }
        Row::Line {
            file,
            hunk,
            line: k,
        } => {
            let l = &d.files[file].hunks[hunk].lines[k];
            let (sign, color) = match l.kind {
                Kind::Added => ("+", Some(pal.done)),
                Kind::Removed => ("\u{2212}", Some(pal.ansi[1])),
                Kind::Context => ("", None),
            };
            let f = &d.files[file];
            let staged = l.kind != Kind::Context && f.line_staged(hunk, k);
            // En edición, el texto y el número son los del Buffer; una línea tocada sale sin
            // resaltar (el resaltado es del archivo en el disco).
            let (text, num, marked) = match (buf_line, edit) {
                (Some(b), Some(e)) => (
                    e.buf.lines()[b].as_str(),
                    Some(b as u32 + 1),
                    e.buf.touched(b),
                ),
                _ => (l.text.as_str(), l.new, false),
            };
            // Las quitadas, del lado viejo; las demás, del nuevo.
            let spans =
                f.hl.as_ref()
                    .filter(|_| !marked)
                    .and_then(|hl| match (l.kind, l.old, l.new) {
                        (Kind::Removed, Some(n), _) => hl.old.get((n as usize).checked_sub(1)?),
                        (_, _, Some(n)) => hl.new.get((n as usize).checked_sub(1)?),
                        _ => None,
                    });
            line(LineLook {
                num,
                sign,
                text,
                color,
                marked,
                staged,
                spans: spans.unwrap_or(&[]),
                caret: buf_line.and_then(caret_at),
            });
        }
        Row::Shown { file, new } => {
            let (text, num, marked) = match (buf_line, edit) {
                (Some(b), Some(e)) => (
                    e.buf.lines()[b].clone(),
                    Some(b as u32 + 1),
                    e.buf.touched(b),
                ),
                _ => (String::new(), Some(new), false),
            };
            let caret = buf_line.and_then(caret_at);
            let text = if edit.is_some() {
                text
            } else {
                state.gap_text(d, file, new)
            };
            let spans = d.files[file]
                .hl
                .as_ref()
                .filter(|_| !marked)
                .and_then(|hl| hl.new.get((new as usize).checked_sub(1)?));
            line(LineLook {
                num,
                sign: "",
                text: &text,
                color: None,
                marked,
                staged: false,
                spans: spans.unwrap_or(&[]),
                caret,
            });
        }
        Row::Written { line: b, .. } => {
            let text = edit
                .and_then(|e| e.buf.lines().get(b))
                .cloned()
                .unwrap_or_default();
            let caret = caret_at(b);
            // Tras guardar, hasta que llega el diff, las escritas ya están en el disco.
            let marked = edit.is_some_and(|e| e.buf.touched(b));
            line(LineLook {
                num: Some(b as u32 + 1),
                sign: "",
                text: &text,
                color: None,
                marked,
                staged: false,
                spans: &[],
                caret,
            });
        }
        Row::Gap { file, hunk, lines } => {
            if selected {
                p.rect_filled(rect, 0.0, pal.selection);
            }
            let f = &d.files[file];
            let ctx_text = &f.hunks[hunk].context;
            // Un archivo de más de 1 MB no despliega sus tramos: sin la flecha y con el motivo.
            let text = if f.heavy {
                format!(
                    "   {} \u{b7} {}   {ctx_text}",
                    (t.diff_unchanged)(lines),
                    t.diff_unread
                )
            } else {
                format!("\u{21d5}  {}   {ctx_text}", (t.diff_unchanged)(lines))
            };
            let g = clipped(ui, text, font, pal.muted, rect.right() - 8.0 - sign_x);
            p.galley(Pos2::new(sign_x, cy - g.size().y / 2.0), g, pal.muted);
        }
        Row::Big(_) | Row::Binary(_) | Row::Unread(_) => {
            if selected {
                p.rect_filled(rect, 0.0, pal.selection);
            }
            let (text, color) = match row {
                Row::Big(_) => (t.diff_big, pal.accent),
                Row::Unread(_) => (t.diff_unread, pal.muted),
                _ => (t.diff_binary, pal.muted),
            };
            p.text(
                Pos2::new(sign_x, cy),
                Align2::LEFT_CENTER,
                text,
                font.clone(),
                color,
            );
        }
    }
    if caret_rect.is_some() {
        state.caret = caret_rect;
    }
    caret_shift
}

/// Punto del texto de la fila `k` bajo un clic a `x` puntos del inicio de la columna del
/// texto: en la fila del cursor, desplazada (`caret`: su fila y cuánto), se suma lo que se
/// desplazó.
fn click_x(x: f32, k: usize, caret: Option<(usize, f32)>) -> f32 {
    match caret {
        Some((row, shift)) if row == k => x + shift,
        _ => x,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::Line;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    fn ln(kind: Kind, old: Option<u32>, new: Option<u32>, t: &str) -> Line {
        Line {
            kind,
            old,
            new,
            text: t.into(),
        }
    }

    fn ctx(n: u32) -> Line {
        ln(Kind::Context, Some(n), Some(n), "c")
    }

    fn file(path: &str, hunks: Vec<Hunk>) -> File {
        File {
            path: path.into(),
            status: Status::Modified,
            binary: false,
            big: false,
            unread: false,
            heavy: false,
            added: 0,
            removed: 0,
            hunks,
            index: Default::default(),
            conflict: false,
            hl: None,
        }
    }

    /// Bloque de 3 líneas de contexto desde `start` más una añadida.
    fn hunk(start: u32) -> Hunk {
        Hunk {
            old_start: start,
            new_start: start,
            new_len: 4,
            context: String::new(),
            lines: vec![
                ctx(start),
                ln(Kind::Added, None, Some(start + 1), "nueva"),
                ctx(start + 2),
                ctx(start + 3),
            ],
        }
    }

    fn diff(files: Vec<File>) -> Diff {
        Diff {
            root: PathBuf::from("/nada"),
            files,
        }
    }

    fn dos_archivos() -> Diff {
        diff(vec![
            file("a.rs", vec![hunk(5), hunk(60)]),
            file("b.rs", vec![hunk(1)]),
        ])
    }

    #[test]
    fn filas_con_tramos() {
        let d = dos_archivos();
        let mut s = State::default();
        let r = s.rows(&d).to_vec();
        // bloque 0 cubre 5..=8, el siguiente empieza en 60: tramo de 51 líneas
        assert_eq!(r[0], Row::File(0));
        assert_eq!(
            r[1],
            Row::Gap {
                file: 0,
                hunk: 0,
                lines: 4
            }
        );
        assert_eq!(
            r[2],
            Row::Line {
                file: 0,
                hunk: 0,
                line: 0
            }
        );
        assert_eq!(
            r[5],
            Row::Line {
                file: 0,
                hunk: 0,
                line: 3
            }
        );
        assert_eq!(
            r[6],
            Row::Gap {
                file: 0,
                hunk: 1,
                lines: 51
            }
        );
        assert_eq!(
            r[10],
            Row::Line {
                file: 0,
                hunk: 1,
                line: 3
            }
        );
        // b.rs empieza en la línea 1: sin tramo
        assert_eq!(r[11], Row::File(1));
        assert_eq!(
            r[12],
            Row::Line {
                file: 1,
                hunk: 0,
                line: 0
            }
        );
        assert_eq!(r.len(), 16);
    }

    #[test]
    fn plegar_quita_las_filas_del_archivo() {
        let d = dos_archivos();
        let mut s = State::default();
        s.rows(&d);
        s.sel = 0;
        s.toggle(&d);
        let r = s.rows(&d).to_vec();
        assert_eq!(&r[..2], &[Row::File(0), Row::File(1)]);
        s.toggle(&d);
        assert_eq!(s.rows(&d).len(), 16);
    }

    #[test]
    fn abrir_un_tramo_muestra_sus_lineas() {
        let d = dos_archivos();
        let mut s = State::default();
        s.rows(&d);
        s.sel = 6;
        s.toggle(&d);
        let r = s.rows(&d).to_vec();
        for k in 0..51 {
            assert_eq!(
                r[6 + k],
                Row::Shown {
                    file: 0,
                    new: 9 + k as u32
                }
            );
        }
        assert_eq!(
            r[57],
            Row::Line {
                file: 0,
                hunk: 1,
                line: 0
            }
        );
        // volver a pulsar sobre una línea mostrada lo cierra
        s.toggle(&d);
        assert_eq!(s.rows(&d).len(), 16);
    }

    #[test]
    fn grande_sale_plegado() {
        let mut f = file("g.rs", vec![hunk(1)]);
        f.big = true;
        let d = diff(vec![f]);
        let mut s = State::default();
        assert_eq!(s.rows(&d), &[Row::File(0), Row::Big(0)]);
        s.sel = 1;
        s.toggle(&d);
        assert_eq!(s.rows(&d).len(), 5);
    }

    #[test]
    fn n_y_p_saltan_al_inicio_de_cada_cambio() {
        let h = Hunk {
            old_start: 1,
            new_start: 1,
            new_len: 4,
            context: String::new(),
            lines: vec![
                ln(Kind::Removed, Some(1), None, "x"),
                ln(Kind::Added, None, Some(1), "y"),
                ctx(2),
                ln(Kind::Added, None, Some(3), "z"),
            ],
        };
        let d = diff(vec![file("a.rs", vec![h])]);
        let mut s = State::default();
        s.rows(&d); // File, -, +, ctx, +
        s.next_change(&d, true);
        assert_eq!(s.sel, 1);
        s.next_change(&d, true);
        assert_eq!(s.sel, 4);
        s.next_change(&d, true);
        assert_eq!(s.sel, 4);
        s.next_change(&d, false);
        assert_eq!(s.sel, 1);
    }

    #[test]
    fn archivo_y_paso() {
        let d = dos_archivos();
        let mut s = State::default();
        s.next_file(&d, true);
        assert_eq!(s.sel, 11);
        s.next_file(&d, false);
        assert_eq!(s.sel, 0);
        s.step(&d, -1);
        assert_eq!(s.sel, 0);
        s.step(&d, 3);
        assert_eq!(s.sel, 3);
        s.step(&d, 1000);
        assert_eq!(s.sel, 15);
    }

    #[test]
    fn ancla_sobrevive_a_un_diff_nuevo() {
        let d = dos_archivos();
        let mut s = State::default();
        s.rows(&d);
        // línea añadida del bloque 1: new = 61
        s.sel = 8;
        let a = s.anchor(&d).unwrap();
        assert_eq!(a, ("a.rs".to_string(), 61));
        let nuevo = diff(vec![
            file("z.rs", vec![hunk(1), hunk(9)]),
            file("a.rs", vec![hunk(5), hunk(60)]),
        ]);
        s.invalidate();
        s.restore(&nuevo, a);
        let r = s.rows(&nuevo).to_vec();
        assert_eq!(
            r[s.sel],
            Row::Line {
                file: 1,
                hunk: 1,
                line: 1
            }
        );
    }

    #[test]
    fn cerrar_un_tramo_desde_una_fila_del_medio_vuelve_al_tramo() {
        let d = dos_archivos();
        let mut s = State::default();
        s.rows(&d);
        s.sel = 6;
        s.toggle(&d);
        s.sel = 6 + 30;
        s.toggle(&d);
        assert_eq!(s.sel, 6);
        let k = s.sel;
        assert!(matches!(s.rows(&d)[k], Row::Gap { hunk: 1, .. }));
    }

    #[test]
    fn plegar_deja_la_seleccion_en_la_cabecera() {
        let d = dos_archivos();
        let mut s = State::default();
        s.rows(&d);
        s.sel = 11;
        s.toggle(&d);
        let k = s.sel;
        assert_eq!(s.rows(&d)[k], Row::File(1));
    }

    #[test]
    fn bloque_que_solo_borra_tiene_tramos_antes_y_despues() {
        let borra = Hunk {
            old_start: 20,
            new_start: 19,
            new_len: 0,
            context: String::new(),
            lines: vec![ln(Kind::Removed, Some(20), None, "x")],
        };
        let d = diff(vec![file("a.rs", vec![hunk(5), borra, hunk(30)])]);
        let mut s = State::default();
        let r = s.rows(&d).to_vec();
        // hunk(5) cubre 5..=8; el borrado cae tras la 19: tramo 9..20 = 11 líneas
        assert_eq!(
            r[6],
            Row::Gap {
                file: 0,
                hunk: 1,
                lines: 11
            }
        );
        assert_eq!(
            r[7],
            Row::Line {
                file: 0,
                hunk: 1,
                line: 0
            }
        );
        // tramo de 20 a 30: 10 líneas
        assert_eq!(
            r[8],
            Row::Gap {
                file: 0,
                hunk: 2,
                lines: 10
            }
        );
        s.sel = 7;
        assert_eq!(s.anchor(&d), Some(("a.rs".to_string(), 20)));
    }

    #[test]
    fn quitada_al_final_del_bloque_se_ancla_tras_el_bloque() {
        let h = Hunk {
            old_start: 5,
            new_start: 5,
            new_len: 1,
            context: String::new(),
            lines: vec![ctx(5), ln(Kind::Removed, Some(6), None, "x")],
        };
        let d = diff(vec![file("a.rs", vec![h])]);
        let mut s = State::default();
        s.rows(&d);
        s.sel = 3;
        assert_eq!(s.anchor(&d), Some(("a.rs".to_string(), 6)));
    }

    #[test]
    fn borrados_y_sin_seguir_no_tienen_tramos() {
        let mut del = file("d.rs", vec![hunk(5)]);
        del.status = Status::Deleted;
        let mut sin = file("u.rs", vec![hunk(5)]);
        sin.status = Status::Untracked;
        let d = diff(vec![del, sin]);
        let mut s = State::default();
        let r = s.rows(&d);
        assert!(!r.iter().any(|r| matches!(r, Row::Gap { .. })));
        assert_eq!(r.len(), 10);
    }

    #[test]
    fn binario_solo_tiene_cabecera_y_fila_binaria() {
        let mut f = file("i.png", vec![]);
        f.binary = true;
        let d = diff(vec![f]);
        let mut s = State::default();
        assert_eq!(s.rows(&d), &[Row::File(0), Row::Binary(0)]);
    }

    #[test]
    fn rows_recorta_la_seleccion_tras_encoger() {
        let d = dos_archivos();
        let mut s = State::default();
        s.rows(&d);
        s.sel = 15;
        let corto = diff(vec![file("a.rs", vec![hunk(1)])]);
        s.invalidate();
        s.rows(&corto);
        assert_eq!(s.sel, 4);
    }

    #[test]
    fn tramo_se_lee_de_la_raiz() {
        let dir = std::env::temp_dir().join(format!("colibri-diffview-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let git = |args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?} falló");
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("sub/f.txt"), "uno\ndos\ntres\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "x"]);
        std::fs::write(dir.join("sub/f.txt"), "uno\ndos\ntres\ncuatro\n").unwrap();
        let d = crate::diff::load(&dir.join("sub")).unwrap();
        let mut s = State::default();
        let i = d.files.iter().position(|f| f.path == "sub/f.txt").unwrap();
        assert_eq!(s.gap_text(&d, i, 2), "dos");
        assert_eq!(s.gap_text(&d, i, 99), "");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cuentas_del_ancla_de_la_vista() {
        // Con el teclado manda la elegida; tras la rueda, la primera visible.
        assert_eq!(view_row(7, 100.0, 20.0, false), 7);
        assert_eq!(view_row(7, 100.0, 20.0, true), 5);
        assert_eq!(view_row(7, 110.0, 20.0, true), 5);
        // Sin dibujar aún (alto 0) no hay vista que conservar.
        assert_eq!(view_row(7, 100.0, 0.0, true), 7);
        // La fila 7 estaba a 7*20-100 = 40 px; si pasa a ser la 12, el desplazamiento la
        // deja otra vez a 40 px: 12*20-40 = 200.
        assert_eq!(kept_offset(7, 12, 20.0, 100.0), 200.0);
        // Nunca por encima del principio.
        assert_eq!(kept_offset(7, 1, 20.0, 100.0), 0.0);
    }

    /// `dos_archivos` con un archivo nuevo delante (añade 5 filas por encima de a.rs).
    fn con_uno_delante() -> Diff {
        diff(vec![
            file("0.rs", vec![hunk(1)]),
            file("a.rs", vec![hunk(5), hunk(60)]),
            file("b.rs", vec![hunk(1)]),
        ])
    }

    #[test]
    fn un_diff_nuevo_no_mueve_la_linea_elegida_en_pantalla() {
        let d = dos_archivos();
        let mut s = State::default();
        s.rows(&d);
        s.row_h = 20.0;
        s.sel = 8; // a.rs, línea 61, a 8*20-60 = 100 px
        s.offset = 60.0;
        let nuevo = con_uno_delante();
        s.replace(Some(&d), &nuevo);
        assert_eq!(s.sel, 13);
        assert_eq!(s.anchor(&nuevo), Some(("a.rs".to_string(), 61)));
        // 13*20 - 100 = 160: la línea sigue a 100 px del borde de arriba.
        assert_eq!(s.pending_offset, Some(160.0));
    }

    #[test]
    fn tras_la_rueda_se_ancla_la_primera_visible() {
        let d = dos_archivos();
        let mut s = State::default();
        s.rows(&d);
        s.row_h = 20.0;
        s.sel = 0; // la elegida quedó arriba, fuera de la vista
        s.offset = 125.0; // primera visible: la 6 (tramo del bloque 1 de a.rs), a -5 px
        s.wheel = true;
        let nuevo = con_uno_delante();
        s.replace(Some(&d), &nuevo);
        // La elegida sigue siendo la cabecera de a.rs (ahora la fila 5)…
        let k = s.sel;
        assert_eq!(s.rows(&nuevo)[k], Row::File(1));
        // …y la vista se ancla al tramo, que pasa a la fila 11: 11*20 + 5 = 225.
        assert!(matches!(
            s.rows(&nuevo)[11],
            Row::Gap {
                file: 1,
                hunk: 1,
                ..
            }
        ));
        assert_eq!(s.pending_offset, Some(225.0));
    }

    #[test]
    fn primer_diff_sin_vista_que_conservar() {
        let mut s = State::default();
        s.replace(None, &dos_archivos());
        assert_eq!(s.sel, 0);
        assert_eq!(s.pending_offset, None);
    }

    #[test]
    fn sin_leer_es_solo_texto() {
        let mut f = file("node_modules/x.js", vec![]);
        f.status = Status::Untracked;
        f.unread = true;
        let d = diff(vec![f]);
        let mut s = State::default();
        assert_eq!(s.rows(&d), &[Row::File(0), Row::Unread(0)]);
        s.sel = 1;
        s.toggle(&d);
        assert_eq!(s.rows(&d), &[Row::File(0), Row::Unread(0)]);
        assert_eq!(s.sel, 1);
    }

    #[test]
    fn tramos_de_un_archivo_pesado_no_se_abren() {
        let mut f = file("a.rs", vec![hunk(5), hunk(60)]);
        f.heavy = true;
        let d = diff(vec![f]);
        let mut s = State::default();
        s.rows(&d);
        s.sel = 6;
        assert!(matches!(s.rows(&d)[6], Row::Gap { hunk: 1, .. }));
        s.toggle(&d);
        assert!(s.opened.is_empty());
        assert_eq!(s.rows(&d).len(), 11);
    }

    #[test]
    fn tramo_de_un_archivo_de_mas_de_un_mega_no_se_lee() {
        let dir = std::env::temp_dir().join(format!("colibri-diffview-mb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("g.txt"),
            "x\n".repeat(crate::diff::MAX_FILE as usize),
        )
        .unwrap();
        let d = Diff {
            root: dir.clone(),
            files: vec![file("g.txt", vec![hunk(5)])],
        };
        let mut s = State::default();
        assert_eq!(s.gap_text(&d, 0, 1), "");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn aparcar_suelta_lo_pesado_y_conserva_la_vista() {
        let d = dos_archivos();
        let mut s = State::default();
        s.rows(&d);
        // b.rs plegado y el tramo de antes del bloque 1 de a.rs (líneas 9..60) abierto.
        s.sel = 6;
        s.toggle(&d);
        s.folded.insert("b.rs".into());
        s.invalidate();
        s.row_h = 20.0;
        let k = s.find(&d, &("a.rs".to_string(), 62)).unwrap();
        s.sel = k;
        s.offset = 400.0;
        assert_eq!(s.gap_text(&d, 0, 10), "");
        assert!(!s.texts.is_empty());

        s.park(&d);
        assert!(s.rows.is_empty());
        assert!(s.texts.is_empty());
        assert!(s.folded.contains("b.rs"));
        assert_eq!(s.opened.len(), 1);

        // Al volver, con el mismo diff: la misma línea elegida, en el mismo sitio, y b.rs
        // sigue plegado.
        s.replace(None, &d);
        assert_eq!(s.anchor(&d), Some(("a.rs".to_string(), 62)));
        assert_eq!(s.sel, k);
        assert_eq!(s.pending_offset, Some(400.0));
        assert_eq!(*s.rows(&d).last().unwrap(), Row::File(1));
    }

    // Filas de `dos_archivos`: 0 File(0), 1 tramo, 2..=5 bloque 0, 6 tramo, 7..=10 bloque 1,
    // 11 File(1), 12..=15 bloque de b.rs.

    #[test]
    fn extender_no_sale_del_archivo() {
        let d = dos_archivos();
        let mut s = State::default();
        s.rows(&d);
        s.sel = 10; // última línea de a.rs
        s.extend(&d, 3);
        assert_eq!(s.selection(), (10, 10));
        s.extend(&d, -20);
        // hacia arriba, hasta la primera fila de a.rs bajo su cabecera
        assert_eq!(s.selection(), (1, 10));
    }

    #[test]
    fn moverse_deshace_la_seleccion() {
        let d = dos_archivos();
        let mut s = State::default();
        s.rows(&d);
        s.sel = 2;
        s.extend(&d, 2);
        assert_eq!(s.selection(), (2, 4));
        s.step(&d, 1);
        let (a, b) = s.selection();
        assert_eq!(a, b);
        assert_eq!(a, 5);
    }

    #[test]
    fn stage_op_de_un_rango_toma_sus_bloques() {
        let d = dos_archivos();
        let mut s = State::default();
        s.rows(&d);
        s.sel = 3;
        s.extend(&d, 5);
        assert_eq!(
            s.stage_op(&d),
            Some(diff::StageOp {
                path: "a.rs".into(),
                hunks: vec![0, 1]
            })
        );
        // una sola línea: solo su bloque
        s.step(&d, 0);
        assert_eq!(s.stage_op(&d).map(|o| o.hunks), Some(vec![1]));
    }

    #[test]
    fn stage_op_en_cabecera_es_el_archivo() {
        let d = dos_archivos();
        let mut s = State::default();
        s.rows(&d);
        s.sel = 0;
        assert_eq!(
            s.stage_op(&d),
            Some(diff::StageOp {
                path: "a.rs".into(),
                hunks: vec![]
            })
        );
    }

    #[test]
    fn stage_op_en_tramo_es_none() {
        let d = dos_archivos();
        let mut s = State::default();
        s.rows(&d);
        s.sel = 1;
        assert_eq!(s.stage_op(&d), None);
    }

    #[test]
    fn la_seleccion_sobrevive_a_un_diff_nuevo() {
        // `s` trae un diff con el mismo árbol y otro índice: la selección sigue para poder
        // quitar lo que se acaba de preparar con otra `s`.
        let d = dos_archivos();
        let mut s = State::default();
        s.rows(&d);
        s.sel = 3;
        s.extend(&d, 5);
        s.replace(Some(&d), &dos_archivos());
        assert_eq!(s.selection(), (3, 8));
    }

    #[test]
    fn solo_cambia_el_indice_y_la_fila_no_se_mueve() {
        // Elegida la añadida de un «− x / + y»: su ancla (línea nueva 1) es también la de la
        // quitada de encima, y un diff nuevo la subiría una fila. Tras un `s` las filas son
        // las mismas: se queda donde estaba.
        let h = Hunk {
            old_start: 1,
            new_start: 1,
            new_len: 1,
            context: String::new(),
            lines: vec![
                ln(Kind::Removed, Some(1), None, "x"),
                ln(Kind::Added, None, Some(1), "y"),
            ],
        };
        let d = diff(vec![file("a.rs", vec![h])]);
        let mut s = State::default();
        s.rows(&d);
        s.sel = 2;
        let mut otro = d.clone();
        otro.files[0].index.staged_header = "diff --git a/a.rs b/a.rs\n".into();
        s.replace(Some(&d), &otro);
        assert_eq!(s.sel, 2);
    }

    /// Un archivo con un bloque: una línea quitada (vieja 120, «fn vieja()») y seis añadidas
    /// (nuevas 120..=125).
    fn para_comentar(path: &str, root: &str) -> Diff {
        let mut lines = vec![ln(Kind::Removed, Some(120), None, "fn vieja()")];
        lines.extend((120..=125).map(|n| ln(Kind::Added, None, Some(n), "nueva")));
        let h = Hunk {
            old_start: 120,
            new_start: 120,
            new_len: 6,
            context: String::new(),
            lines,
        };
        Diff {
            root: PathBuf::from(root),
            files: vec![file(path, vec![h])],
        }
    }

    // Filas: 0 cabecera, 1 tramo (1..120), 2 quitada, 3..=8 añadidas 120..=125.

    #[test]
    fn comentario_de_una_linea() {
        let d = para_comentar("a.rs", "/r");
        let mut s = State::default();
        let rows = s.rows(&d).to_vec();
        let t = comment_text(&d, &rows, (3, 3), Path::new("/r"), "revisa esto");
        assert_eq!(t.as_deref(), Some("a.rs:120 revisa esto"));
    }

    #[test]
    fn comentario_de_un_rango() {
        let d = para_comentar("a.rs", "/r");
        let mut s = State::default();
        let rows = s.rows(&d).to_vec();
        let t = comment_text(&d, &rows, (3, 8), Path::new("/r"), "  y esto ");
        assert_eq!(t.as_deref(), Some("a.rs:120-125 y esto"));
    }

    #[test]
    fn comentario_de_linea_quitada() {
        let d = para_comentar("a.rs", "/r");
        let mut s = State::default();
        let rows = s.rows(&d).to_vec();
        let t = comment_text(&d, &rows, (2, 2), Path::new("/r"), "¿por qué?");
        assert_eq!(
            t.as_deref(),
            Some("a.rs:120 (línea quitada: «fn vieja()») ¿por qué?")
        );
        // Un texto de 100 caracteres se recorta a 80 con «…».
        let mut largo = d.clone();
        largo.files[0].hunks[0].lines[0].text = "x".repeat(100);
        let t = comment_text(&largo, &rows, (2, 2), Path::new("/r"), "ojo").unwrap();
        assert_eq!(
            t,
            format!("a.rs:120 (línea quitada: «{}…») ojo", "x".repeat(80))
        );
    }

    #[test]
    fn ruta_relativa_a_la_pestana() {
        let mut d = para_comentar("sub/x.rs", "/r");
        // la línea 3 del archivo
        d.files[0].hunks[0].lines[1].new = Some(3);
        let mut s = State::default();
        let rows = s.rows(&d).to_vec();
        let t = comment_text(&d, &rows, (3, 3), Path::new("/r/sub"), "hola");
        assert_eq!(t.as_deref(), Some("x.rs:3 hola"));
        let t = comment_text(&d, &rows, (3, 3), Path::new("/r/otra"), "hola");
        assert_eq!(t.as_deref(), Some("/r/sub/x.rs:3 hola"));
        // En la raíz, relativa a ella.
        let t = comment_text(&d, &rows, (3, 3), Path::new("/r"), "hola");
        assert_eq!(t.as_deref(), Some("sub/x.rs:3 hola"));
    }

    #[test]
    fn comentario_de_un_tramo_cita_sus_lineas() {
        let d = para_comentar("a.rs", "/r");
        let mut s = State::default();
        let rows = s.rows(&d).to_vec();
        assert!(matches!(rows[1], Row::Gap { .. }));
        let t = comment_text(&d, &rows, (1, 1), Path::new("/r"), "mira");
        assert_eq!(t.as_deref(), Some("a.rs:1-119 mira"));
        // Del tramo a la primera añadida: desde el principio del tramo.
        let t = comment_text(&d, &rows, (1, 3), Path::new("/r"), "mira");
        assert_eq!(t.as_deref(), Some("a.rs:1-120 mira"));
        // Un tramo de una sola línea: sin rango.
        let mut una = d.clone();
        let h = &mut una.files[0].hunks[0];
        h.new_start = 2;
        for (i, l) in h.lines.iter_mut().skip(1).enumerate() {
            l.new = Some(2 + i as u32);
        }
        let rows = State::default().rows(&una).to_vec();
        let t = comment_text(&una, &rows, (1, 1), Path::new("/r"), "mira");
        assert_eq!(t.as_deref(), Some("a.rs:1 mira"));
    }

    #[test]
    fn borrador_sobrevive_a_perder_el_foco_y_al_fondo() {
        let mut s = State::default();
        s.open_comment();
        s.comment.as_mut().unwrap().push_str("a medias");
        // Perdió el foco (clic fuera, desplazado fuera de la vista): se cierra y se guarda.
        s.close_comment(true);
        assert_eq!(s.comment, None);
        s.open_comment();
        assert_eq!(s.comment.as_deref(), Some("a medias"));
        // La pestaña pasa al fondo (`park` → `shed`) con el campo abierto: también.
        s.comment.as_mut().unwrap().push_str(" y más");
        s.shed();
        assert_eq!(s.comment, None);
        s.open_comment();
        assert_eq!(s.comment.as_deref(), Some("a medias y más"));
        // Esc (o enviado): se tira.
        s.close_comment(false);
        s.open_comment();
        assert_eq!(s.comment.as_deref(), Some(""));
        // Enviado sin agente al que pegarlo: vuelve a ser el borrador.
        s.close_comment(false);
        s.set_draft("otra".into());
        s.open_comment();
        assert_eq!(s.comment.as_deref(), Some("otra"));
    }

    #[test]
    fn en_conflicto_s_es_el_archivo_desde_cualquier_fila() {
        let mut d = para_comentar("a.rs", "/r");
        d.files[0].conflict = true;
        let mut s = State::default();
        for k in [1, 3] {
            s.pick(&d, k);
            let op = s.stage_op(&d).unwrap();
            assert_eq!((op.path.as_str(), op.hunks.len()), ("a.rs", 0));
        }
    }

    #[test]
    fn vacio_no_pega() {
        let d = para_comentar("a.rs", "/r");
        let mut s = State::default();
        let rows = s.rows(&d).to_vec();
        assert_eq!(comment_text(&d, &rows, (3, 3), Path::new("/r"), "  "), None);
        assert_eq!(comment_text(&d, &rows, (3, 3), Path::new("/r"), ""), None);
    }

    #[test]
    fn el_pie_quita_pistas_enteras_del_medio() {
        let text = "aa uno   bb dos   cc tres   dd cuatro   esc volver";
        let cabe = |n: usize| move |t: &str| t.chars().count() <= n;
        // Cabe entero: tal cual.
        assert_eq!(fit_hints(text, cabe(100)), text);
        // Sobra poco: sale una del medio, nunca la de «esc» ni media palabra.
        assert_eq!(
            fit_hints(text, cabe(45)),
            "aa uno   bb dos   dd cuatro   esc volver"
        );
        assert_eq!(fit_hints(text, cabe(31)), "aa uno   dd cuatro   esc volver");
        assert_eq!(fit_hints(text, cabe(20)), "aa uno   esc volver");
        // Solo queda la última.
        assert_eq!(fit_hints(text, cabe(12)), "esc volver");
        // Ni esa cabe: se queda (la recorta quien dibuja).
        assert_eq!(fit_hints(text, cabe(3)), "esc volver");
    }

    #[test]
    fn colored_pinta_tramos_con_tabuladores_y_recorta() {
        use crate::highlight::Class;
        let pal = crate::config::Palette::new(&crate::config::Config::default().theme);
        let font = FontId::monospace(13.0);
        let sp = |start, end, class| Span { start, end, class };
        let tramos = |job: &egui::text::LayoutJob| -> Vec<(String, Color32)> {
            job.sections
                .iter()
                .map(|s| {
                    (
                        job.text[s.byte_range.start.0..s.byte_range.end.0].to_string(),
                        s.format.color,
                    )
                })
                .collect()
        };
        // Tabulador dentro y fuera de un tramo; uno que no cae en límite de carácter se salta.
        let job = colored(
            "\tlet á = \"x\"",
            &[
                sp(1, 4, Class::Keyword),
                sp(6, 7, Class::Constant),
                sp(10, 13, Class::String),
            ],
            &font,
            &pal,
        );
        assert_eq!(job.text, "    let á = \"x\"");
        assert_eq!(
            tramos(&job),
            vec![
                ("    ".into(), pal.fg),
                ("let".into(), pal.ansi[5]),
                (" á = ".into(), pal.fg),
                ("\"x\"".into(), pal.ansi[2]),
            ]
        );
        // Línea cortada: el tramo no colorea el «…».
        let largo = format!("{}\u{2026}", "a".repeat(diff::MAX_LINE_CHARS));
        let job = colored(&largo, &[sp(0, 5000, Class::Comment)], &font, &pal);
        assert_eq!(
            tramos(&job),
            vec![
                ("a".repeat(diff::MAX_LINE_CHARS), pal.ansi[8]),
                ("\u{2026}".into(), pal.fg),
            ]
        );
        // Sin tramos, una sola sección con el color de siempre.
        assert_eq!(
            tramos(&colored("x", &[], &font, &pal)),
            vec![("x".into(), pal.fg)]
        );
    }

    // --- Edición (fase 4) ---

    /// Carpeta temporal con estos archivos (se borra si ya existía).
    fn carpeta(nombre: &str, archivos: &[(&str, &str)]) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("colibri-edicion-{nombre}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        for (ruta, texto) in archivos {
            std::fs::write(dir.join(ruta), texto).unwrap();
        }
        dir
    }

    /// `l1\nl2\n…ln\n`.
    fn lineas(n: u32) -> String {
        (1..=n).map(|i| format!("l{i}\n")).collect()
    }

    /// Bloque desde `start`: contexto, una quitada, la añadida `start + 1` y dos de contexto
    /// (con el texto de las líneas de `lineas`).
    fn bloque(start: u32) -> Hunk {
        let c = |n: u32| ln(Kind::Context, Some(n), Some(n), &format!("l{n}"));
        Hunk {
            old_start: start,
            new_start: start,
            new_len: 4,
            context: String::new(),
            lines: vec![
                c(start),
                ln(Kind::Removed, Some(start + 1), None, "viejo"),
                ln(
                    Kind::Added,
                    None,
                    Some(start + 1),
                    &format!("l{}", start + 1),
                ),
                c(start + 2),
                c(start + 3),
            ],
        }
    }

    fn en(root: &Path, files: Vec<File>) -> Diff {
        Diff {
            root: root.to_path_buf(),
            files,
        }
    }

    /// Filas: 0 cabecera, 1 tramo (1..5), 2 contexto 5, 3 quitada, 4 añadida 6, 5 y 6 contexto.
    #[test]
    fn e_entra_en_edicion_solo_en_lineas_editables() {
        let dir = carpeta("entrar", &[("a.rs", &lineas(20))]);
        let d = en(&dir, vec![file("a.rs", vec![bloque(5)])]);
        let mut s = State::default();
        s.rows(&d);
        for k in [0, 1, 3] {
            s.pick(&d, k);
            assert!(!s.start_edit(&d, None), "fila {k}");
            assert!(!s.editing());
        }
        for k in [2, 4, 5] {
            s.pick(&d, k);
            assert!(s.start_edit(&d, None), "fila {k}");
            assert!(s.editing());
            s.stop_edit();
            assert!(!s.editing());
        }
        // Una línea de un tramo abierto también.
        s.pick(&d, 1);
        s.toggle(&d);
        assert_eq!(s.rows(&d)[1], Row::Shown { file: 0, new: 1 });
        s.pick(&d, 1);
        assert!(s.start_edit(&d, None));
        s.stop_edit();
        // Ni en conflicto ni pesado, desde ninguna fila.
        for marca in 0..2 {
            let mut f = file("a.rs", vec![bloque(5)]);
            if marca == 0 {
                f.conflict = true;
            } else {
                f.heavy = true;
            }
            let d = en(&dir, vec![f]);
            let mut s = State::default();
            s.rows(&d);
            s.pick(&d, 4);
            assert!(!s.start_edit(&d, None));
            assert!(!s.editing());
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn partir_linea_anade_fila() {
        let dir = carpeta("partir", &[("a.rs", &lineas(20))]);
        let d = en(&dir, vec![file("a.rs", vec![bloque(5)])]);
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 4);
        assert!(s.start_edit(&d, None));
        let antes = s.rows(&d).len();
        s.edit(&d, EditOp::Insert("\n".into()));
        s.edit(&d, EditOp::Insert("nueva".into()));
        let r = s.rows(&d).to_vec();
        assert_eq!(r.len(), antes + 1);
        // La nueva va justo tras la que se partió (la 6 del disco, la 5 del Buffer).
        assert_eq!(r[5], Row::Written { file: 0, line: 6 });
        assert!(s.marked(&d, r[5]));
        assert!(!s.marked(&d, r[4]));
        assert_eq!(s.row_text(&d, r[5]).as_deref(), Some("nueva"));
        assert_eq!(s.row_text(&d, r[6]).as_deref(), Some("l7"));
        // La elegida sigue al cursor.
        assert_eq!(s.sel, 5);
        assert_eq!(s.unsaved(), vec![dir.join("a.rs").display().to_string()]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn diff_nuevo_no_toca_archivo_editado() {
        let dir = carpeta("nuevo", &[("a.rs", &lineas(30)), ("b.rs", &lineas(30))]);
        let d1 = en(
            &dir,
            vec![file("a.rs", vec![bloque(5)]), file("b.rs", vec![bloque(5)])],
        );
        let mut s = State::default();
        s.rows(&d1);
        s.pick(&d1, 4);
        assert!(s.start_edit(&d1, None));
        s.edit(&d1, EditOp::Insert("x".into()));
        // El agente cambia los dos archivos: llega un diff con otros bloques.
        let d2 = en(
            &dir,
            vec![
                file("a.rs", vec![bloque(10)]),
                file("b.rs", vec![bloque(12)]),
            ],
        );
        let m = s.merge(Arc::new(d2.clone()), 0);
        s.replace(Some(&d1), &m);
        // La elegida sigue en la línea del cursor, no en la quitada de antes.
        assert_eq!(s.sel, 4);
        assert_eq!(m.files[0], d1.files[0]);
        assert_eq!(m.files[1], d2.files[1]);
        let r = s.rows(&m).to_vec();
        let textos: Vec<String> = r.iter().filter_map(|&row| s.row_text(&m, row)).collect();
        assert!(textos.contains(&"l6x".to_string()), "{textos:?}");
        assert!(r.contains(&Row::Line {
            file: 1,
            hunk: 0,
            line: 2
        }));
        assert_eq!(s.row_text(&m, r[r.len() - 3]).as_deref(), Some("l13"));
        // Sin cambios sin guardar, el diff nuevo entra tal cual.
        s.discard_all();
        let m = s.merge(Arc::new(d2.clone()), 0);
        assert_eq!(*m, d2);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn shed_conserva_buffers() {
        let dir = carpeta("shed", &[("a.rs", &lineas(20))]);
        let d = en(&dir, vec![file("a.rs", vec![bloque(5)])]);
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 4);
        assert!(s.start_edit(&d, None));
        s.edit(&d, EditOp::Insert("x".into()));
        s.park(&d);
        s.shed();
        assert_eq!(s.unsaved(), vec![dir.join("a.rs").display().to_string()]);
        s.replace(None, &d);
        let r = s.rows(&d).to_vec();
        assert_eq!(s.row_text(&d, r[4]).as_deref(), Some("l6x"));
        assert!(s.marked(&d, r[4]));
        // En el disco no se escribió nada.
        assert_eq!(
            std::fs::read_to_string(dir.join("a.rs")).unwrap(),
            lineas(20)
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn deshacer_todo_quita_sin_guardar() {
        let dir = carpeta("deshacer", &[("a.rs", &lineas(20))]);
        let d = en(&dir, vec![file("a.rs", vec![bloque(5)])]);
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 4);
        assert!(s.start_edit(&d, None));
        s.edit(&d, EditOp::Insert("a".into()));
        s.edit(&d, EditOp::Insert("b".into()));
        s.edit(&d, EditOp::Insert("\n".into()));
        s.edit(&d, EditOp::Insert("c".into()));
        assert!(s.file_unsaved(&d, 0));
        for _ in 0..3 {
            s.edit(&d, EditOp::Undo);
        }
        assert!(s.unsaved().is_empty());
        assert!(!s.file_unsaved(&d, 0));
        let r = s.rows(&d).to_vec();
        assert_eq!(r.len(), 7);
        assert!(r.iter().all(|&row| !s.marked(&d, row)));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn guardar_todo_escribe_y_deja_limpio() {
        let dir = carpeta("guardar", &[("a.rs", &lineas(20))]);
        let d = en(&dir, vec![file("a.rs", vec![bloque(5)])]);
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 4);
        assert!(s.start_edit(&d, None));
        s.edit(&d, EditOp::Insert("!".into()));
        assert!(s.save_all(false).is_empty());
        assert!(s.unsaved().is_empty());
        let texto = std::fs::read_to_string(dir.join("a.rs")).unwrap();
        assert!(texto.contains("l6!\nl7\n"));
        // Otro escribe el archivo: no se pisa y se dice cuál.
        s.edit(&d, EditOp::Insert("?".into()));
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("a.rs"), "otro\n").unwrap();
        let errores = s.save_all(false);
        assert_eq!(errores.len(), 1);
        assert_eq!(errores[0].0, dir.join("a.rs").display().to_string());
        assert!(matches!(errores[0].1, crate::diff_edit::SaveError::Changed));
        assert_eq!(std::fs::read_to_string(dir.join("a.rs")).unwrap(), "otro\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn arriba_y_abajo_saltan_a_la_linea_editable() {
        let dir = carpeta("flechas", &[("a.rs", &lineas(20))]);
        let d = en(&dir, vec![file("a.rs", vec![bloque(5)])]);
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 4);
        assert!(s.start_edit(&d, Some(1)));
        // Hacia arriba se salta la quitada.
        s.edit(&d, EditOp::Up);
        assert_eq!(s.sel, 2);
        // Arriba del todo (el tramo está plegado) no se mueve.
        s.edit(&d, EditOp::Up);
        assert_eq!(s.sel, 2);
        s.edit(&d, EditOp::Down);
        s.edit(&d, EditOp::Down);
        assert_eq!(s.sel, 5);
        s.edit(&d, EditOp::Insert("z".into()));
        assert_eq!(
            s.row_text(
                &d,
                Row::Line {
                    file: 0,
                    hunk: 0,
                    line: 3
                }
            )
            .as_deref(),
            Some("lz7")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Repo A con cambios sin guardar; la pestaña pasa a B (otro `src/a.rs`).
    #[test]
    fn otra_carpeta_no_pisa_ni_escribe_en_la_anterior() {
        let a = carpeta("raiz-a", &[("a.rs", &lineas(20))]);
        let b = carpeta("raiz-b", &[("a.rs", &lineas(20))]);
        let da = en(&a, vec![file("a.rs", vec![bloque(5)])]);
        let db = en(&b, vec![file("a.rs", vec![bloque(5)])]);
        let mut s = State::default();
        s.rows(&da);
        s.pick(&da, 4);
        assert!(s.start_edit(&da, None));
        s.edit(&da, EditOp::Insert("A".into()));
        // Llega el diff de B: se deja de editar A, sin soltarlo.
        let m = s.merge(Arc::new(db.clone()), 0);
        s.replace(Some(&da), &m);
        assert!(!s.editing());
        // Escribir o ⌘S con el diff de B no toca A.
        s.edit(&m, EditOp::Insert("Z".into()));
        assert!(matches!(s.save_current(&m), Ok(None)));
        // Editar el a.rs de B no tira lo de A.
        s.pick(&m, 4);
        assert!(s.start_edit(&m, None));
        s.edit(&m, EditOp::Insert("B".into()));
        assert_eq!(
            s.unsaved(),
            vec![
                a.join("a.rs").display().to_string(),
                b.join("a.rs").display().to_string()
            ]
        );
        let r = s.rows(&m).to_vec();
        assert_eq!(s.row_text(&m, r[4]).as_deref(), Some("l6B"));
        // De vuelta en A, sigue lo suyo.
        let r = s.rows(&da).to_vec();
        s.valid = false;
        let r2 = s.rows(&da).to_vec();
        assert_eq!(r.len(), r2.len());
        assert_eq!(s.row_text(&da, r2[4]).as_deref(), Some("l6A"));
        assert_eq!(std::fs::read_to_string(a.join("a.rs")).unwrap(), lineas(20));
        std::fs::remove_dir_all(&a).ok();
        std::fs::remove_dir_all(&b).ok();
    }

    #[test]
    fn desplazamiento_de_la_fila_del_cursor() {
        assert_eq!(scroll_x(10.0, 100.0, 8.0), 0.0);
        assert_eq!(scroll_x(92.0, 100.0, 8.0), 0.0);
        assert_eq!(scroll_x(150.0, 100.0, 8.0), 58.0);
    }

    #[test]
    fn enter_conserva_la_sangria_y_tab_escribe_un_tabulador() {
        let texto = "fn f() {\n    let a = 1;\n\tb();\n}\n";
        let dir = carpeta("sangria", &[("a.rs", texto)]);
        let c = |n: u32, t: &str| ln(Kind::Context, Some(n), Some(n), t);
        let h = Hunk {
            old_start: 1,
            new_start: 1,
            new_len: 4,
            context: String::new(),
            lines: vec![
                c(1, "fn f() {"),
                c(2, "    let a = 1;"),
                c(3, "\tb();"),
                c(4, "}"),
            ],
        };
        let d = en(&dir, vec![file("a.rs", vec![h])]);
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 2);
        assert!(s.start_edit(&d, None));
        s.edit(&d, EditOp::Newline);
        s.edit(&d, EditOp::Insert("x".into()));
        let r = s.rows(&d).to_vec();
        assert_eq!(s.row_text(&d, r[3]).as_deref(), Some("    x"));
        // Con tabulador, el tabulador; partir dentro de la sangría no la copia.
        s.pick(&d, 4);
        assert!(s.start_edit(&d, None));
        s.edit(&d, EditOp::Newline);
        s.edit(&d, EditOp::Insert("\t".into()));
        let r = s.rows(&d).to_vec();
        assert_eq!(s.row_text(&d, r[5]).as_deref(), Some("\t\t"));
        s.pick(&d, 2);
        assert!(s.start_edit(&d, Some(2)));
        s.edit(&d, EditOp::Newline);
        let r = s.rows(&d).to_vec();
        assert_eq!(s.row_text(&d, r[2]).as_deref(), Some("  "));
        assert_eq!(s.row_text(&d, r[3]).as_deref(), Some("  let a = 1;"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn arriba_y_abajo_recuerdan_la_columna() {
        let texto = "una linea larga\nab\notra linea larga\n";
        let dir = carpeta("columna", &[("a.rs", texto)]);
        let c = |n: u32, t: &str| ln(Kind::Context, Some(n), Some(n), t);
        let h = Hunk {
            old_start: 1,
            new_start: 1,
            new_len: 3,
            context: String::new(),
            lines: vec![
                c(1, "una linea larga"),
                c(2, "ab"),
                c(3, "otra linea larga"),
            ],
        };
        let d = en(&dir, vec![file("a.rs", vec![h])]);
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 1);
        assert!(s.start_edit(&d, Some(10)));
        s.edit(&d, EditOp::Down);
        s.edit(&d, EditOp::Down);
        s.edit(&d, EditOp::Insert("|".into()));
        let r = s.rows(&d).to_vec();
        assert_eq!(s.row_text(&d, r[3]).as_deref(), Some("otra linea| larga"));
        // Moverse a los lados olvida la columna.
        s.edit(&d, EditOp::Up);
        s.edit(&d, EditOp::Left);
        s.edit(&d, EditOp::Down);
        s.edit(&d, EditOp::Insert("!".into()));
        let r = s.rows(&d).to_vec();
        assert_eq!(s.row_text(&d, r[3]).as_deref(), Some("o!tra linea| larga"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn sin_guardar_no_se_prepara() {
        let dir = carpeta("preparar", &[("a.rs", &lineas(20))]);
        let d = en(&dir, vec![file("a.rs", vec![bloque(5)])]);
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 4);
        assert!(s.start_edit(&d, None));
        assert!(!s.unsaved_at(&dir, "a.rs"));
        s.edit(&d, EditOp::Insert("x".into()));
        assert!(s.unsaved_at(&dir, "a.rs"));
        assert!(!s.unsaved_at(Path::new("/otra"), "a.rs"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tras_guardar_las_filas_no_se_corren_hasta_el_diff_nuevo() {
        let dir = carpeta("retener", &[("a.rs", &lineas(20))]);
        let d = en(&dir, vec![file("a.rs", vec![bloque(5)])]);
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 4);
        assert!(s.start_edit(&d, None));
        s.edit(&d, EditOp::Newline);
        s.edit(&d, EditOp::Insert("n".into()));
        assert!(matches!(s.save_current(&d), Ok(Some(_))));
        // Con el diff de antes, cada fila sigue enseñando su línea.
        let r = s.rows(&d).to_vec();
        let textos: Vec<String> = r.iter().filter_map(|&row| s.row_text(&d, row)).collect();
        assert_eq!(textos, ["l5", "viejo", "l6", "n", "l7", "l8"]);
        assert!(!s.marked(&d, r[5]));
        // Un diff de una consulta de antes del guardado no lo suelta.
        let m = s.merge(Arc::new(d.clone()), 0);
        s.replace(Some(&d), &m);
        let textos: Vec<String> = s
            .rows(&m)
            .to_vec()
            .iter()
            .filter_map(|&row| s.row_text(&m, row))
            .collect();
        assert_eq!(textos, ["l5", "viejo", "l6", "n", "l7", "l8"]);
        // El de después, con la línea añadida en el disco, sí.
        let mut nuevo = bloque(5);
        nuevo.lines.insert(3, ln(Kind::Added, None, Some(7), "n"));
        for l in &mut nuevo.lines[4..] {
            l.new = l.new.map(|n| n + 1);
        }
        nuevo.new_len = 5;
        let d2 = en(&dir, vec![file("a.rs", vec![nuevo])]);
        let m2 = s.merge(Arc::new(d2.clone()), u64::MAX);
        assert_eq!(*m2, d2);
        s.replace(Some(&m), &m2);
        let r = s.rows(&m2).to_vec();
        assert!(r.iter().all(|row| !matches!(row, Row::Written { .. })));
        let textos: Vec<String> = r.iter().filter_map(|&row| s.row_text(&m2, row)).collect();
        assert_eq!(textos, ["l5", "viejo", "l6", "n", "l7", "l8"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn clic_en_la_fila_desplazada_suma_el_desplazamiento() {
        assert_eq!(click_x(30.0, 4, Some((4, 120.0))), 150.0);
        assert_eq!(click_x(30.0, 5, Some((4, 120.0))), 30.0);
        assert_eq!(click_x(30.0, 4, None), 30.0);
        // Con el desplazamiento, la columna es la del texto de verdad.
        assert_eq!(
            col_at(
                "abcdefghij",
                click_x(2.0 * 8.0, 0, Some((0, 5.0 * 8.0))),
                8.0
            ),
            7
        );
    }

    /// Una consulta en marcha al guardar ya leyó lo guardado; la que se pidió después da el
    /// mismo diff (la versión no sube): basta con que `seen` pase al guardado.
    #[test]
    fn la_espera_tras_guardar_se_suelta_con_un_diff_igual() {
        let dir = carpeta("espera", &[("a.rs", &lineas(20))]);
        let d = en(&dir, vec![file("a.rs", vec![bloque(5)])]);
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 4);
        assert!(s.start_edit(&d, None));
        s.edit(&d, EditOp::Insert("x".into()));
        assert_eq!(s.held_since(&dir), None);
        assert!(matches!(s.save_current(&d), Ok(Some(_))));
        let held = s.held_since(&dir).expect("espera tras guardar");
        let mut b = bloque(5);
        b.lines[2].text = "l6x".into();
        let d2 = en(&dir, vec![file("a.rs", vec![b])]);
        // La de antes del guardado (o la misma de antes, con `seen` sin pasar): sigue.
        let m = s.merge(Arc::new(d2.clone()), held);
        assert_eq!(m.files[0], d.files[0]);
        assert!(s.held_since(&dir).is_some());
        // El mismo diff, con `seen` ya después del guardado: se suelta.
        let m = s.merge(Arc::new(d2.clone()), held + 1);
        assert_eq!(*m, d2);
        assert_eq!(s.held_since(&dir), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn esc_durante_la_espera_suelta_la_copia_al_llegar_el_diff() {
        let dir = carpeta("esc-espera", &[("a.rs", &lineas(20))]);
        let d = en(&dir, vec![file("a.rs", vec![bloque(5)])]);
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 4);
        assert!(s.start_edit(&d, None));
        s.edit(&d, EditOp::Insert("x".into()));
        assert!(matches!(s.save_current(&d), Ok(Some(_))));
        s.stop_edit();
        // Mientras espera su diff, la copia se queda (sus filas usan el mapa de antes).
        assert_eq!(s.edits.len(), 1);
        let mut b = bloque(5);
        b.lines[2].text = "l6x".into();
        let d2 = en(&dir, vec![file("a.rs", vec![b])]);
        let m = s.merge(Arc::new(d2.clone()), u64::MAX);
        assert_eq!(*m, d2);
        assert!(s.edits.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn espera_que_no_se_puede_soltar_no_pide_mezclar_cada_pasada() {
        let dir = carpeta("espera-fija", &[("a.rs", &lineas(20))]);
        let d = en(&dir, vec![file("a.rs", vec![bloque(5)])]);
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 4);
        assert!(s.start_edit(&d, None));
        s.edit(&d, EditOp::Insert("x".into()));
        assert!(matches!(s.save_current(&d), Ok(Some(_))));
        // Cambios nuevos y un diff donde el archivo ya no sale: no se suelta, pero tampoco
        // vuelve a pedirse en cada pasada.
        s.edit(&d, EditOp::Insert("y".into()));
        let vacio = en(&dir, vec![]);
        let m = s.merge(Arc::new(vacio), u64::MAX);
        assert_eq!(m.files.len(), 1);
        assert_eq!(s.held_since(&dir), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Guardado, «y» antes de que llegue el diff, el diff llega sin el archivo (la espera se
    /// marca) y luego ⌘Z: sin cambios, la espera vuelve a contar y se suelta.
    #[test]
    fn espera_marcada_que_queda_limpia_se_suelta() {
        let dir = carpeta("espera-limpia", &[("a.rs", &lineas(20))]);
        let d = en(&dir, vec![file("a.rs", vec![bloque(5)])]);
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 4);
        assert!(s.start_edit(&d, None));
        s.edit(&d, EditOp::Insert("x".into()));
        assert!(matches!(s.save_current(&d), Ok(Some(_))));
        s.edit(&d, EditOp::Insert("y".into()));
        let vacio = Arc::new(en(&dir, vec![]));
        s.merge(vacio.clone(), u64::MAX);
        assert_eq!(s.held_since(&dir), None);
        s.edit(&d, EditOp::Undo);
        assert!(s.unsaved().is_empty());
        assert!(s.held_since(&dir).is_some());
        // Lo que haría `diff_poll`: mezclar mientras `held_since` lo pida, unas pocas veces.
        let mut mezclas = 0;
        while s.held_since(&dir).is_some_and(|l| u64::MAX > l) && mezclas < 10 {
            let m = s.merge(vacio.clone(), u64::MAX);
            assert!(m.files.is_empty());
            mezclas += 1;
        }
        assert_eq!(mezclas, 1);
        assert_eq!(s.held_since(&dir), None);
        assert!(s.edits.iter().all(|(_, e)| e.hold.is_none()));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Guardado en A y la pestaña pasa a B durante la espera: B no pide mezclar cada pasada.
    #[test]
    fn espera_de_otra_carpeta_no_pide_mezclar() {
        let a = carpeta("espera-a", &[("a.rs", &lineas(20))]);
        let b = carpeta("espera-b", &[("a.rs", &lineas(20))]);
        let da = en(&a, vec![file("a.rs", vec![bloque(5)])]);
        let db = Arc::new(en(&b, vec![file("a.rs", vec![bloque(5)])]));
        let mut s = State::default();
        s.rows(&da);
        s.pick(&da, 4);
        assert!(s.start_edit(&da, None));
        s.edit(&da, EditOp::Insert("x".into()));
        assert!(matches!(s.save_current(&da), Ok(Some(_))));
        s.merge(db.clone(), u64::MAX);
        assert_eq!(s.held_since(&b), None);
        assert!(s.held_since(&a).is_some());
        let mut mezclas = 0;
        while s.held_since(&b).is_some() && mezclas < 10 {
            s.merge(db.clone(), u64::MAX);
            mezclas += 1;
        }
        assert_eq!(mezclas, 0);
        std::fs::remove_dir_all(&a).ok();
        std::fs::remove_dir_all(&b).ok();
    }

    // --- Preguntas antes de perder o pisar cambios (fase 4, tarea 3) ---

    /// Pestaña 1 editando `a.rs` (y `b.rs` si `dos`) con «!» escrito en la línea 6; la 2, con
    /// el panel abierto y sin cambios.
    fn pestanas(nombre: &str, dos: bool) -> (PathBuf, HashMap<u64, State>) {
        let dir = carpeta(nombre, &[("a.rs", &lineas(20)), ("b.rs", &lineas(20))]);
        let d = en(
            &dir,
            vec![file("a.rs", vec![bloque(5)]), file("b.rs", vec![bloque(5)])],
        );
        let mut s = State::default();
        s.rows(&d);
        // Filas: 0-6 las de `a.rs`, 7-13 las de `b.rs` (la 11 es su añadida).
        for fila in if dos { vec![4, 11] } else { vec![4] } {
            s.pick(&d, fila);
            assert!(s.start_edit(&d, None));
            s.edit(&d, EditOp::Insert("!".into()));
        }
        let mut tabs = HashMap::new();
        tabs.insert(1, s);
        tabs.insert(2, State::default());
        (dir, tabs)
    }

    #[test]
    fn cerrar_panel_con_cambios_pregunta() {
        let (dir, tabs) = pestanas("pregunta", false);
        assert_eq!(ask_close(&tabs, &[1]), Some(Question::Unsaved(1)));
        assert_eq!(ask_close(&tabs, &[2]), None);
        // Cerrar la ventana o salir cuenta todas sus pestañas.
        assert_eq!(ask_close(&tabs, &[2, 1]), Some(Question::Unsaved(1)));
        // Las respuestas, en el orden en que se ven (la marcada al abrir, en
        // `la_pregunta_abre_en_lo_que_no_pierde_nada`).
        assert_eq!(
            Question::Unsaved(1).answers(),
            [Answer::Save, Answer::Discard, Answer::Cancel]
        );
        assert_eq!(
            Question::Changed(String::new()).answers(),
            [Answer::Overwrite, Answer::Discard, Answer::Cancel]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cancelar_no_cierra() {
        let (dir, mut tabs) = pestanas("cancelar", true);
        let q = ask_close(&tabs, &[1, 2]).unwrap();
        assert_eq!(q, Question::Unsaved(2));
        assert_eq!(
            answer(&mut tabs, &[1, 2], &q, Answer::Cancel, true),
            Outcome::Stop
        );
        assert_eq!(tabs[&1].unsaved().len(), 2);
        assert_eq!(
            std::fs::read_to_string(dir.join("a.rs")).unwrap(),
            lineas(20)
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn descartar_cierra_y_suelta_buffers() {
        let (dir, mut tabs) = pestanas("descartar", true);
        let q = ask_close(&tabs, &[1]).unwrap();
        assert_eq!(
            answer(&mut tabs, &[1], &q, Answer::Discard, true),
            Outcome::Go
        );
        assert!(tabs[&1].unsaved().is_empty());
        assert!(!tabs[&1].editing());
        assert_eq!(
            std::fs::read_to_string(dir.join("a.rs")).unwrap(),
            lineas(20)
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("b.rs")).unwrap(),
            lineas(20)
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn guardar_con_cambio_fuera_pregunta_sobrescribir() {
        let (dir, mut tabs) = pestanas("sobrescribir", true);
        let (a, b) = (dir.join("a.rs"), dir.join("b.rs"));
        let ruta_a = a.display().to_string();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&a, "del agente\n").unwrap();
        let q = ask_close(&tabs, &[1]).unwrap();
        // «Guardar»: `b.rs` se escribe y por `a.rs` se pregunta; nada se ha pisado.
        let r = answer(&mut tabs, &[1], &q, Answer::Save, true);
        assert_eq!(r, Outcome::Ask(Question::Changed(ruta_a.clone())));
        assert!(std::fs::read_to_string(&b).unwrap().contains("l6!\n"));
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "del agente\n");
        assert_eq!(tabs[&1].unsaved(), vec![ruta_a.clone()]);
        // «Cancelar» lo deja todo como estaba.
        let q = Question::Changed(ruta_a.clone());
        assert_eq!(
            answer(&mut tabs, &[1], &q, Answer::Cancel, true),
            Outcome::Stop
        );
        assert_eq!(tabs[&1].unsaved(), vec![ruta_a.clone()]);
        // «Sobrescribir» escribe lo nuestro y ya se puede cerrar.
        assert_eq!(
            answer(&mut tabs, &[1], &q, Answer::Overwrite, true),
            Outcome::Go
        );
        assert!(std::fs::read_to_string(&a).unwrap().contains("l6!\n"));
        assert!(tabs[&1].unsaved().is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn descartar_un_archivo_cambiado_deja_el_del_agente() {
        let (dir, mut tabs) = pestanas("cambiado", true);
        let (a, b) = (dir.join("a.rs"), dir.join("b.rs"));
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&a, "del agente\n").unwrap();
        std::fs::write(&b, "otro\n").unwrap();
        let (ra, rb) = (a.display().to_string(), b.display().to_string());
        let q = ask_close(&tabs, &[1]).unwrap();
        let r = answer(&mut tabs, &[1], &q, Answer::Save, true);
        assert_eq!(r, Outcome::Ask(Question::Changed(ra.clone())));
        // «Descartar» suelta solo ese y pregunta por el siguiente.
        let r = answer(
            &mut tabs,
            &[1],
            &Question::Changed(ra),
            Answer::Discard,
            true,
        );
        assert_eq!(r, Outcome::Ask(Question::Changed(rb.clone())));
        assert_eq!(tabs[&1].unsaved(), vec![rb.clone()]);
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "del agente\n");
        // ⌘S (`rest` falso): tras responder por ese archivo no se sigue con otros.
        let r = answer(
            &mut tabs,
            &[1],
            &Question::Changed(rb),
            Answer::Discard,
            false,
        );
        assert_eq!(r, Outcome::Go);
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "otro\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn shell_terminado_con_cambios_se_queda() {
        let (dir, mut tabs) = pestanas("shell", false);
        assert!(keeps_tab(&tabs, 1));
        // Sin cambios, o sin panel, se cierra como siempre.
        assert!(!keeps_tab(&tabs, 2));
        assert!(!keeps_tab(&tabs, 3));
        // Guardado (o descartado) ya no la retiene.
        assert!(tabs.get_mut(&1).unwrap().save_all(false).is_empty());
        assert!(!keeps_tab(&tabs, 1));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn guardar_sin_permiso_no_cierra() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, mut tabs) = pestanas("permiso", false);
        let a = dir.join("a.rs");
        std::fs::set_permissions(&a, std::fs::Permissions::from_mode(0o444)).unwrap();
        let q = ask_close(&tabs, &[1]).unwrap();
        match answer(&mut tabs, &[1], &q, Answer::Save, true) {
            Outcome::Failed(1, _) => {}
            r => panic!("{r:?}"),
        }
        // Los cambios siguen ahí y el disco, igual.
        assert_eq!(tabs[&1].unsaved().len(), 1);
        assert_eq!(std::fs::read_to_string(&a).unwrap(), lineas(20));
        std::fs::set_permissions(&a, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn la_pregunta_abre_en_lo_que_no_pierde_nada() {
        // Al cerrar, Enter guarda (nunca descarta).
        let q = Question::Unsaved(1);
        assert_eq!(q.answers()[q.initial()], Answer::Save);
        // Si el archivo cambió fuera, Enter no pisa lo del agente: cancela. Los botones
        // siguen en su orden.
        let q = Question::Changed("/x".into());
        assert_eq!(q.answers()[q.initial()], Answer::Cancel);
        assert_eq!(
            q.answers(),
            [Answer::Overwrite, Answer::Discard, Answer::Cancel]
        );
    }

    #[test]
    fn sobrescribir_con_dos_pestanas_escribe_en_la_que_tiene_cambios() {
        let dir = carpeta("dos-pestanas", &[("a.rs", &lineas(20))]);
        let d = en(&dir, vec![file("a.rs", vec![bloque(5)])]);
        let a = dir.join("a.rs");
        let ruta = a.display().to_string();
        // Las dos pestañas abren el archivo; la 1 escribe y guarda (su copia, ya limpia, se
        // queda: tiene el cursor y espera su diff), y la 2 escribe después.
        let mut s1 = State::default();
        let mut s2 = State::default();
        for s in [&mut s1, &mut s2] {
            s.rows(&d);
            s.pick(&d, 4);
            assert!(s.start_edit(&d, None));
        }
        s1.edit(&d, EditOp::Insert("!".into()));
        assert_eq!(s1.save_current(&d).unwrap(), Some(ruta.clone()));
        assert!(s1.edits.contains_key(&a) && s1.unsaved().is_empty());
        s2.edit(&d, EditOp::Insert("?".into()));
        let mut tabs = HashMap::from([(1, s1), (2, s2)]);
        // El ⌘S de la 2 choca con lo que guardó la 1.
        let q = ask_close(&tabs, &[1, 2]).unwrap();
        let r = answer(&mut tabs, &[1, 2], &q, Answer::Save, true);
        assert_eq!(r, Outcome::Ask(Question::Changed(ruta.clone())));
        // «Sobrescribir» escribe en la que tiene los cambios y no vuelve a preguntar.
        let q = Question::Changed(ruta.clone());
        assert_eq!(
            answer(&mut tabs, &[1, 2], &q, Answer::Overwrite, true),
            Outcome::Go
        );
        assert!(std::fs::read_to_string(&a).unwrap().contains("l6?\n"));
        assert!(tabs[&2].unsaved().is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn limpio_se_relee_si_el_disco_cambia_aunque_el_texto_sea_igual() {
        // El agente reescribe con el mismo texto: solo finales CRLF, sin salto final, o igual.
        let crlf = lineas(20).replace('\n', "\r\n");
        let sin_final = lineas(20).trim_end().to_string();
        for (n, (escrito, esperado)) in [
            (crlf.clone(), crlf.replace("l6\r\n", "l6x\r\n")),
            (sin_final.clone(), sin_final.replace("l6\n", "l6x\n")),
            (lineas(20), lineas(20).replace("l6\n", "l6x\n")),
        ]
        .into_iter()
        .enumerate()
        {
            let dir = carpeta(&format!("releer-{n}"), &[("a.rs", &lineas(20))]);
            let d = en(&dir, vec![file("a.rs", vec![bloque(5)])]);
            let a = dir.join("a.rs");
            let mut s = State::default();
            s.rows(&d);
            s.pick(&d, 4);
            assert!(s.start_edit(&d, None));
            std::thread::sleep(std::time::Duration::from_millis(20));
            std::fs::write(&a, &escrito).unwrap();
            let m = s.merge(Arc::new(d.clone()), 0);
            s.replace(Some(&d), &m);
            // El cursor sigue en su sitio (final de la línea 6) y ⌘S no ve un cambio fuera:
            // escribe sobre lo del agente sin deshacerlo.
            s.edit(&m, EditOp::Insert("x".into()));
            assert!(
                s.save_current(&m).unwrap().is_some(),
                "caso {n}: cambió fuera"
            );
            assert_eq!(std::fs::read_to_string(&a).unwrap(), esperado, "caso {n}");
            std::fs::remove_dir_all(&dir).ok();
        }
    }

    #[test]
    fn deshacer_hasta_limpio_vuelve_a_mezclar() {
        let dir = carpeta("deshacer-mezcla", &[("a.rs", &lineas(20))]);
        let d = en(&dir, vec![file("a.rs", vec![bloque(5)])]);
        let a = dir.join("a.rs");
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 4);
        assert!(s.start_edit(&d, None));
        s.edit(&d, EditOp::Insert("x".into()));
        assert!(!s.take_remerge());
        // El agente escribe mientras tiene cambios: el archivo se queda congelado.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&a, lineas(20).replace("l10\n", "del agente\n")).unwrap();
        let m = s.merge(Arc::new(d.clone()), 0);
        assert_eq!(s.edits[&a].buf.lines()[9], "l10");
        // ⌘Z hasta el principio: hay que volver a mezclar (una vez).
        s.edit(&m, EditOp::Undo);
        assert!(s.unsaved().is_empty());
        assert!(s.take_remerge());
        assert!(!s.take_remerge());
        // Moverse o rehacer no lo pide; volver a quedar limpio sí.
        s.edit(&m, EditOp::Left);
        assert!(!s.take_remerge());
        s.edit(&m, EditOp::Redo);
        assert!(!s.take_remerge());
        s.edit(&m, EditOp::Undo);
        assert!(s.take_remerge());
        // La mezcla relee el disco: se ve lo del agente y no queda nada sin guardar.
        let m = s.merge(Arc::new(d.clone()), 0);
        s.replace(Some(&d), &m);
        assert_eq!(s.edits[&a].buf.lines()[9], "del agente");
        assert!(s.unsaved().is_empty() && s.editing());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn no_se_edita_un_archivo_que_cambio_desde_el_diff() {
        let dir = carpeta("desfasado", &[("a.rs", &lineas(20))]);
        let d = en(&dir, vec![file("a.rs", vec![bloque(5)])]);
        let a = dir.join("a.rs");
        let mut s = State::default();
        s.rows(&d);
        // El agente mete una línea arriba después de la consulta: las filas se correrían.
        std::fs::write(&a, format!("nueva\n{}", lineas(20))).unwrap();
        s.pick(&d, 4);
        assert_eq!(s.try_edit(&d, None), Err(Refusal::Stale));
        assert!(!s.editing() && s.edits.is_empty());
        assert_eq!(refused(s.try_edit(&d, None)), Action::StaleEdit);
        // Cambiar una línea que el diff enseña, también.
        std::fs::write(&a, lineas(20).replace("l7\n", "otra\n")).unwrap();
        assert_eq!(s.try_edit(&d, None), Err(Refusal::Stale));
        // Un cambio fuera de lo que enseña no corre las filas: se edita.
        std::fs::write(&a, lineas(20).replace("l15\n", "otra\n")).unwrap();
        assert_eq!(s.try_edit(&d, None), Ok(()));
        assert!(s.editing());
        // Lo que no se puede editar sigue siendo `Cant`.
        s.stop_edit();
        s.pick(&d, 3);
        assert_eq!(refused(s.try_edit(&d, None)), Action::CantEdit);
        std::fs::remove_dir_all(&dir).ok();
    }

    // --- Selección de líneas al estilo de vim, copiar y alternar el foco ---

    /// Filas: 0 cabecera, 1 tramo (1..5), 2 «l5», 3 quitada «viejo», 4 añadida «l6», 5 «l7»,
    /// 6 «l8»; luego b.rs: 7 cabecera, 8 tramo, 9…
    fn para_copiar() -> Diff {
        diff(vec![
            file("a.rs", vec![bloque(5)]),
            file("b.rs", vec![bloque(5)]),
        ])
    }

    #[test]
    fn v_y_jk_eligen_lineas_enteras() {
        let d = para_copiar();
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 2);
        // Sin selección, j y k mueven como ↓ y ↑.
        s.jk(&d, 1);
        assert_eq!(s.selection(), (3, 3));
        s.jk(&d, -1);
        assert_eq!(s.selection(), (2, 2));
        // V la empieza en la fila elegida; j y k la amplían sin salir del archivo.
        s.visual();
        s.jk(&d, 2);
        assert_eq!(s.selection(), (2, 4));
        s.jk(&d, 10);
        assert_eq!(s.selection(), (2, 6));
        // Con V, también las flechas amplían.
        s.arrows(&d, -1);
        assert_eq!(s.selection(), (2, 5));
        // Con una de ⇧↓, j la amplía y ↓ la deshace, como siempre.
        s.pick(&d, 2);
        s.extend(&d, 1);
        s.jk(&d, 1);
        assert_eq!(s.selection(), (2, 4));
        s.arrows(&d, 1);
        assert_eq!(s.selection(), (5, 5));
    }

    #[test]
    fn y_copia_el_codigo_de_las_lineas_elegidas() {
        let d = para_copiar();
        let mut s = State::default();
        s.rows(&d);
        // Sin selección, la fila elegida.
        s.pick(&d, 4);
        assert_eq!(s.yank(&d), Some(("l6".to_string(), 1)));
        // Con selección: sin marcas ni números, quitadas incluidas, unidas con \n; y la
        // selección se deshace.
        s.pick(&d, 2);
        s.visual();
        s.jk(&d, 2);
        assert_eq!(s.yank(&d), Some(("l5\nviejo\nl6".to_string(), 3)));
        assert!(!s.has_selection());
        assert_eq!(s.selection(), (2, 2));
        // La cabecera y el tramo plegado no aportan texto.
        s.pick(&d, 0);
        s.visual();
        s.jk(&d, 2);
        assert_eq!(s.yank(&d), Some(("l5".to_string(), 1)));
        // Solo una cabecera: nada que copiar.
        s.pick(&d, 0);
        assert_eq!(s.yank(&d), None);
    }

    #[test]
    fn esc_quita_la_seleccion_antes_de_volver_a_la_terminal() {
        let d = para_copiar();
        let mut s = State {
            focus: true,
            full: true,
            ..Default::default()
        };
        s.rows(&d);
        s.pick(&d, 2);
        s.visual();
        s.jk(&d, 1);
        s.escape();
        assert!(!s.has_selection());
        assert!(s.focus && s.full);
        s.escape();
        assert!(!s.focus && !s.full);
    }

    #[test]
    fn arrastrar_y_mayus_clic_eligen_filas_enteras() {
        let d = para_copiar();
        let mut s = State::default();
        s.rows(&d);
        s.drag_select(&d, 2, 5);
        assert_eq!(s.selection(), (2, 5));
        s.drag_select(&d, 5, 3);
        assert_eq!(s.selection(), (3, 5));
        // No sale del archivo de donde empezó.
        s.drag_select(&d, 4, 9);
        assert_eq!(s.selection(), (4, 6));
        s.drag_select(&d, 4, 4);
        assert_eq!(s.selection(), (4, 4));
        assert!(!s.has_selection());
        // ⇧clic: desde la fila elegida.
        s.pick(&d, 2);
        s.extend_to(&d, 5);
        assert_eq!(s.selection(), (2, 5));
    }

    #[test]
    fn alternar_el_foco_entre_terminal_y_panel() {
        let mut s = State::default();
        s.toggle_focus();
        assert!(s.focus);
        s.full = true;
        // Vuelve a la terminal y, ampliado, a su hueco (como Esc).
        s.toggle_focus();
        assert!(!s.focus && !s.full);
    }

    /// Una pasada de egui con estos eventos: lo que devuelve `f` y los eventos que quedan.
    fn pasada<R>(
        events: Vec<egui::Event>,
        f: impl FnOnce(&egui::Ui) -> R,
    ) -> (R, Vec<egui::Event>, Vec<egui::OutputCommand>) {
        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            events,
            ..Default::default()
        };
        let mut f = Some(f);
        let mut out = None;
        let mut left = Vec::new();
        let mut full = ctx.run_ui(raw, |ui| {
            if let Some(f) = f.take() {
                out = Some(f(ui));
                left = ui.input(|i| i.events.clone());
            }
        });
        // Sin pintor: las texturas de la primera pasada no van a ninguna parte.
        full.textures_delta.clear();
        (out.unwrap(), left, full.platform_output.commands)
    }

    fn tecla(key: Key, modifiers: Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    fn copiado(cmds: &[egui::OutputCommand]) -> Option<&str> {
        cmds.iter().find_map(|c| match c {
            egui::OutputCommand::CopyText(t) => Some(t.as_str()),
            _ => None,
        })
    }

    #[test]
    fn y_y_cmd_c_copian_al_portapapeles_y_avisan() {
        let d = para_copiar();
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 2);
        let (a, _, cmds) = pasada(
            vec![
                tecla(Key::V, Modifiers::SHIFT),
                tecla(Key::J, Modifiers::NONE),
            ],
            |ui| keys(ui, &mut s, Some(&d)),
        );
        assert_eq!(a, Action::None);
        assert!(copiado(&cmds).is_none());
        assert_eq!(s.selection(), (2, 3));
        let (a, _, cmds) = pasada(vec![tecla(Key::Y, Modifiers::NONE)], |ui| {
            keys(ui, &mut s, Some(&d))
        });
        assert_eq!(a, Action::Copied(2));
        assert_eq!(copiado(&cmds), Some("l5\nviejo"));
        assert!(!s.has_selection());
        // ⌘C llega ya traducido (`clip::translate`) y no sigue hacia la terminal.
        s.pick(&d, 4);
        let (a, left, cmds) = pasada(vec![egui::Event::Copy], |ui| keys(ui, &mut s, Some(&d)));
        assert_eq!(a, Action::Copied(1));
        assert_eq!(copiado(&cmds), Some("l6"));
        assert!(left.is_empty());
        // Esc con selección la quita y el panel sigue con el teclado.
        s.focus = true;
        s.visual();
        s.jk(&d, 1);
        let _ = pasada(vec![tecla(Key::Escape, Modifiers::NONE)], |ui| {
            keys(ui, &mut s, Some(&d))
        });
        assert!(s.focus && !s.has_selection());
    }

    #[test]
    fn pegar_editando_escribe_en_el_cursor_y_no_sigue() {
        let dir = carpeta("pegar", &[("a.rs", &lineas(20))]);
        let d = en(&dir, vec![file("a.rs", vec![bloque(5)])]);
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 4);
        assert!(s.start_edit(&d, Some(2)));
        let (_, left, _) = pasada(vec![egui::Event::Paste("A\r\nB".into())], |ui| {
            edit_keys(ui, &mut s, &d)
        });
        // Nada queda para la terminal.
        assert!(left.is_empty());
        let r = s.rows(&d).to_vec();
        assert_eq!(s.row_text(&d, r[4]).as_deref(), Some("l6A"));
        assert_eq!(s.row_text(&d, r[5]).as_deref(), Some("B"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cmd_c_y_cmd_x_editando_toman_la_linea_del_cursor() {
        let dir = carpeta("cortar", &[("a.rs", &lineas(20))]);
        let d = en(&dir, vec![file("a.rs", vec![bloque(5)])]);
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 4);
        assert!(s.start_edit(&d, Some(1)));
        let (a, left, cmds) = pasada(vec![egui::Event::Copy], |ui| edit_keys(ui, &mut s, &d));
        assert!(left.is_empty());
        assert_eq!(a, Action::Copied(1));
        assert_eq!(copiado(&cmds), Some("l6\n"));
        assert!(!s.has_unsaved());
        let (a, left, cmds) = pasada(vec![egui::Event::Cut], |ui| edit_keys(ui, &mut s, &d));
        assert_eq!(a, Action::Copied(1));
        assert!(left.is_empty());
        assert_eq!(copiado(&cmds), Some("l6\n"));
        assert!(s.has_unsaved());
        // La línea 6 ya no está: tras la 5 va la 7.
        let textos: Vec<String> = s
            .rows(&d)
            .to_vec()
            .into_iter()
            .filter_map(|r| s.row_text(&d, r))
            .collect();
        assert!(!textos.contains(&"l6".to_string()));
        // Un pegado sin texto (una imagen) tampoco sigue hacia la terminal.
        let img = egui::Event::PasteImage(Arc::new(egui::ColorImage::filled(
            [1, 1],
            Color32::TRANSPARENT,
        )));
        let (a, left, _) = pasada(vec![img], |ui| edit_keys(ui, &mut s, &d));
        assert!(left.is_empty());
        assert_eq!(a, Action::NoText);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn y_copia_la_linea_entera_aunque_se_vea_cortada() {
        let largo = "é".repeat(diff::MAX_LINE_CHARS + 300);
        let mut texto = lineas(20);
        texto = texto.replace("l6\n", &format!("{largo}\n"));
        let dir = carpeta("larga", &[("a.rs", &texto)]);
        let mut b = bloque(5);
        b.lines[2].text = diff::cut(&largo);
        let d = en(&dir, vec![file("a.rs", vec![b])]);
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 4);
        assert_eq!(s.yank(&d), Some((largo.clone(), 1)));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn una_seleccion_de_una_fila_no_cuenta() {
        let d = para_copiar();
        let mut s = State {
            focus: true,
            ..Default::default()
        };
        s.rows(&d);
        s.pick(&d, 2);
        s.visual();
        assert!(!s.has_selection());
        // Esc no se gasta en quitar algo que no se ve: vuelve a la terminal.
        s.escape();
        assert!(!s.focus);
    }

    #[test]
    fn mayus_clic_amplia_desde_la_elegida() {
        let d = para_copiar();
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 2);
        s.shift_click(&d, 5);
        assert_eq!(s.selection(), (2, 5));
        // Otro ⇧clic mueve el extremo, no el ancla.
        s.shift_click(&d, 3);
        assert_eq!(s.selection(), (2, 3));
        // Editando no elige nada.
        let dir = carpeta("mayus", &[("a.rs", &lineas(20))]);
        let d = en(&dir, vec![file("a.rs", vec![bloque(5)])]);
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, 4);
        assert!(s.start_edit(&d, None));
        s.shift_click(&d, 6);
        assert!(!s.has_selection());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn el_arrastre_se_reancla_con_un_diff_nuevo() {
        let d = para_copiar();
        let mut s = State::default();
        s.rows(&d);
        s.drag = Some(5);
        // Llega un diff con un archivo delante: las filas de a.rs bajan.
        let nuevo = diff(vec![
            file("0.rs", vec![bloque(5)]),
            file("a.rs", vec![bloque(5)]),
            file("b.rs", vec![bloque(5)]),
        ]);
        s.replace(Some(&d), &nuevo);
        let k = s.drag.expect("sigue el arrastre");
        assert_eq!(
            s.rows(&nuevo)[k],
            Row::Line {
                file: 1,
                hunk: 0,
                line: 3
            }
        );
        // Al pasar la pestaña al fondo se olvida.
        s.park(&nuevo);
        assert_eq!(s.drag, None);
        s.drag = Some(1);
        s.shed();
        assert_eq!(s.drag, None);
    }

    #[test]
    fn arrastrar_fuera_de_la_lista_desplaza() {
        // Por encima o por debajo de la lista, la desplaza hacia ese lado; dentro, nada.
        let body = Rect::from_min_max(Pos2::new(0.0, 100.0), Pos2::new(300.0, 400.0));
        assert!(drag_scroll(body, Pos2::new(10.0, 90.0), 0.016) < 0.0);
        assert!(drag_scroll(body, Pos2::new(10.0, 420.0), 0.016) > 0.0);
        assert_eq!(drag_scroll(body, Pos2::new(10.0, 200.0), 0.016), 0.0);
        // Cuanto más lejos, más deprisa (con tope).
        let cerca = drag_scroll(body, Pos2::new(10.0, 410.0), 0.016);
        let lejos = drag_scroll(body, Pos2::new(10.0, 600.0), 0.016);
        assert!(lejos > cerca);
        assert!(drag_scroll(body, Pos2::new(10.0, 5000.0), 0.016) <= 40.0);
    }

    #[test]
    fn cmd_e_abre_y_pasa_el_teclado_de_un_lado_a_otro() {
        let ctx = egui::Context::default();
        // Lo que pide `hand_off` vale para la pasada siguiente (en ella el panel usa
        // `keys_id`; aquí no hay pasada que lo use y egui lo soltaría al acabarla).
        let enfocado = |ctx: &egui::Context| ctx.memory(|m| m.focused());
        let mut full = ctx.run_ui(egui::RawInput::default(), |_| {});
        full.textures_delta.clear();
        let mut tabs: HashMap<u64, State> = HashMap::new();
        // Como en la app, después de alguna pasada.
        assert_eq!(enfocado(&ctx), None);
        // Cerrado: lo abre con el teclado (y el foco de egui, que tenía la terminal).
        assert!(hand_off(&mut tabs, 7, &ctx));
        assert!(tabs[&7].focus);
        assert_eq!(enfocado(&ctx), Some(keys_id()));
        // Abierto y con el teclado: vuelve a la terminal; ampliado, a su hueco.
        tabs.get_mut(&7).unwrap().full = true;
        assert!(!hand_off(&mut tabs, 7, &ctx));
        assert!(!tabs[&7].focus && !tabs[&7].full);
        assert_eq!(enfocado(&ctx), None);
        // Abierto sin el teclado: se lo da, sin cerrarlo.
        assert!(hand_off(&mut tabs, 7, &ctx));
        assert!(tabs.contains_key(&7) && tabs[&7].focus);
    }

    #[test]
    fn y_copia_entera_una_quitada_larga_de_un_renombrado() {
        let dir = carpeta("renombrado", &[]);
        let git = |args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?} falló");
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["config", "commit.gpgsign", "false"]);
        let largo = "é".repeat(diff::MAX_LINE_CHARS + 300);
        std::fs::write(dir.join("viejo.txt"), format!("uno\n{largo}\ntres\n")).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "x"]);
        git(&["mv", "viejo.txt", "nuevo.txt"]);
        std::fs::write(dir.join("nuevo.txt"), "uno\ndos\ntres\n").unwrap();
        // El diff de un renombrado con la línea 2 cambiada (como lo da `load`).
        let mut f = file(
            "nuevo.txt",
            vec![Hunk {
                old_start: 1,
                new_start: 1,
                new_len: 3,
                context: String::new(),
                lines: vec![
                    ln(Kind::Context, Some(1), Some(1), "uno"),
                    ln(Kind::Removed, Some(2), None, &diff::cut(&largo)),
                    ln(Kind::Added, None, Some(2), "dos"),
                    ln(Kind::Context, Some(3), Some(3), "tres"),
                ],
            }],
        );
        f.status = Status::Renamed {
            from: "viejo.txt".into(),
        };
        let d = en(&dir, vec![f.clone()]);
        let mut s = State::default();
        let k = s
            .rows(&d)
            .iter()
            .position(|r| matches!(r, Row::Line { line: 1, .. }))
            .unwrap();
        s.pick(&d, k);
        assert_eq!(s.yank(&d), Some((largo.clone(), 1)));
        // Un archivo pesado no se lee de HEAD: se copia lo que se ve.
        f.heavy = true;
        let d = en(&dir, vec![f]);
        let mut s = State::default();
        s.rows(&d);
        s.pick(&d, k);
        assert_eq!(s.yank(&d), Some((diff::cut(&largo), 1)));
        std::fs::remove_dir_all(&dir).ok();
    }
}
