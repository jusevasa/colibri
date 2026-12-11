//! Modelo de la vista del panel de revisión: aplana un `Diff` en filas de alto fijo
//! (cabeceras, tramos sin cambios, líneas), con plegado, tramos desplegables, navegación
//! y un ancla que sobrevive a un diff nuevo; y `show`, que lo dibuja.

use crate::config::Palette;
use crate::diff::{self, Diff, File, Hunk, Kind, Loaded, Stage, Status};
use crate::highlight::Span;
use crate::i18n;
use egui::{Align2, Color32, FontFamily, FontId, Key, Modifiers, Pos2, Rect, Sense, Stroke, Vec2};
use std::collections::{HashMap, HashSet};
use std::path::Path;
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
        Row::Gap { file, .. } | Row::Shown { file, .. } | Row::Line { file, .. } => file,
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

    pub fn rows(&mut self, diff: &Diff) -> &[Row] {
        if !self.valid {
            self.rows = self.build(diff);
            self.valid = true;
            if self.sel >= self.rows.len() {
                self.sel = self.rows.len().saturating_sub(1);
            }
            if self.mark.is_some_and(|m| m >= self.rows.len()) {
                self.mark = None;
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
        self.mark = None;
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
        }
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
        self.mark = None;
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
        self.mark = None;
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
        self.mark = None;
        let len = self.rows(diff).len();
        let last = len.saturating_sub(1) as isize;
        self.sel = (self.sel as isize + delta).clamp(0, last) as usize;
    }

    /// Elige la fila `k` sola (clic, guion): deshace la selección de varias líneas.
    pub fn pick(&mut self, diff: &Diff, k: usize) {
        self.mark = None;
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
        self.mark = None;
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
            Row::Binary(_) | Row::Unread(_) | Row::Line { .. } => return,
        }
        self.valid = false;
    }

    /// Texto de la línea `new` (1 = primera) del archivo en el disco; el archivo se lee una vez,
    /// y no si pasa de `MAX_FILE` (pudo crecer después de `load`): se queda en blanco.
    pub fn gap_text(&mut self, diff: &Diff, file: usize, new: u32) -> String {
        let path = &diff.files[file].path;
        let lines = self.texts.entry(path.clone()).or_insert_with(|| {
            let full = diff.root.join(path);
            if std::fs::metadata(&full).map_or(true, |m| m.len() > crate::diff::MAX_FILE) {
                return Vec::new();
            }
            std::fs::read(full)
                .map(|b| {
                    String::from_utf8_lossy(&b)
                        .lines()
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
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
    let (file_up, file_down, ext_up, ext_down, up, down, next, prev, enter, esc, stage, comment) =
        ui.input_mut(|i| {
            // Primero con ⌘ y con ⇧: el patrón sin modificadores no mira ⇧ y se las llevaría.
            let file_up = i.consume_key(cmd, Key::ArrowUp);
            let file_down = i.consume_key(cmd, Key::ArrowDown);
            let ext_up = i.count_and_consume_key(shift, Key::ArrowUp);
            let ext_down = i.count_and_consume_key(shift, Key::ArrowDown);
            (
                file_up,
                file_down,
                ext_up,
                ext_down,
                i.count_and_consume_key(none, Key::ArrowUp),
                i.count_and_consume_key(none, Key::ArrowDown),
                i.count_and_consume_key(none, Key::N),
                i.count_and_consume_key(none, Key::P),
                i.consume_key(none, Key::Enter),
                i.consume_key(none, Key::Escape),
                i.consume_key(none, Key::S),
                i.consume_key(none, Key::C),
            )
        });
    if esc {
        // Devuelve el teclado a la terminal; ampliado, además la vuelve a enseñar.
        state.focus = false;
        state.full = false;
    }
    let Some(d) = diff else {
        return Action::None;
    };
    let before = state.sel;
    if file_up {
        state.next_file(d, false);
    }
    if file_down {
        state.next_file(d, true);
    }
    if up + down > 0 {
        state.step(d, down as isize - up as isize);
    }
    if ext_up + ext_down > 0 {
        state.extend(d, ext_down as isize - ext_up as isize);
    }
    for _ in 0..next {
        state.next_change(d, true);
    }
    for _ in 0..prev {
        state.next_change(d, false);
    }
    if enter {
        state.toggle(d);
    }
    if state.sel != before || enter {
        state.follow = true;
        state.wheel = false;
    }
    if comment && !state.rows(d).is_empty() {
        return Action::OpenComment;
    }
    match state.stage_op(d).filter(|_| stage) {
        Some(op) => Action::Stage(op),
        None => Action::None,
    }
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
    let key_action = if active {
        keys(ui, state, diff)
    } else {
        Action::None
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
                let (rect, resp) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), Sense::click());
                if resp.clicked() {
                    clicked = Some(k);
                }
                let selected = lit && (sel_lo..=sel_hi).contains(&k);
                draw_row(ui, pal, state, d, row, rect, selected, font, &bold, cw, t);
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
    if let Some(k) = clicked {
        state.pick(d, k);
        state.wheel = false;
        if let Some(&row) = state.rows(d).get(k)
            && matches!(row, Row::File(_) | Row::Gap { .. } | Row::Big(_))
        {
            state.toggle(d);
        }
        ui.ctx().request_repaint();
    }
    result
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
) {
    let p = ui.painter();
    let cy = rect.center().y;
    let x0 = rect.left() + 10.0;
    // Columnas de las líneas: número (5 cifras), signo y texto.
    let num_r = x0 + 5.0 * cw;
    let sign_x = num_r + cw;
    let text_x = sign_x + 2.0 * cw;
    let text_w = rect.right() - 8.0 - text_x;
    let dot_font = FontId::proportional((font.size * 0.55).round());
    let line = |num: Option<u32>,
                sign: &str,
                text: &str,
                color: Option<Color32>,
                staged: bool,
                spans: &[Span]| {
        if let Some(c) = color {
            p.rect_filled(rect, 0.0, c.gamma_multiply(0.12));
        }
        if selected {
            p.rect_filled(rect, 0.0, pal.selection);
        }
        if let Some(c) = color {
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
        let mut job = colored(text, spans, font, pal);
        job.wrap = egui::text::TextWrapping::truncate_at_width(text_w.max(1.0));
        let g = ui.ctx().fonts_mut(|f| f.layout_job(job));
        p.galley(Pos2::new(text_x, cy - g.size().y / 2.0), g, pal.fg);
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
            // Las quitadas, del lado viejo; las demás, del nuevo.
            let spans = f.hl.as_ref().and_then(|hl| match (l.kind, l.old, l.new) {
                (Kind::Removed, Some(n), _) => hl.old.get((n as usize).checked_sub(1)?),
                (_, _, Some(n)) => hl.new.get((n as usize).checked_sub(1)?),
                _ => None,
            });
            line(
                l.new,
                sign,
                &l.text,
                color,
                staged,
                spans.map_or(&[], Vec::as_slice),
            );
        }
        Row::Shown { file, new } => {
            let text = state.gap_text(d, file, new);
            let spans = d.files[file]
                .hl
                .as_ref()
                .and_then(|hl| hl.new.get((new as usize).checked_sub(1)?));
            line(
                Some(new),
                "",
                &text,
                None,
                false,
                spans.map_or(&[], Vec::as_slice),
            );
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
}
