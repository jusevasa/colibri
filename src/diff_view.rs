//! Modelo de la vista del panel de revisión: aplana un `Diff` en filas de alto fijo
//! (cabeceras, tramos sin cambios, líneas), con plegado, tramos desplegables, navegación
//! y un ancla que sobrevive a un diff nuevo. Aquí no se dibuja nada.

use crate::diff::{Diff, File, Hunk, Kind, Status};
use std::collections::{HashMap, HashSet};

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
}

#[derive(Default)]
pub struct State {
    pub folded: HashSet<String>,
    pub opened: HashSet<(String, u32)>,
    pub shown_big: HashSet<String>,
    pub sel: usize,
    pub focus: bool,
    pub full: bool,
    rows: Vec<Row>,
    valid: bool,
    texts: HashMap<String, Vec<String>>,
}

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

fn row_file(row: Row) -> usize {
    match row {
        Row::File(i) | Row::Big(i) | Row::Binary(i) => i,
        Row::Gap { file, .. } | Row::Shown { file, .. } | Row::Line { file, .. } => file,
    }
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
        }
        &self.rows
    }

    /// (ruta, línea nueva) de la fila elegida; la línea es 0 en cabeceras y filas sin número.
    pub fn anchor(&self, diff: &Diff) -> Option<(String, u32)> {
        let row = *self.rows.get(self.sel)?;
        let path = diff.files.get(row_file(row))?.path.clone();
        Some((path, row_new(diff, row).unwrap_or(0)))
    }

    pub fn restore(&mut self, diff: &Diff, anchor: (String, u32)) {
        let (path, new) = anchor;
        self.rows(diff);
        let Some(fi) = diff.files.iter().position(|f| f.path == path) else {
            self.sel = self.sel.min(self.rows.len().saturating_sub(1));
            return;
        };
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
        if let Some(k) = best {
            self.sel = k;
        }
    }

    pub fn next_change(&mut self, diff: &Diff, forward: bool) {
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
        let len = self.rows(diff).len();
        let last = len.saturating_sub(1) as isize;
        self.sel = (self.sel as isize + delta).clamp(0, last) as usize;
    }

    /// Enter/clic sobre la fila elegida: pliega el archivo, abre o cierra un tramo,
    /// muestra un diff grande.
    pub fn toggle(&mut self, diff: &Diff) {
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
            Row::Binary(_) | Row::Line { .. } => return,
        }
        self.valid = false;
    }

    /// Texto de la línea `new` (1 = primera) del archivo en el disco; el archivo se lee una vez.
    pub fn gap_text(&mut self, diff: &Diff, file: usize, new: u32) -> String {
        let path = &diff.files[file].path;
        let lines = self.texts.entry(path.clone()).or_insert_with(|| {
            std::fs::read(diff.root.join(path))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::Line;
    use std::path::PathBuf;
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
            added: 0,
            removed: 0,
            hunks,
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
}
