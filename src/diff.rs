//! Datos del panel de revisión de cambios: el diff de la carpeta contra `HEAD` (o contra el
//! árbol vacío si el repo aún no tiene commits) más los archivos sin seguir, leídos con el
//! `git` del sistema. Aquí solo hay datos: ni dibujo ni estado de la interfaz.

use crate::highlight;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Por encima de este número de líneas cambiadas, un archivo se marca como grande.
pub const BIG_LINES: usize = 3_000;
/// Tope de 1 MB por archivo: un sin seguir más grande no se lee, un diff cuyas líneas pasan de
/// esto sale plegado como grande y los tramos sin cambios de un archivo más grande no se abren.
pub const MAX_FILE: u64 = 1 << 20;
/// Topes de los archivos sin seguir que se leen en cada consulta: una carpeta como
/// `node_modules/` o `.venv/` sin ignorar haría leer decenas de miles de archivos cada 3 s y
/// tenerlos en memoria. Pasado cualquiera de los dos, los demás se listan sin leerlos.
pub const MAX_UNTRACKED_FILES: usize = 2_000;
pub const MAX_UNTRACKED_BYTES: u64 = 8 << 20;
/// Una línea más larga se corta aquí (con «…» al final): un JSON minificado de una sola
/// línea no debe llegar entero al dibujo.
pub const MAX_LINE_CHARS: usize = 2_000;
/// Hash del árbol vacío: la base cuando el repo aún no tiene commits.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
/// Un NUL en estos primeros bytes delata un archivo binario.
const BINARY_SNIFF: usize = 8 * 1024;
/// Un lado (nuevo o viejo) con más texto que esto no se resalta: un archivo minificado de una
/// sola línea costaría mucho y casi no se vería (las líneas se cortan a `MAX_LINE_CHARS`).
const MAX_HIGHLIGHT: usize = 512 * 1024;
/// Hilos que resaltan a la vez, como mucho.
const HIGHLIGHT_THREADS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Context,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub kind: Kind,
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hunk {
    pub old_start: u32,
    pub new_start: u32,
    pub new_len: u32,
    /// Texto tras el segundo `@@`, recortado (suele ser la función en la que cae el bloque).
    pub context: String,
    pub lines: Vec<Line>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Modified,
    Added,
    Deleted,
    Renamed { from: String },
    Untracked,
}

#[derive(Clone, Debug, PartialEq)]
pub struct File {
    /// Ruta relativa a la raíz del repo.
    pub path: String,
    pub status: Status,
    pub binary: bool,
    pub big: bool,
    /// Sin seguir y sin leer: más de `MAX_FILE`, fuera de los topes de los sin seguir o un
    /// enlace simbólico (no se sigue). Se lista, pero no hay nada que mostrar.
    pub unread: bool,
    /// En el disco pasa de `MAX_FILE`: sus tramos sin cambios no se abren (habría que leerlo
    /// entero en el hilo de la interfaz).
    pub heavy: bool,
    pub added: usize,
    pub removed: usize,
    pub hunks: Vec<Hunk>,
    /// Lo que hay en el índice (vacío en los sin seguir).
    pub index: Index,
    /// Sin fusionar (un conflicto de `merge`, `rebase`, `stash pop`…): el índice tiene sus
    /// etapas y no un contenido, así que ni marcas ni `s` (que lo resolvería en silencio).
    pub conflict: bool,
    /// Resaltado de sintaxis (`highlight`); None = texto plano.
    pub hl: Option<Arc<Highlights>>,
}

/// Tramos resaltados de un archivo, por línea: `new[n - 1]` es la línea nueva n (del archivo
/// entero en el disco: sirve a las añadidas, al contexto y a los tramos que se abren) y
/// `old[n - 1]` la vieja n (de `HEAD`; vacío si no hay quitadas). Un lado que no se resaltó
/// queda vacío; se lee siempre con `get`.
#[derive(Debug, PartialEq, Eq)]
pub struct Highlights {
    pub new: highlight::Spans,
    pub old: highlight::Spans,
    /// Hash de la ruta y de los dos textos: si en el diff siguiente da lo mismo, se reutiliza
    /// este `Arc` sin volver a resaltar.
    key: u64,
}

/// Un bloque de un diff -U0, crudo: su cabecera `@@` y sus líneas, tal como las dio git.
#[derive(Clone, Debug, PartialEq)]
pub struct RawHunk {
    pub old_start: u32,
    pub old_len: u32,
    pub new_start: u32,
    pub new_len: u32,
    /// Cabecera `@@` y líneas, con sus finales de línea (`\r` incluido) y las marcas
    /// «\ No newline at end of file»: se devuelve a `git apply` tal cual.
    pub text: String,
}

/// Lo del índice de un archivo seguido.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Index {
    /// Cabecera (de `diff --git` al primer `@@`) y bloques del diff índice → árbol de trabajo.
    /// Cabecera vacía: el archivo no sale en ese diff.
    pub unstaged_header: String,
    pub unstaged: Vec<RawHunk>,
    /// Lo mismo del diff `HEAD` → índice (o árbol vacío → índice, sin commits).
    pub staged_header: String,
    pub staged: Vec<RawHunk>,
    /// Solo en un renombrado: cabecera de la ruta vieja en el diff `HEAD` → índice (sin
    /// emparejar renombres). No vacía: el índice ya la tiene borrada.
    pub from_staged_header: String,
}

/// Cuánto de un bloque o de un archivo está preparado.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    None,
    Partial,
    Full,
}

impl Stage {
    /// De una serie de «preparada sí/no»: ninguna, unas sí y otras no, o todas.
    fn of(marks: impl Iterator<Item = bool>) -> Stage {
        let (mut yes, mut no) = (false, false);
        for m in marks {
            if m {
                yes = true;
            } else {
                no = true;
            }
        }
        match (yes, no) {
            (true, false) => Stage::Full,
            (true, true) => Stage::Partial,
            _ => Stage::None,
        }
    }
}

/// ¿El rango `[start, start+len)` de un lado de un bloque toca el de otro? Un lado con
/// `len` 0 es un punto entre la línea `start` y la siguiente: cuenta si cae dentro del otro
/// rango, extremos incluidos.
fn overlaps(a_start: u32, a_len: u32, b_start: u32, b_len: u32) -> bool {
    let span = |s: u32, l: u32| {
        if l == 0 { (s, s + 1) } else { (s, s + l - 1) }
    };
    let (a0, a1) = span(a_start, a_len);
    let (b0, b1) = span(b_start, b_len);
    a0 <= b1 && b0 <= a1
}

/// ¿Línea `n` dentro de alguno de los rangos (no vacíos) que dan los bloques?
fn in_ranges(n: u32, mut ranges: impl Iterator<Item = (u32, u32)>) -> bool {
    ranges.any(|(start, len)| len > 0 && (start..start + len).contains(&n))
}

impl File {
    /// ¿La línea `line` del bloque `hunk` (del diff que se ve) está en el índice? Añadida:
    /// sí si el diff índice → árbol no la añade. Quitada: sí si el diff `HEAD` → índice la
    /// quita. Contexto, sin seguir o fuera de rango: no.
    pub fn line_staged(&self, hunk: usize, line: usize) -> bool {
        if self.status == Status::Untracked || self.conflict {
            return false;
        }
        let Some(l) = self.hunks.get(hunk).and_then(|h| h.lines.get(line)) else {
            return false;
        };
        let ix = &self.index;
        match (l.kind, l.old, l.new) {
            (Kind::Added, _, Some(n)) => {
                !in_ranges(n, ix.unstaged.iter().map(|r| (r.new_start, r.new_len)))
            }
            // Sin emparejar renombres, el diff crudo no tiene las líneas viejas de un
            // renombrado: están quitadas si el índice ya borró la ruta vieja.
            (Kind::Removed, Some(_), _) if matches!(self.status, Status::Renamed { .. }) => {
                !ix.from_staged_header.is_empty()
            }
            (Kind::Removed, Some(m), _) => {
                in_ranges(m, ix.staged.iter().map(|r| (r.old_start, r.old_len)))
            }
            _ => false,
        }
    }

    /// Las marcas de las líneas cambiadas de un bloque.
    fn hunk_marks(&self, hunk: usize) -> impl Iterator<Item = bool> + '_ {
        let lines = self.hunks.get(hunk).map_or(&[][..], |h| &h.lines[..]);
        lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.kind != Kind::Context)
            .map(move |(i, _)| self.line_staged(hunk, i))
    }

    /// «preparado» si lo están todas sus líneas cambiadas, «parcial» si unas sí y otras no.
    pub fn hunk_stage(&self, hunk: usize) -> Stage {
        Stage::of(self.hunk_marks(hunk))
    }

    /// Lo mismo sobre todas las líneas cambiadas del archivo. Sin líneas que mirar (binario,
    /// renombrado sin cambios, cambio de modo), según en qué diffs sale el archivo.
    pub fn stage(&self) -> Stage {
        if self.status == Status::Untracked || self.conflict {
            return Stage::None;
        }
        let has_lines = self
            .hunks
            .iter()
            .any(|h| h.lines.iter().any(|l| l.kind != Kind::Context));
        if has_lines {
            return Stage::of((0..self.hunks.len()).flat_map(|h| self.hunk_marks(h)));
        }
        let ix = &self.index;
        match (ix.staged_header.is_empty(), ix.unstaged_header.is_empty()) {
            (false, true) => Stage::Full,
            (false, false) => Stage::Partial,
            _ => Stage::None,
        }
    }

    /// Rango viejo (`HEAD`) de un bloque del diff que se ve: inicio y número de líneas.
    fn old_range(&self, hunk: usize) -> (u32, u32) {
        let h = &self.hunks[hunk];
        let len = h.lines.iter().filter(|l| l.kind != Kind::Added).count() as u32;
        (h.old_start, len)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Diff {
    pub root: PathBuf,
    pub files: Vec<File>,
}

impl Diff {
    /// Archivos, líneas añadidas y líneas quitadas.
    pub fn totals(&self) -> (usize, usize, usize) {
        let added = self.files.iter().map(|f| f.added).sum();
        let removed = self.files.iter().map(|f| f.removed).sum();
        (self.files.len(), added, removed)
    }
}

/// Desescapa una ruta entre comillas dobles de git (`\"`, `\\`, `\t`, `\n` y octales `\ooo`).
fn unquote(s: &str) -> String {
    let inner = s
        .strip_prefix('"')
        .and_then(|r| r.strip_suffix('"'))
        .unwrap_or(s);
    let b = inner.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' || i + 1 >= b.len() {
            out.push(b[i]);
            i += 1;
            continue;
        }
        i += 1;
        match b[i] {
            b'"' => out.push(b'"'),
            b'\\' => out.push(b'\\'),
            b't' => out.push(b'\t'),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b'0'..=b'7' => {
                let mut v = 0u32;
                let mut n = 0;
                while n < 3 && i < b.len() && (b'0'..=b'7').contains(&b[i]) {
                    v = v * 8 + (b[i] - b'0') as u32;
                    i += 1;
                    n += 1;
                }
                out.push(v as u8);
                continue;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Ruta de una línea `---`/`+++`/`rename`, sin comillas ni el prefijo `a/` o `b/`.
/// `None` para `/dev/null`.
fn header_path(s: &str, prefix: bool) -> Option<String> {
    if s == "/dev/null" {
        return None;
    }
    let p = if s.starts_with('"') {
        unquote(s)
    } else {
        // Con espacios en la ruta git añade un tabulador al final.
        s.trim_end_matches('\t').to_string()
    };
    if prefix {
        Some(
            p.strip_prefix("a/")
                .or(p.strip_prefix("b/"))
                .unwrap_or(&p)
                .to_string(),
        )
    } else {
        Some(p)
    }
}

/// Ruta de respaldo a partir de `diff --git a/X b/X` (cambios de modo sin `+++`).
fn guess_path(rest: &str) -> String {
    if rest.starts_with('"') || rest.len() < 5 || rest.len().is_multiple_of(2) {
        return String::new();
    }
    let n = (rest.len() - 5) / 2;
    rest.get(2..2 + n).unwrap_or("").to_string()
}

fn parse_range(s: &str) -> (u32, u32) {
    let s = s.trim_start_matches(['-', '+']);
    match s.split_once(',') {
        Some((a, b)) => (a.parse().unwrap_or(0), b.parse().unwrap_or(0)),
        None => (s.parse().unwrap_or(0), 1),
    }
}

/// Lee `@@ -a,b +c,d @@ contexto`.
fn parse_hunk_header(line: &str) -> Option<Hunk> {
    let rest = line.strip_prefix("@@ ")?;
    let (ranges, context) = rest.split_once(" @@")?;
    let (old, new) = ranges.split_once(' ')?;
    let (old_start, _) = parse_range(old);
    let (new_start, new_len) = parse_range(new);
    Some(Hunk {
        old_start,
        new_start,
        new_len,
        context: context.trim().to_string(),
        lines: Vec::new(),
    })
}

/// Cierra un archivo del diff: `bytes` es lo que suman sus líneas (antes de recortarlas).
fn finish(mut f: File, bytes: u64, out: &mut Vec<File>) {
    f.big = f.added + f.removed > BIG_LINES || bytes > MAX_FILE;
    out.push(f);
}

/// La línea `n` (desde 1) del lado viejo de `f` tal como está en HEAD (con su nombre de
/// antes si se renombró), entera: para copiar una línea quitada que el diff enseña cortada
/// (`cut`). Solo se pide al copiar una así, en el hilo de la interfaz: nada si el archivo es
/// pesado o en HEAD pasa de `MAX_FILE`, y nunca se leen más de `MAX_FILE` bytes.
pub fn head_line(root: &Path, f: &File, n: u32) -> Option<String> {
    use std::io::Read;
    if f.heavy {
        return None;
    }
    let from = match &f.status {
        Status::Renamed { from } => from,
        _ => &f.path,
    };
    let spec = format!("HEAD:{from}");
    let size = git(root, &["cat-file", "-s", &spec])?;
    let size: u64 = String::from_utf8_lossy(&size).trim().parse().ok()?;
    if size > MAX_FILE {
        return None;
    }
    let mut child = Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(root)
        .args(["cat-file", "blob", &spec])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = Vec::new();
    let read = child
        .stdout
        .take()
        .map(|o| o.take(MAX_FILE).read_to_end(&mut out));
    // Llegó al tope sin acabar (el archivo creció entre las dos llamadas): no se espera al
    // resto.
    if out.len() as u64 >= MAX_FILE {
        let _ = child.kill();
    }
    let ok = child.wait().ok()?.success();
    read?.ok()?;
    if !ok {
        return None;
    }
    let text = String::from_utf8_lossy(&out);
    let line = text.lines().nth((n as usize).checked_sub(1)?)?;
    Some(line.trim_end_matches('\r').to_string())
}

/// El texto de una línea, cortado a `MAX_LINE_CHARS` caracteres con «…» al final.
pub fn cut(s: &str) -> String {
    match s.char_indices().nth(MAX_LINE_CHARS) {
        Some((i, _)) => format!("{}\u{2026}", &s[..i]),
        None => s.to_string(),
    }
}

fn blank(path: String) -> File {
    File {
        path,
        status: Status::Modified,
        binary: false,
        big: false,
        unread: false,
        heavy: false,
        added: 0,
        removed: 0,
        hunks: Vec::new(),
        index: Index::default(),
        conflict: false,
        hl: None,
    }
}

/// Interpreta la salida de `git diff -U3`.
pub fn parse(text: &str) -> Vec<File> {
    let mut files = Vec::new();
    let mut cur: Option<File> = None;
    let mut old_path: Option<String> = None;
    let mut in_hunk = false;
    let (mut old_n, mut new_n) = (0u32, 0u32);
    let mut bytes = 0u64;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(f) = cur.take() {
                finish(f, bytes, &mut files);
            }
            bytes = 0;
            cur = Some(blank(guess_path(rest)));
            old_path = None;
            in_hunk = false;
            continue;
        }
        let Some(f) = cur.as_mut() else { continue };
        if in_hunk && !line.starts_with("@@ ") {
            let (kind, body) = match line.as_bytes().first() {
                Some(b'+') => (Kind::Added, &line[1..]),
                Some(b'-') => (Kind::Removed, &line[1..]),
                Some(b' ') => (Kind::Context, &line[1..]),
                Some(b'\\') => continue,
                None => (Kind::Context, ""),
                Some(_) => continue,
            };
            let (old, new) = match kind {
                Kind::Context => (Some(old_n), Some(new_n)),
                Kind::Added => (None, Some(new_n)),
                Kind::Removed => (Some(old_n), None),
            };
            if old.is_some() {
                old_n += 1;
            }
            if new.is_some() {
                new_n += 1;
            }
            match kind {
                Kind::Added => f.added += 1,
                Kind::Removed => f.removed += 1,
                Kind::Context => {}
            }
            bytes += body.len() as u64;
            if let Some(h) = f.hunks.last_mut() {
                h.lines.push(Line {
                    kind,
                    old,
                    new,
                    text: cut(body),
                });
            }
            continue;
        }
        if let Some(h) = parse_hunk_header(line) {
            old_n = h.old_start;
            new_n = h.new_start;
            in_hunk = true;
            f.hunks.push(h);
        } else if line.starts_with("new file mode") {
            f.status = Status::Added;
        } else if line.starts_with("deleted file mode") {
            f.status = Status::Deleted;
        } else if let Some(p) = line.strip_prefix("rename from ") {
            let from = header_path(p, false).unwrap_or_default();
            f.status = Status::Renamed { from };
        } else if let Some(p) = line.strip_prefix("rename to ") {
            f.path = header_path(p, false).unwrap_or_default();
        } else if let Some(p) = line.strip_prefix("--- ") {
            old_path = header_path(p, true);
        } else if let Some(p) = line.strip_prefix("+++ ") {
            f.path = match header_path(p, true) {
                Some(p) => p,
                None => old_path.clone().unwrap_or_else(|| f.path.clone()),
            };
        } else if let Some(r) = line
            .strip_prefix("Binary files ")
            .and_then(|r| r.strip_suffix(" differ"))
        {
            f.binary = true;
            let side = r
                .rsplit_once(" and ")
                .map(|(a, b)| if b == "/dev/null" { a } else { b })
                .unwrap_or(r);
            if let Some(p) = header_path(side, true) {
                f.path = p;
            }
        }
    }
    if let Some(f) = cur.take() {
        finish(f, bytes, &mut files);
    }
    files
}

/// Ruta, cabecera y bloques de cada archivo de un `git diff -U0`.
type RawFile = (String, String, Vec<RawHunk>);

/// Interpreta la salida de `git diff -U0` guardando el texto crudo: la cabecera de cada
/// archivo (de `diff --git` al primer `@@`) y cada bloque con su `@@`, con los finales de
/// línea intactos (`\r` incluido) para rehacer un parche que `git apply` acepte.
fn parse_raw(text: &str) -> Vec<RawFile> {
    let mut files: Vec<RawFile> = Vec::new();
    let mut old_path: Option<String> = None;
    let mut in_hunk = false;
    // Dentro de un `diff --cc` (archivo sin fusionar): se salta hasta el siguiente `diff --git`,
    // o sus líneas caerían en el bloque del archivo anterior.
    let mut skip = false;
    for line in text.split_inclusive('\n') {
        let bare = line.trim_end_matches('\n').trim_end_matches('\r');
        if let Some(rest) = bare.strip_prefix("diff --git ") {
            files.push((guess_path(rest), line.to_string(), Vec::new()));
            old_path = None;
            in_hunk = false;
            skip = false;
            continue;
        }
        if bare.starts_with("diff --cc ")
            || bare.starts_with("diff --combined ")
            || bare.starts_with("* Unmerged path ")
        {
            skip = true;
            continue;
        }
        if skip {
            continue;
        }
        let Some((path, header, hunks)) = files.last_mut() else {
            continue;
        };
        if let Some(r) = bare.strip_prefix("@@ ") {
            let Some((old, new)) = r.split_once(" @@").and_then(|(r, _)| r.split_once(' ')) else {
                continue;
            };
            let (old_start, old_len) = parse_range(old);
            let (new_start, new_len) = parse_range(new);
            hunks.push(RawHunk {
                old_start,
                old_len,
                new_start,
                new_len,
                text: line.to_string(),
            });
            in_hunk = true;
            continue;
        }
        if in_hunk {
            if let Some(h) = hunks.last_mut() {
                h.text.push_str(line);
            }
            continue;
        }
        header.push_str(line);
        if let Some(p) = bare.strip_prefix("rename to ") {
            *path = header_path(p, false).unwrap_or_default();
        } else if let Some(p) = bare.strip_prefix("--- ") {
            old_path = header_path(p, true);
        } else if let Some(p) = bare
            .strip_prefix("+++ ")
            .and_then(|p| header_path(p, true).or_else(|| old_path.clone()))
        {
            *path = p;
        }
    }
    files
}

/// Rutas sin fusionar de un `git diff --cached`: git las da como `* Unmerged path <ruta>`,
/// sin comillas ni escapes.
fn unmerged(text: &str) -> Vec<String> {
    text.split_inclusive('\n')
        .filter_map(|l| l.strip_prefix("* Unmerged path "))
        .map(|p| p.strip_suffix('\n').unwrap_or(p).to_string())
        .collect()
}

fn git(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("git")
        .arg("--no-optional-locks")
        .args(["-c", "core.quotePath=false"])
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

/// Raíz del repo que contiene `dir`. None = no es un repo o no hay git.
pub fn root(dir: &Path) -> Option<PathBuf> {
    let out = git(dir, &["rev-parse", "--show-toplevel"])?;
    let s = String::from_utf8_lossy(&out);
    let s = s.trim_end_matches(['\n', '\r']);
    (!s.is_empty()).then(|| PathBuf::from(s))
}

/// Lo que queda de los topes de los sin seguir en una consulta: archivos y bytes.
struct Budget {
    files: usize,
    bytes: u64,
}

/// Un archivo sin seguir, entero como líneas añadidas (o marcado binario o sin leer). Los
/// enlaces simbólicos no se siguen, y lo que no cabe en `budget` no se lee.
fn untracked(root: &Path, rel: &str, budget: &mut Budget) -> Option<File> {
    let mut f = blank(rel.to_string());
    f.status = Status::Untracked;
    // Pasados los topes ni se mira el disco: solo se lista (una carpeta anidada sale con «/»).
    if budget.files == 0 || budget.bytes == 0 {
        f.unread = true;
        return (!rel.ends_with('/')).then_some(f);
    }
    let path = root.join(rel);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() {
        f.unread = true;
        return Some(f);
    }
    if !meta.is_file() {
        return None;
    }
    if meta.len() > MAX_FILE || meta.len() > budget.bytes {
        f.unread = true;
        return Some(f);
    }
    let bytes = std::fs::read(&path).ok()?;
    budget.files -= 1;
    budget.bytes = budget.bytes.saturating_sub(bytes.len() as u64);
    if bytes[..bytes.len().min(BINARY_SNIFF)].contains(&0) {
        f.binary = true;
        return Some(f);
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<Line> = text
        .lines()
        .enumerate()
        .map(|(i, t)| Line {
            kind: Kind::Added,
            old: None,
            new: Some(i as u32 + 1),
            text: cut(t),
        })
        .collect();
    if !lines.is_empty() {
        f.added = lines.len();
        f.big = f.added > BIG_LINES;
        f.hunks.push(Hunk {
            old_start: 0,
            new_start: 1,
            new_len: lines.len() as u32,
            context: String::new(),
            lines,
        });
    }
    Some(f)
}

/// Cambios de la carpeta contra `HEAD` más archivos sin seguir. None = no es un repo.
pub fn load(dir: &Path) -> Option<Diff> {
    let root = root(dir)?;
    let base = if git(&root, &["rev-parse", "--verify", "-q", "HEAD"]).is_some() {
        "HEAD"
    } else {
        EMPTY_TREE
    };
    // Lo que hay en el índice sale de dos diffs más, sin contexto (baratos): corren a la vez
    // que el que se ve, en hilos que acaban aquí mismo (el tiempo de `load` no se suma).
    let (out, mut unstaged, mut staged) = std::thread::scope(|s| {
        let unstaged = s.spawn(|| raw_diff(&root, &[], &[]));
        let staged = s.spawn(|| raw_diff(&root, &["--cached", base], &[]));
        let out = git(
            &root,
            &[
                "diff",
                base,
                "-U3",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                // Fijos: `diff.mnemonicPrefix` o `diff.noprefix` del usuario cambiarían las rutas.
                "--src-prefix=a/",
                "--dst-prefix=b/",
            ],
        );
        (
            out,
            unstaged.join().unwrap_or_default(),
            staged.join().unwrap_or_default(),
        )
    });
    let mut files = parse(&String::from_utf8_lossy(&out?));
    for f in files.iter_mut() {
        f.conflict = staged.unmerged.contains(&f.path);
        if let Some((_, header, hunks)) = unstaged.files.remove(&f.path) {
            f.index.unstaged_header = header;
            f.index.unstaged = hunks;
        }
        if let Some((_, header, hunks)) = staged.files.remove(&f.path) {
            f.index.staged_header = header;
            f.index.staged = hunks;
        }
        if let Status::Renamed { from } = &f.status {
            f.index.from_staged_header = from_deleted_header(&staged, from).to_string();
        }
    }
    // Un `stat` por archivo con cambios, aquí en el hilo: así la interfaz sabe sin leer nada
    // qué tramos sin cambios se pueden abrir.
    for f in files.iter_mut().filter(|f| f.status != Status::Deleted) {
        f.heavy = std::fs::metadata(root.join(&f.path)).is_ok_and(|m| m.len() > MAX_FILE);
    }
    if let Some(list) = git(&root, &["ls-files", "-z", "--others", "--exclude-standard"]) {
        let mut budget = Budget {
            files: MAX_UNTRACKED_FILES,
            bytes: MAX_UNTRACKED_BYTES,
        };
        for rel in list.split(|b| *b == 0).filter(|s| !s.is_empty()) {
            if let Some(f) = untracked(&root, &String::from_utf8_lossy(rel), &mut budget) {
                files.push(f);
            }
        }
    }
    Some(Diff { root, files })
}

/// Contenido de varios objetos de git (`HEAD:ruta`…) con un solo `git cat-file --batch`, en
/// el mismo orden; None = no existe o no es un blob. Los nombres no pueden llevar saltos de
/// línea (`--batch` lee uno por línea): quien llama los deja fuera.
fn blobs(root: &Path, names: &[String]) -> Vec<Option<Vec<u8>>> {
    use std::io::{Read, Write};
    if names.is_empty() {
        return Vec::new();
    }
    let child = Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(root)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return vec![None; names.len()];
    };
    let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return vec![None; names.len()];
    };
    let mut out = Vec::new();
    // Se escribe en otro hilo mientras se lee: con muchos nombres, git llenaría la tubería de
    // salida esperando a que se lea y aquí se esperaría a que lea la de entrada.
    std::thread::scope(|s| {
        s.spawn(move || {
            let mut list = String::new();
            for n in names {
                list.push_str(n);
                list.push('\n');
            }
            let _ = stdin.write_all(list.as_bytes());
        });
        let _ = stdout.read_to_end(&mut out);
    });
    let _ = child.wait();
    let mut pos = 0;
    names
        .iter()
        .map(|_| {
            let end = pos + out.get(pos..)?.iter().position(|b| *b == b'\n')?;
            let header = std::str::from_utf8(&out[pos..end]).ok()?;
            pos = end + 1;
            // `<oid> <tipo> <tamaño>`, o `<nombre> missing` (el nombre puede llevar espacios,
            // pero entonces son más de tres palabras o la última no es un número).
            let parts: Vec<&str> = header.split(' ').collect();
            let [oid, kind, size] = parts[..] else {
                return None;
            };
            if !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let size: usize = size.parse().ok()?;
            let body = out.get(pos..pos + size)?.to_vec();
            pos += size + 1;
            (kind == "blob").then_some(body)
        })
        .collect()
}

/// Texto de un lado para resaltar: None si no se puede (o no merece la pena) resaltar el
/// archivo entero; `Some("")` si solo este lado se queda sin resaltar.
fn side(bytes: Option<Vec<u8>>) -> Option<String> {
    let Some(bytes) = bytes else {
        return Some(String::new());
    };
    if bytes[..bytes.len().min(BINARY_SNIFF)].contains(&0) {
        return None;
    }
    if bytes.len() > MAX_HIGHLIGHT {
        return Some(String::new());
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    (text.lines().count() <= BIG_LINES).then_some(text)
}

/// Un archivo del disco, sin seguir enlaces (el lado nuevo para resaltar, el texto de un tramo
/// sin cambios). None si no
/// es un archivo normal (un enlace: el diff muestra su destino, no un código; un FIFO o un
/// dispositivo: leerlo colgaría el hilo del diff o no acabaría nunca): no se resalta.
/// `Some(None)` si no se pudo leer. Se leen como mucho `max + 1` bytes: lo justo para ver
/// que se pasa.
pub(crate) fn read_regular(path: &Path, max: usize) -> Option<Option<Vec<u8>>> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    if !std::fs::symlink_metadata(path).ok()?.file_type().is_file() {
        return None;
    }
    // `O_NOFOLLOW` y `O_NONBLOCK` por si entre el `lstat` y el `open` la ruta pasa a ser un
    // enlace o un FIFO; luego se vuelve a mirar el tipo del abierto.
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    else {
        return Some(None);
    };
    if !file.metadata().ok()?.file_type().is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    Some(
        file.take(max as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()
            .map(|_| bytes),
    )
}

/// Un archivo por resaltar: su índice, su lengua, sus dos textos y su clave.
struct Job {
    file: usize,
    lang: highlight::Lang,
    new: String,
    old: String,
    key: u64,
}

/// Resalta la sintaxis de los archivos del diff (`File::hl`), en el hilo del diff y nunca en
/// el de la interfaz: el lado nuevo, el archivo entero desde el disco; el viejo, solo si hay
/// líneas quitadas, desde `HEAD` con un único `git cat-file --batch` para todos. Un archivo
/// cuyos textos dan la misma clave que en `prev` (el diff anterior de la carpeta) reutiliza
/// su `Arc` sin resaltar de nuevo. No se resaltan los binarios, los grandes (`big`), los sin
/// leer, los `heavy`, los de más de `BIG_LINES` líneas ni los que no tienen gramática; un lado
/// de más de `MAX_HIGHLIGHT` bytes se queda sin resaltar.
pub fn highlight(diff: &mut Diff, prev: Option<&Diff>) {
    use std::hash::{Hash, Hasher};
    let before: std::collections::HashMap<&str, &Arc<Highlights>> = prev
        .filter(|p| p.root == diff.root)
        .map(|p| {
            p.files
                .iter()
                .filter_map(|f| Some((f.path.as_str(), f.hl.as_ref()?)))
                .collect()
        })
        .unwrap_or_default();
    // Primero, qué archivos y su lado nuevo; los viejos se piden después todos juntos.
    let mut todo = Vec::new();
    let mut names = Vec::new();
    for (i, f) in diff.files.iter().enumerate() {
        if f.binary || f.big || f.unread || f.heavy || f.hunks.is_empty() {
            continue;
        }
        let Some(lang) = highlight::lang_for(&f.path) else {
            continue;
        };
        let new = if f.status == Status::Deleted {
            Some(String::new())
        } else {
            match read_regular(&diff.root.join(&f.path), MAX_HIGHLIGHT) {
                Some(bytes) => side(bytes),
                None => None,
            }
        };
        let Some(new) = new else {
            continue;
        };
        let from = match &f.status {
            Status::Renamed { from } => from,
            _ => &f.path,
        };
        let old = (f.removed > 0 && !from.contains('\n')).then(|| {
            names.push(format!("HEAD:{from}"));
            names.len() - 1
        });
        todo.push((i, lang, new, old));
    }
    let mut olds: Vec<Option<Vec<u8>>> = blobs(&diff.root, &names);
    let mut jobs = Vec::new();
    for (i, lang, new, old) in todo {
        let old = match old {
            Some(k) => match side(olds.get_mut(k).and_then(Option::take)) {
                Some(t) => t,
                None => continue,
            },
            None => String::new(),
        };
        let f = &mut diff.files[i];
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (&f.path, &new, &old).hash(&mut h);
        let key = h.finish();
        match before.get(f.path.as_str()) {
            Some(hl) if hl.key == key => f.hl = Some(Arc::clone(hl)),
            _ => jobs.push(Job {
                file: i,
                lang,
                new,
                old,
                key,
            }),
        }
    }
    for (i, hl) in run_jobs(jobs) {
        diff.files[i].hl = (!hl.new.is_empty() || !hl.old.is_empty()).then(|| Arc::new(hl));
    }
}

/// Resalta los archivos en unos pocos hilos que acaban aquí mismo (cada uno con su
/// `Highlighter`; las gramáticas se comparten): con 40 archivos de 1.000 líneas, en serie
/// serían cientos de milisegundos.
fn run_jobs(jobs: Vec<Job>) -> Vec<(usize, Highlights)> {
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(HIGHLIGHT_THREADS)
        .min(jobs.len());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let work = |jobs: &[Job]| {
        let mut done = Vec::new();
        while let Some(j) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
            let side = |t: &str| {
                if t.is_empty() {
                    highlight::Spans::default()
                } else {
                    highlight::spans(&j.lang, t)
                }
            };
            let hl = Highlights {
                new: side(&j.new),
                old: side(&j.old),
                key: j.key,
            };
            done.push((j.file, hl));
        }
        done
    };
    if threads <= 1 {
        return work(&jobs);
    }
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads).map(|_| s.spawn(|| work(&jobs))).collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_default())
            .collect()
    })
}

/// Un `git diff -U0`: sus archivos por ruta y las rutas sin fusionar.
#[derive(Default)]
struct RawDiff {
    files: std::collections::HashMap<String, RawFile>,
    unmerged: Vec<String>,
}

/// `git diff -U0 <extra>` desde la raíz (solo `paths`, literales, si los hay). Vacío si git
/// falla.
fn raw_diff(root: &Path, extra: &[&str], paths: &[&str]) -> RawDiff {
    let mut args = vec!["--literal-pathspecs", "diff"];
    args.extend_from_slice(extra);
    args.extend_from_slice(&[
        "-U0",
        // Sin emparejar renombres/copias: depende de qué rutas se pasen, y `load` (todo el
        // repo) y `fresh` (solo las rutas) tienen que ver exactamente lo mismo.
        "--no-renames",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--src-prefix=a/",
        "--dst-prefix=b/",
    ]);
    if !paths.is_empty() {
        args.push("--");
        args.extend_from_slice(paths);
    }
    let Some(out) = git(root, &args) else {
        return Default::default();
    };
    let text = String::from_utf8_lossy(&out);
    RawDiff {
        files: parse_raw(&text)
            .into_iter()
            .map(|f| (f.0.clone(), f))
            .collect(),
        unmerged: unmerged(&text),
    }
}

/// La cabecera de la ruta vieja de un renombrado en el diff preparado, solo si el índice la
/// borró (`deleted file mode`); si no, "". `load` la guarda y `fresh` la compara: las dos con
/// este mismo filtro, o una vieja solo editada en el índice daría siempre `Stale`.
fn from_deleted_header<'a>(staged: &'a RawDiff, from: &str) -> &'a str {
    staged
        .files
        .get(from)
        .map(|f| f.1.as_str())
        .filter(|h| h.contains("\ndeleted file mode "))
        .unwrap_or("")
}

/// Qué hacer con `s`. `hunks` vacío = el archivo entero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageOp {
    pub path: String,
    /// Índices de bloques de `File::hunks` (del diff que se ve).
    pub hunks: Vec<usize>,
}

/// Por qué `apply_stage` no hizo nada.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StageError {
    /// El archivo está sin fusionar: se resuelve en la terminal.
    Conflict,
    /// El índice (o el archivo) ya no es el del diff con el que se pidió: el parche caería
    /// fuera de sitio. Toca esperar al diff nuevo.
    Stale,
    /// Git falló: su error (stderr).
    Git(String),
}

/// Una orden de git que escribe el índice: sin `--no-optional-locks` (tiene que tomar el
/// candado), con `stdin` como entrada si lo hay, y el error de git (stderr) si falla.
fn git_write(root: &Path, args: &[&str], stdin: Option<&str>) -> Result<(), String> {
    use std::io::Write;
    let mut child = Command::new("git")
        .args(["-c", "core.quotePath=false"])
        .arg("-C")
        .arg(root)
        // Rutas literales, como en `raw_diff`: sin esto `app/[slug]/page.tsx` es un patrón que
        // también casa con `app/s/page.tsx`, y `add`/`rm`/`reset` tocarían esa otra.
        .arg("--literal-pathspecs")
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
        // git apply lee el parche entero antes de escribir nada: no hay atasco con stderr.
        pipe.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() {
            format!("git {} ({})", args[0], out.status)
        } else {
            err
        })
    }
}

/// El bloque con su `@@` rehecho para un parche que lleva solo algunos bloques del diff, como
/// hace `git add -p`. `git apply` busca cada bloque en el lado de destino (el nuevo; el viejo
/// con `--reverse`), que da por aplicados todos los bloques anteriores del diff: si se salta
/// uno que cambia el número de líneas, los siguientes caerían desplazados (o sobre una línea
/// repetida) y git no avisaría. Se recalcula ese lado desde el de origen más `shift`, lo que
/// suman (nuevas − viejas) los bloques elegidos anteriores. Con `-U0`, un lado de longitud 0
/// dice «tras la línea N», así que el otro lado empieza una línea más allá.
fn rebase_hunk(h: &RawHunk, shift: i64, reverse: bool) -> String {
    // Primera línea afectada en el lado de origen y su longitud en cada lado.
    let (src_start, src_len, dst_len) = if reverse {
        (h.new_start, h.new_len, h.old_len)
    } else {
        (h.old_start, h.old_len, h.new_len)
    };
    let first = i64::from(src_start) + i64::from(src_len == 0);
    let dst_first = if reverse {
        first - shift
    } else {
        first + shift
    };
    let dst_start = (dst_first - i64::from(dst_len == 0)).max(0) as u32;
    let (old_start, new_start) = if reverse {
        (dst_start, h.new_start)
    } else {
        (h.old_start, dst_start)
    };
    // El resto de la primera línea (contexto tras el segundo `@@` y salto) y el cuerpo, tal cual.
    let (first_line, body) = h
        .text
        .split_at(h.text.find('\n').map_or(h.text.len(), |i| i + 1));
    let tail = first_line
        .strip_prefix("@@ ")
        .and_then(|r| r.split_once(" @@"))
        .map_or("\n", |(_, t)| t);
    format!(
        "@@ -{old_start},{} +{new_start},{} @@{tail}{body}",
        h.old_len, h.new_len
    )
}

/// `git apply --cached --unidiff-zero` de la cabecera más esos bloques (al revés para quitar).
/// `hunks`, en el orden del diff.
fn apply_hunks(root: &Path, header: &str, hunks: &[&RawHunk], reverse: bool) -> Result<(), String> {
    if hunks.is_empty() {
        return Ok(());
    }
    let mut patch = header.to_string();
    let mut shift = 0i64;
    for h in hunks {
        patch.push_str(&rebase_hunk(h, shift, reverse));
        shift += i64::from(h.new_len) - i64::from(h.old_len);
    }
    let mut args = vec!["apply", "--cached", "--unidiff-zero", "--whitespace=nowarn"];
    if reverse {
        args.push("--reverse");
    }
    args.push("-");
    git_write(root, &args, Some(&patch))
}

/// Prepara o quita del índice, según el estado: si algún bloque elegido (o el archivo, con
/// `hunks` vacío) no está entero preparado, prepara lo que falta (los bloques índice → árbol
/// que se solapan con ellos por el lado nuevo); si lo están todos, los quita (los bloques
/// `HEAD` → índice que se solapan por el lado viejo). Sin seguir: se añade entero. Binarios y
/// renombrados: solo el archivo entero. En conflicto, nada (`StageError::Conflict`). Antes de
/// escribir mira que el índice siga como en `file` (`StageError::Stale` si no). Corre git y
/// espera: para un hilo aparte.
pub fn apply_stage(root: &Path, file: &File, op: &StageOp) -> Result<(), StageError> {
    if file.conflict {
        return Err(StageError::Conflict);
    }
    let path = op.path.as_str();
    if file.status == Status::Untracked {
        return git_write(root, &["add", "--", path], None).map_err(StageError::Git);
    }
    let mut paths = vec![path];
    if let Status::Renamed { from } = &file.status {
        paths.insert(0, from.as_str());
    }
    let has_head = git(root, &["rev-parse", "--verify", "-q", "HEAD"]).is_some();
    fresh(root, file, &paths, has_head)?;
    stage_paths(root, file, op, &paths, has_head).map_err(StageError::Git)
}

/// ¿El índice y el archivo siguen como cuando se cargó `file`? Rehace los dos diffs `-U0` de
/// `load` solo para sus rutas y los compara con `file.index`. Con un diff viejo (justo tras
/// otro `s`, o con un `git add`/`stash`/`commit` en la terminal entre medias), un bloque `-U0`
/// que solo inserta no tiene nada que comprobar y `git apply` lo pondría donde no es.
fn fresh(root: &Path, file: &File, paths: &[&str], has_head: bool) -> Result<(), StageError> {
    let base = if has_head { "HEAD" } else { EMPTY_TREE };
    let (unstaged, staged) = std::thread::scope(|s| {
        let unstaged = s.spawn(|| raw_diff(root, &[], paths));
        let staged = raw_diff(root, &["--cached", base], paths);
        (unstaged.join().unwrap_or_default(), staged)
    });
    if staged.unmerged.iter().any(|p| p == &file.path) {
        return Err(StageError::Conflict);
    }
    let same = |d: &RawDiff, header: &str, hunks: &[RawHunk]| match d.files.get(&file.path) {
        Some((_, h, r)) => h == header && r[..] == hunks[..],
        None => header.is_empty() && hunks.is_empty(),
    };
    let ix = &file.index;
    let from_same = match &file.status {
        Status::Renamed { from } => from_deleted_header(&staged, from) == ix.from_staged_header,
        _ => true,
    };
    if from_same
        && same(&unstaged, &ix.unstaged_header, &ix.unstaged)
        && same(&staged, &ix.staged_header, &ix.staged)
    {
        Ok(())
    } else {
        Err(StageError::Stale)
    }
}

/// Lo de `apply_stage` una vez visto que se puede: `paths`, la ruta (con la vieja delante si
/// es un renombrado).
fn stage_paths(
    root: &Path,
    file: &File,
    op: &StageOp,
    paths: &[&str],
    has_head: bool,
) -> Result<(), String> {
    let path = op.path.as_str();
    let whole = op.hunks.is_empty() || file.binary || matches!(file.status, Status::Renamed { .. });
    let ix = &file.index;
    if whole {
        if file.stage() != Stage::Full {
            // Tras `git mv` la ruta vieja ya no está ni en el índice ni en el disco: un
            // pathspec que no casa con nada hace fallar a `add`, así que se añade solo la
            // nueva y el borrado de la vieja se anota aparte (sin error si ya está).
            git_write(root, &["add", "-A", "--", path], None)?;
            if let Status::Renamed { from } = &file.status {
                git_write(
                    root,
                    &["rm", "--cached", "-q", "--ignore-unmatch", "--", from],
                    None,
                )?;
            }
            return Ok(());
        }
        if !has_head {
            return git_write(root, &["rm", "--cached", "-q", "--", path], None);
        }
        if ix.staged.is_empty() || file.binary || paths.len() > 1 {
            let mut args = vec!["reset", "-q", "--"];
            args.extend_from_slice(paths);
            return git_write(root, &args, None);
        }
        let all: Vec<&RawHunk> = ix.staged.iter().collect();
        return apply_hunks(root, &ix.staged_header, &all, true);
    }
    let chosen: Vec<usize> = op
        .hunks
        .iter()
        .copied()
        .filter(|&h| h < file.hunks.len())
        .collect();
    if chosen.iter().any(|&h| file.hunk_stage(h) != Stage::Full) {
        let pick: Vec<&RawHunk> = ix
            .unstaged
            .iter()
            .filter(|r| {
                chosen.iter().any(|&h| {
                    let v = &file.hunks[h];
                    overlaps(v.new_start, v.new_len, r.new_start, r.new_len)
                })
            })
            .collect();
        apply_hunks(root, &ix.unstaged_header, &pick, false)
    } else {
        let pick: Vec<&RawHunk> = ix
            .staged
            .iter()
            .filter(|r| {
                chosen.iter().any(|&h| {
                    let (start, len) = file.old_range(h);
                    overlaps(start, len, r.old_start, r.old_len)
                })
            })
            .collect();
        apply_hunks(root, &ix.staged_header, &pick, true)
    }
}

/// Entre dos consultas seguidas: en repos grandes `git diff` no es gratis.
pub const MIN_GAP: Duration = Duration::from_secs(3);

/// Lo que se sabe del diff de una carpeta.
pub enum Loaded {
    /// Aún no hay resultado para esta carpeta.
    Pending,
    /// La carpeta no está en un repo.
    NotRepo,
    Ready(Arc<Diff>),
}

/// Carpeta, versión, resultado y número de la consulta que lo dio (o lo confirmó igual).
type Stored = (PathBuf, u64, Option<Arc<Diff>>, u64);

/// Consultas lanzadas en toda la app: cada una lleva el número siguiente. Global y no por
/// `Watch`, que se rehace al cerrar el panel: así un número nunca vuelve atrás.
static LAUNCHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Número de la última consulta lanzada (de cualquier `Watch`): las que salgan después
/// llevarán uno mayor.
pub fn launched() -> u64 {
    LAUNCHED.load(Ordering::Relaxed)
}

/// Recalcula el diff en un hilo aparte, solo cuando la pestaña tuvo actividad, y guarda el
/// último resultado. Un hilo por consulta, que termina; sin hilos ni repintados en reposo.
pub struct Watch {
    /// Carpeta consultada, versión (0 = nada aún; sube con cada resultado guardado) y
    /// resultado (None = no es un repo).
    result: Arc<Mutex<Stored>>,
    running: Arc<AtomicBool>,
    /// Carpeta y actividad de la última consulta lanzada.
    asked: Option<(PathBuf, u64)>,
    asked_at: Instant,
    /// Una consulta forzada que quedó pendiente porque había otra en curso.
    force: bool,
    /// Número de la consulta que dio el resultado que devolvió el último `get`.
    seen: u64,
}

impl Watch {
    pub fn new() -> Self {
        Self {
            result: Arc::new(Mutex::new((PathBuf::new(), 0, None, 0))),
            running: Arc::new(AtomicBool::new(false)),
            asked: None,
            asked_at: Instant::now() - MIN_GAP,
            force: false,
            seen: 0,
        }
    }

    /// Número de la consulta (`launched`) que dio lo que devolvió el último `get`: si pasa de
    /// uno tomado antes, ese diff se pidió después.
    pub fn seen(&self) -> u64 {
        self.seen
    }

    /// El diff de `cwd` y su versión, que sube cada vez que llega un resultado nuevo.
    /// `activity`: la de la pestaña sin congelar. `urgent`: abrir, cambiar de pestaña o que el
    /// agente acabe de terminar. Solo para eventos puntuales, nunca en cada cuadro: fuerza una
    /// consulta aunque la actividad no haya cambiado (un editor externo no deja salida) y salta
    /// `MIN_GAP`. Si ya hay un hilo, la consulta queda pendiente y sale al terminar este.
    pub fn get(
        &mut self,
        ctx: &egui::Context,
        cwd: &Path,
        activity: u64,
        urgent: bool,
    ) -> (Loaded, u64) {
        let new_dir = self.asked.as_ref().is_none_or(|(dir, _)| dir != cwd);
        let stale = new_dir || self.asked.as_ref().is_some_and(|(_, a)| *a != activity);
        self.force |= urgent;
        if (stale || self.force) && !self.running.load(Ordering::Relaxed) {
            let wait = MIN_GAP.saturating_sub(self.asked_at.elapsed());
            if self.force || new_dir || wait.is_zero() {
                self.force = false;
                self.asked = Some((cwd.to_path_buf(), activity));
                self.asked_at = Instant::now();
                self.running.store(true, Ordering::Relaxed);
                let (result, running, dir) =
                    (self.result.clone(), self.running.clone(), cwd.to_path_buf());
                let serial = LAUNCHED.fetch_add(1, Ordering::Relaxed) + 1;
                std::thread::spawn(move || {
                    // El diff anterior de la misma carpeta: lo que no cambió no se resalta otra vez.
                    let prev = {
                        let r = result.lock().unwrap();
                        if r.0 == dir { r.2.clone() } else { None }
                    };
                    let diff = load(&dir).map(|mut d| {
                        highlight(&mut d, prev.as_deref());
                        Arc::new(d)
                    });
                    drop(prev);
                    {
                        let mut r = result.lock().unwrap();
                        // Un resultado igual al anterior no sube la versión: la interfaz no
                        // rehace sus filas ni vuelve a leer los tramos abiertos (con un agente
                        // trabajando, cada 3 s aunque no toque archivos).
                        if r.1 == 0 || r.0 != dir || r.2 != diff {
                            let version = r.1 + 1;
                            *r = (dir, version, diff, serial);
                        } else {
                            r.3 = serial;
                        }
                    }
                    running.store(false, Ordering::Relaxed);
                    crate::shell::wake_all();
                });
            } else {
                ctx.request_repaint_after(wait);
            }
        }
        // Si había un hilo en curso, su `wake_all` al acabar trae de vuelta aquí y se lanza
        // la consulta que quedó pendiente.
        let r = self.result.lock().unwrap();
        let loaded = if r.0 != cwd || r.1 == 0 {
            self.seen = 0;
            Loaded::Pending
        } else {
            self.seen = r.3;
            match &r.2 {
                Some(d) => Loaded::Ready(d.clone()),
                None => Loaded::NotRepo,
            }
        };
        (loaded, r.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    const MODIFICADO: &str = "\
diff --git a/src/a.rs b/src/a.rs
index 1111111..2222222 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,4 +1,5 @@ fn main() {
 uno
+dos
 tres
-cuatro
+cuatro bis
 cinco
";

    fn run(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?} falló");
    }

    fn repo() -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "colibri-diff-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        run(&dir, &["init", "-q"]);
        run(&dir, &["config", "user.email", "t@example.com"]);
        run(&dir, &["config", "user.name", "t"]);
        run(&dir, &["config", "commit.gpgsign", "false"]);
        dir.canonicalize().unwrap()
    }

    fn commit_all(dir: &Path) {
        run(dir, &["add", "-A"]);
        run(dir, &["commit", "-q", "-m", "x"]);
    }

    #[test]
    fn parsea_modificado_con_contexto() {
        let f = &parse(MODIFICADO)[0];
        assert_eq!(f.path, "src/a.rs");
        assert_eq!((f.added, f.removed), (2, 1));
        assert_eq!(f.hunks[0].context, "fn main() {");
        assert_eq!(
            f.hunks[0]
                .lines
                .iter()
                .filter(|l| l.kind == Kind::Context)
                .count(),
            3
        );
        let add = f.hunks[0]
            .lines
            .iter()
            .find(|l| l.kind == Kind::Added)
            .unwrap();
        assert_eq!((add.old, add.new), (None, Some(2)));
    }

    #[test]
    fn sin_salto_final_no_es_una_linea() {
        let t = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+b\n\\ No newline at end of file\n";
        let f = &parse(t)[0];
        assert_eq!(f.hunks[0].lines.len(), 2);
        assert_eq!((f.added, f.removed), (1, 1));
    }

    #[test]
    fn renombrado_y_borrado() {
        let t = "diff --git a/viejo.txt b/nuevo.txt\nsimilarity index 100%\nrename from viejo.txt\nrename to nuevo.txt\ndiff --git a/gone.txt b/gone.txt\ndeleted file mode 100644\nindex 111..000\n--- a/gone.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n";
        let fs = parse(t);
        assert_eq!(fs.len(), 2);
        assert_eq!(fs[0].path, "nuevo.txt");
        assert_eq!(
            fs[0].status,
            Status::Renamed {
                from: "viejo.txt".into()
            }
        );
        assert_eq!(fs[1].path, "gone.txt");
        assert_eq!(fs[1].status, Status::Deleted);
        assert_eq!(fs[1].removed, 1);
    }

    #[test]
    fn varios_bloques() {
        let t = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n a\n-b\n+c\n@@ -10 +10,2 @@ fn f()\n z\n+y\n";
        let f = &parse(t)[0];
        assert_eq!(f.hunks.len(), 2);
        assert_eq!(f.hunks[1].new_start, 10);
        assert_eq!(f.hunks[1].lines[1].new, Some(11));
        assert_eq!(f.hunks[1].context, "fn f()");
    }

    #[test]
    fn binario() {
        let t = "diff --git a/x.png b/x.png\nindex 1..2 100644\nBinary files a/x.png and b/x.png differ\n";
        let f = &parse(t)[0];
        assert_eq!(f.path, "x.png");
        assert!(f.binary);
        assert!(f.hunks.is_empty());
    }

    #[test]
    fn ruta_con_espacios_y_acentos() {
        let dir = repo();
        std::fs::create_dir_all(dir.join("mis notas")).unwrap();
        std::fs::write(dir.join("mis notas/canción.md"), "a\n").unwrap();
        commit_all(&dir);
        std::fs::write(dir.join("mis notas/canción.md"), "a\nb\n").unwrap();
        let d = load(&dir).unwrap();
        assert_eq!(d.files.len(), 1);
        assert_eq!(d.files[0].path, "mis notas/canción.md");
        assert_eq!(d.files[0].added, 1);
    }

    fn ruta_con_config(clave: &str) {
        let dir = repo();
        run(&dir, &["config", clave, "true"]);
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::write(dir.join("a/x.rs"), "1\n").unwrap();
        std::fs::write(dir.join("y.rs"), "1\n").unwrap();
        commit_all(&dir);
        std::fs::write(dir.join("a/x.rs"), "1\n2\n").unwrap();
        std::fs::write(dir.join("y.rs"), "1\n2\n").unwrap();
        let d = load(&dir).unwrap();
        let mut rutas: Vec<_> = d.files.iter().map(|f| f.path.as_str()).collect();
        rutas.sort();
        assert_eq!(rutas, ["a/x.rs", "y.rs"]);
    }

    #[test]
    fn rutas_con_mnemonic_prefix() {
        ruta_con_config("diff.mnemonicPrefix");
    }

    #[test]
    fn rutas_con_noprefix() {
        ruta_con_config("diff.noprefix");
    }

    #[test]
    fn repo_sin_commits() {
        let dir = repo();
        std::fs::write(dir.join("a.txt"), "uno\ndos\n").unwrap();
        let d = load(&dir).unwrap();
        assert_eq!(d.files[0].status, Status::Untracked);
        assert_eq!(d.totals(), (1, 2, 0));
    }

    #[test]
    fn sin_seguir_entra_entero() {
        let dir = repo();
        std::fs::write(dir.join("a.txt"), "x\n").unwrap();
        commit_all(&dir);
        std::fs::write(dir.join("nuevo.txt"), "1\n2\n3\n").unwrap();
        let d = load(&dir).unwrap();
        let f = &d.files[0];
        assert_eq!(f.path, "nuevo.txt");
        assert_eq!(f.status, Status::Untracked);
        assert_eq!(f.added, 3);
        assert_eq!(f.hunks.len(), 1);
        assert_eq!(f.hunks[0].new_start, 1);
    }

    #[test]
    fn sin_seguir_grande_o_binario_no_se_lee() {
        let dir = repo();
        std::fs::write(dir.join("a.txt"), "x\n").unwrap();
        commit_all(&dir);
        std::fs::write(dir.join("grande.txt"), vec![b'a'; MAX_FILE as usize + 1]).unwrap();
        std::fs::write(dir.join("bin.dat"), b"ab\0cd").unwrap();
        let d = load(&dir).unwrap();
        let g = d.files.iter().find(|f| f.path == "grande.txt").unwrap();
        // Sin leer, que no es lo mismo que grande: «mostrar» no tendría nada que enseñar.
        assert!(g.unread && !g.big && g.hunks.is_empty());
        let b = d.files.iter().find(|f| f.path == "bin.dat").unwrap();
        assert!(b.binary && b.hunks.is_empty());
    }

    #[test]
    fn diff_grande_se_marca() {
        let dir = repo();
        std::fs::write(dir.join("a.txt"), "x\n").unwrap();
        commit_all(&dir);
        let body: String = (0..3_001).map(|i| format!("l{i}\n")).collect();
        std::fs::write(dir.join("a.txt"), body).unwrap();
        let d = load(&dir).unwrap();
        let f = &d.files[0];
        assert!(f.big);
        assert!(!f.hunks.is_empty());
    }

    #[test]
    fn desde_una_subcarpeta() {
        let dir = repo();
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/x.txt"), "a\n").unwrap();
        commit_all(&dir);
        std::fs::write(dir.join("sub/x.txt"), "a\nb\n").unwrap();
        let d = load(&dir.join("sub")).unwrap();
        assert_eq!(d.root, dir);
        assert_eq!(d.files[0].path, "sub/x.txt");
    }

    #[test]
    fn fuera_de_un_repo() {
        let dir = std::env::temp_dir().join(format!("colibri-no-repo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(load(&dir).is_none());
    }

    /// Borra la carpeta temporal aunque la prueba falle.
    struct Limpiar(PathBuf);
    impl Drop for Limpiar {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn esperar(w: &mut Watch, ctx: &egui::Context, dir: &Path, act: u64) -> (Loaded, u64) {
        for _ in 0..500 {
            let r = w.get(ctx, dir, act, false);
            if !matches!(r.0, Loaded::Pending) {
                return r;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("el diff no llegó en 5 s");
    }

    #[test]
    fn carga_y_no_repite_sin_actividad() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.txt"), "uno\n").unwrap();
        let ctx = egui::Context::default();
        let mut w = Watch::new();
        assert!(matches!(w.get(&ctx, &dir, 1, true).0, Loaded::Pending));
        let (l, v) = esperar(&mut w, &ctx, &dir, 1);
        assert!(matches!(l, Loaded::Ready(ref d) if d.files.len() == 1));
        let (l, v2) = w.get(&ctx, &dir, 1, false);
        assert!(matches!(l, Loaded::Ready(_)));
        assert_eq!(v, v2);
        assert!(!w.running.load(Ordering::Relaxed));
    }

    #[test]
    fn fuera_de_un_repo_no_reintenta() {
        let dir = std::env::temp_dir().join(format!("colibri-diff-norepo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _g = Limpiar(dir.clone());
        let dir = dir.canonicalize().unwrap();
        let ctx = egui::Context::default();
        let mut w = Watch::new();
        w.get(&ctx, &dir, 1, true);
        let (l, v) = esperar(&mut w, &ctx, &dir, 1);
        assert!(matches!(l, Loaded::NotRepo));
        let (l, v2) = w.get(&ctx, &dir, 1, false);
        assert!(matches!(l, Loaded::NotRepo));
        assert_eq!(v, v2);
        assert!(!w.running.load(Ordering::Relaxed));
    }

    #[test]
    fn actividad_nueva_espera_el_hueco() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.txt"), "uno\n").unwrap();
        let ctx = egui::Context::default();
        let mut w = Watch::new();
        w.get(&ctx, &dir, 1, true);
        let (_, v) = esperar(&mut w, &ctx, &dir, 1);
        // Actividad nueva antes de MIN_GAP: no se lanza, se sigue viendo lo anterior.
        let (l, v2) = w.get(&ctx, &dir, 2, false);
        assert!(matches!(l, Loaded::Ready(_)));
        assert_eq!(v, v2);
        assert!(!w.running.load(Ordering::Relaxed));
        // Urgente: sí se lanza, y la versión sube al llegar (con algo nuevo que ver).
        std::fs::write(dir.join("a.txt"), "uno\ndos\n").unwrap();
        w.get(&ctx, &dir, 2, true);
        for _ in 0..500 {
            if w.get(&ctx, &dir, 2, false).1 > v {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("la versión no subió");
    }

    #[test]
    fn urgente_fuerza_aunque_la_actividad_sea_la_misma() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.txt"), "uno\n").unwrap();
        let ctx = egui::Context::default();
        let mut w = Watch::new();
        w.get(&ctx, &dir, 1, true);
        let (_, v) = esperar(&mut w, &ctx, &dir, 1);
        // Un editor externo no deja salida en la pestaña.
        std::fs::write(dir.join("a.txt"), "uno\ndos\n").unwrap();
        w.get(&ctx, &dir, 1, true);
        for _ in 0..500 {
            if w.get(&ctx, &dir, 1, false).1 > v {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("la versión no subió");
    }

    #[test]
    fn urgente_con_hilo_en_curso_queda_pendiente() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.txt"), "uno\n").unwrap();
        let ctx = egui::Context::default();
        let mut w = Watch::new();
        w.get(&ctx, &dir, 1, true);
        let (_, v) = esperar(&mut w, &ctx, &dir, 1);
        std::fs::write(dir.join("a.txt"), "uno\ndos\n").unwrap();
        // Simula un hilo en curso: la petición urgente no lanza nada, pero se recuerda.
        w.running.store(true, Ordering::Relaxed);
        w.get(&ctx, &dir, 1, true);
        assert!(w.force);
        assert_eq!(w.get(&ctx, &dir, 1, false).1, v);
        // Al acabar el hilo, la siguiente llamada, aunque no sea urgente, lanza la consulta.
        w.running.store(false, Ordering::Relaxed);
        w.get(&ctx, &dir, 1, false);
        assert!(!w.force);
        for _ in 0..500 {
            if w.get(&ctx, &dir, 1, false).1 > v {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("la versión no subió");
    }

    #[test]
    fn otra_carpeta_no_muestra_el_resultado_ajeno() {
        let a = repo();
        let _ga = Limpiar(a.clone());
        let b = repo();
        let _gb = Limpiar(b.clone());
        std::fs::write(a.join("a.txt"), "uno\n").unwrap();
        let ctx = egui::Context::default();
        let mut w = Watch::new();
        w.get(&ctx, &a, 1, true);
        esperar(&mut w, &ctx, &a, 1);
        assert!(matches!(w.get(&ctx, &b, 1, false).0, Loaded::Pending));
    }

    #[test]
    fn un_resultado_igual_no_sube_la_version() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.txt"), "uno\n").unwrap();
        let ctx = egui::Context::default();
        let mut w = Watch::new();
        w.get(&ctx, &dir, 1, true);
        let (_, v) = esperar(&mut w, &ctx, &dir, 1);
        // Urgente y con actividad nueva, pero nada cambió en el disco.
        w.get(&ctx, &dir, 2, true);
        assert!(w.running.load(Ordering::Relaxed));
        for _ in 0..500 {
            if !w.running.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!w.running.load(Ordering::Relaxed));
        assert_eq!(w.get(&ctx, &dir, 2, false).1, v);
    }

    #[test]
    fn sin_seguir_con_topes() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.txt"), "x\n").unwrap();
        commit_all(&dir);
        // Más archivos que el tope: los primeros se leen, el resto solo se lista.
        std::fs::create_dir_all(dir.join("node_modules")).unwrap();
        for i in 0..MAX_UNTRACKED_FILES + 50 {
            std::fs::write(dir.join(format!("node_modules/{i:05}.js")), "1\n").unwrap();
        }
        let d = load(&dir).unwrap();
        assert_eq!(d.files.len(), MAX_UNTRACKED_FILES + 50);
        let read = d.files.iter().filter(|f| !f.unread).count();
        assert_eq!(read, MAX_UNTRACKED_FILES);
        assert!(
            d.files
                .iter()
                .filter(|f| f.unread)
                .all(|f| f.hunks.is_empty())
        );
    }

    #[test]
    fn sin_seguir_con_tope_de_bytes() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.txt"), "x\n").unwrap();
        commit_all(&dir);
        // Doce archivos de 1 MB justo (caben uno a uno): solo ocho entran en los 8 MB.
        let mb: Vec<u8> = b"0123456789abcde\n".repeat(MAX_FILE as usize / 16);
        for i in 0..12 {
            std::fs::write(dir.join(format!("f{i:02}.txt")), &mb).unwrap();
        }
        let d = load(&dir).unwrap();
        let read: u64 = d.files.iter().filter(|f| !f.unread).map(|_| MAX_FILE).sum();
        assert_eq!(read, MAX_UNTRACKED_BYTES);
        assert_eq!(d.files.iter().filter(|f| f.unread).count(), 4);
    }

    #[test]
    fn enlace_sin_seguir_no_se_sigue() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.txt"), "x\n").unwrap();
        commit_all(&dir);
        std::os::unix::fs::symlink("/etc/hosts", dir.join("enlace")).unwrap();
        let d = load(&dir).unwrap();
        let f = d.files.iter().find(|f| f.path == "enlace").unwrap();
        assert!(f.unread && f.hunks.is_empty());
    }

    #[test]
    fn seguido_de_mas_de_un_mega_sale_grande() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.txt"), "x\n").unwrap();
        commit_all(&dir);
        // Pocas líneas (menos de BIG_LINES) pero más de 1 MB entre todas.
        let linea = "y".repeat(1_000);
        let body: String = (0..1_100).map(|_| format!("{linea}\n")).collect();
        std::fs::write(dir.join("a.txt"), body).unwrap();
        let d = load(&dir).unwrap();
        let f = &d.files[0];
        assert!(f.added < BIG_LINES);
        assert!(f.big && f.heavy);
    }

    #[test]
    fn linea_de_head_entera() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        let largo = "é".repeat(MAX_LINE_CHARS + 500);
        std::fs::write(dir.join("a.txt"), format!("x\n{largo}\n")).unwrap();
        commit_all(&dir);
        std::fs::write(dir.join("a.txt"), "otro\n").unwrap();
        let f = blank("a.txt".into());
        assert_eq!(head_line(&dir, &f, 2).as_deref(), Some(largo.as_str()));
        assert_eq!(head_line(&dir, &f, 1).as_deref(), Some("x"));
        assert_eq!(head_line(&dir, &f, 3), None);
        assert_eq!(head_line(&dir, &blank("no.txt".into()), 1), None);
        // En HEAD pasa de `MAX_FILE`: no se lee.
        let grande = format!("{largo}\n").repeat(MAX_FILE as usize / largo.len() + 2);
        std::fs::write(dir.join("g.txt"), &grande).unwrap();
        commit_all(&dir);
        assert_eq!(head_line(&dir, &blank("g.txt".into()), 1), None);
    }

    #[test]
    fn linea_larguisima_se_corta() {
        let largo = "é".repeat(MAX_LINE_CHARS + 500);
        let t = format!("diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -0,0 +1 @@\n+{largo}\n");
        let f = &parse(&t)[0];
        let text = &f.hunks[0].lines[0].text;
        assert_eq!(text.chars().count(), MAX_LINE_CHARS + 1);
        assert!(text.ends_with('\u{2026}'));
        assert_eq!(cut("corta"), "corta");
    }

    /// Salida de `git` en una prueba (falla si git falla).
    fn salida(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "core.quotePath=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} falló");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn lineas(n: u32) -> String {
        (1..=n).map(|i| format!("l{i}\n")).collect()
    }

    /// `lineas(n)` con la línea `i` (desde 1) cambiada por `por`.
    fn con(n: u32, cambios: &[(u32, &str)]) -> String {
        (1..=n)
            .map(|i| match cambios.iter().find(|(j, _)| *j == i) {
                Some((_, t)) => format!("{t}\n"),
                None => format!("l{i}\n"),
            })
            .collect()
    }

    fn archivo<'a>(d: &'a Diff, ruta: &str) -> &'a File {
        d.files.iter().find(|f| f.path == ruta).unwrap()
    }

    fn op(ruta: &str, hunks: &[usize]) -> StageOp {
        StageOp {
            path: ruta.into(),
            hunks: hunks.to_vec(),
        }
    }

    /// `git mv q.txt p.txt` y reescribir `p.txt` casi entero: la vista ve Added + Deleted y el
    /// índice (sin `--no-renames`) vería un renombrado: `s` daba siempre «índice cambió».
    fn renombrado_y_reescrito(config: Option<(&str, &str)>) {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        if let Some((k, v)) = config {
            run(&dir, &["config", k, v]);
        }
        std::fs::write(dir.join("q.txt"), lineas(20)).unwrap();
        commit_all(&dir);
        run(&dir, &["mv", "q.txt", "p.txt"]);
        let nuevo: String = (1..=20).map(|i| format!("otra{i}\n")).collect();
        std::fs::write(dir.join("p.txt"), nuevo).unwrap();
        // `git mv` ya dejó `q.txt` borrado en el índice (preparado entero), así que `s` sobre
        // él lo quita: lo que cuenta es que ninguno dé `Stale`.
        let d = load(&dir).unwrap();
        apply_stage(&dir, archivo(&d, "p.txt"), &op("p.txt", &[])).unwrap();
        let estado = salida(&dir, &["diff", "--cached", "--no-renames", "--name-status"]);
        assert!(
            estado.contains("D\tq.txt") && estado.contains("A\tp.txt"),
            "{estado}"
        );
        assert!(salida(&dir, &["diff", "--name-only", "p.txt"]).is_empty());
        let d = load(&dir).unwrap();
        apply_stage(&dir, archivo(&d, "q.txt"), &op("q.txt", &[])).unwrap();
        let estado = salida(&dir, &["diff", "--cached", "--no-renames", "--name-status"]);
        assert_eq!(estado.trim(), "A\tp.txt", "{estado}");
    }

    #[test]
    fn renombrado_y_reescrito_se_prepara() {
        renombrado_y_reescrito(None);
    }

    #[test]
    fn renombrado_y_reescrito_con_copias_se_prepara() {
        renombrado_y_reescrito(Some(("diff.renames", "copies")));
    }

    /// Repo con `q.txt` (20 líneas) renombrado a `p.txt` con dos líneas cambiadas.
    fn renombrado_con_cambios() -> (PathBuf, Limpiar) {
        let dir = repo();
        let g = Limpiar(dir.clone());
        std::fs::write(dir.join("q.txt"), lineas(20)).unwrap();
        commit_all(&dir);
        run(&dir, &["mv", "q.txt", "p.txt"]);
        std::fs::write(dir.join("p.txt"), con(20, &[(3, "X3"), (9, "X9")])).unwrap();
        (dir, g)
    }

    fn renombrado(d: &Diff) -> &File {
        let f = archivo(d, "p.txt");
        assert!(matches!(&f.status, Status::Renamed { from } if from == "q.txt"));
        f
    }

    #[test]
    fn renombrado_preparado_entero_lee_full_y_se_quita() {
        let (dir, _g) = renombrado_con_cambios();
        run(&dir, &["add", "-A"]);
        let d = load(&dir).unwrap();
        let f = renombrado(&d);
        assert_eq!(f.stage(), Stage::Full);
        assert!((0..f.hunks.len()).all(|h| f.hunk_stage(h) == Stage::Full));
        apply_stage(&dir, f, &op("p.txt", &[])).unwrap();
        assert!(salida(&dir, &["diff", "--cached", "--name-status"]).is_empty());
        let d = load(&dir).unwrap();
        assert_eq!(archivo(&d, "p.txt").stage(), Stage::None);
    }

    #[test]
    fn renombrado_sin_preparar_se_prepara_y_se_quita() {
        let (dir, _g) = renombrado_con_cambios();
        // `git mv` ya dejó el renombrado en el índice y los cambios sin preparar.
        let d = load(&dir).unwrap();
        let f = renombrado(&d);
        assert_eq!(f.stage(), Stage::Partial);
        // Por bloque: lo prepara entero igual (los renombrados van enteros).
        apply_stage(&dir, f, &op("p.txt", &[0])).unwrap();
        let estado = salida(&dir, &["diff", "--cached", "--name-status"]);
        assert!(
            estado.starts_with("R") && estado.contains("q.txt\tp.txt"),
            "{estado}"
        );
        assert!(salida(&dir, &["diff", "--name-only"]).is_empty());
        let d = load(&dir).unwrap();
        let f = renombrado(&d);
        assert_eq!(f.stage(), Stage::Full);
        apply_stage(&dir, f, &op("p.txt", &[0])).unwrap();
        assert!(salida(&dir, &["diff", "--cached", "--name-status"]).is_empty());
        let d = load(&dir).unwrap();
        assert_eq!(archivo(&d, "p.txt").stage(), Stage::None);
    }

    #[test]
    fn renombrado_con_la_vieja_sin_preparar_se_prepara() {
        let (dir, _g) = renombrado_con_cambios();
        // Ninguna línea preparada: la ruta vieja vuelve a estar borrada solo en el disco.
        run(&dir, &["reset", "-q", "--", "q.txt"]);
        let d = load(&dir).unwrap();
        let f = renombrado(&d);
        assert_eq!(f.stage(), Stage::None);
        apply_stage(&dir, f, &op("p.txt", &[])).unwrap();
        let estado = salida(&dir, &["diff", "--cached", "--name-status"]);
        assert!(estado.contains("q.txt\tp.txt"), "{estado}");
        assert!(salida(&dir, &["diff", "--name-only"]).is_empty());
    }

    #[test]
    fn renombrado_con_la_vieja_solo_editada_no_lee_full() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("q.txt"), lineas(20)).unwrap();
        commit_all(&dir);
        // Una edición de q.txt preparada; luego q.txt se borra del disco y p.txt se añade
        // con el mismo contenido: `A p.txt` / `MD q.txt`, la vieja no está borrada en el índice.
        std::fs::write(dir.join("q.txt"), con(20, &[(3, "X3")])).unwrap();
        run(&dir, &["add", "q.txt"]);
        std::fs::copy(dir.join("q.txt"), dir.join("p.txt")).unwrap();
        std::fs::remove_file(dir.join("q.txt")).unwrap();
        run(&dir, &["add", "p.txt"]);
        let d = load(&dir).unwrap();
        let f = renombrado(&d);
        assert_ne!(f.stage(), Stage::Full);
        assert!(f.index.from_staged_header.is_empty());
        // `fresh` aplica el mismo filtro que `load`: el diff no está viejo y se prepara.
        assert_eq!(apply_stage(&dir, f, &op("p.txt", &[])), Ok(()));
        let estado = salida(&dir, &["diff", "--cached", "--name-status"]);
        assert!(estado.contains("q.txt\tp.txt"), "{estado}");
        assert!(salida(&dir, &["diff", "--name-only"]).is_empty());
        let d = load(&dir).unwrap();
        assert_eq!(renombrado(&d).stage(), Stage::Full);
    }

    /// Un repo con `app/[slug]/page.tsx` y `app/s/page.tsx`: sin rutas literales, el primero
    /// es un patrón que casa con el segundo.
    fn repo_con_corchetes() -> (PathBuf, Limpiar) {
        let dir = repo();
        let g = Limpiar(dir.clone());
        for d in ["app/[slug]", "app/s"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
            std::fs::write(dir.join(d).join("page.tsx"), lineas(20)).unwrap();
        }
        commit_all(&dir);
        (dir, g)
    }

    #[test]
    fn renombrado_con_corchetes_no_toca_la_hermana() {
        let (dir, _g) = repo_con_corchetes();
        run(&dir, &["mv", "app/[slug]/page.tsx", "app/[slug]/p2.tsx"]);
        std::fs::write(dir.join("app/[slug]/p2.tsx"), con(20, &[(3, "X3")])).unwrap();
        // La vieja, sin preparar: `s` la quita con `rm --cached` (aquí, literal a mano).
        run(
            &dir,
            &["reset", "-q", "--", ":(literal)app/[slug]/page.tsx"],
        );
        let d = load(&dir).unwrap();
        let f = archivo(&d, "app/[slug]/p2.tsx");
        assert!(matches!(f.status, Status::Renamed { .. }), "{:?}", f.status);
        assert_ne!(f.stage(), Stage::Full);
        apply_stage(&dir, f, &op("app/[slug]/p2.tsx", &[])).unwrap();
        let estado = salida(&dir, &["diff", "--cached", "--name-status"]);
        assert!(!estado.contains("app/s/"), "{estado}");
        assert!(estado.contains("app/[slug]/page.tsx"), "{estado}");
        // Quitarlo del índice tampoco toca la hermana.
        let d = load(&dir).unwrap();
        let f = archivo(&d, "app/[slug]/p2.tsx");
        assert_eq!(f.stage(), Stage::Full);
        apply_stage(&dir, f, &op("app/[slug]/p2.tsx", &[])).unwrap();
        assert!(salida(&dir, &["diff", "--cached", "--name-status"]).is_empty());
        assert!(!salida(&dir, &["status", "--porcelain"]).contains("app/s/"));
    }

    #[test]
    fn add_y_reset_con_corchetes_no_tocan_la_hermana() {
        let (dir, _g) = repo_con_corchetes();
        std::fs::write(dir.join("app/[slug]/page.tsx"), con(20, &[(3, "X3")])).unwrap();
        std::fs::write(dir.join("app/s/page.tsx"), con(20, &[(5, "X5")])).unwrap();
        let d = load(&dir).unwrap();
        let f = archivo(&d, "app/[slug]/page.tsx");
        apply_stage(&dir, f, &op("app/[slug]/page.tsx", &[])).unwrap();
        assert_eq!(
            salida(&dir, &["diff", "--cached", "--name-only"]).trim(),
            "app/[slug]/page.tsx"
        );
        // Con las dos en el índice, quitar la de corchetes deja la hermana.
        run(&dir, &["add", "app/s/page.tsx"]);
        let d = load(&dir).unwrap();
        let f = archivo(&d, "app/[slug]/page.tsx");
        assert_eq!(f.stage(), Stage::Full);
        apply_stage(&dir, f, &op("app/[slug]/page.tsx", &[])).unwrap();
        assert_eq!(
            salida(&dir, &["diff", "--cached", "--name-only"]).trim(),
            "app/s/page.tsx"
        );
    }

    #[test]
    fn renombrado_parcial_lee_partial_y_se_prepara() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("q.txt"), lineas(20)).unwrap();
        commit_all(&dir);
        run(&dir, &["mv", "q.txt", "p.txt"]);
        // Solo el primer cambio, preparado; el segundo, no.
        std::fs::write(dir.join("p.txt"), con(20, &[(3, "X3")])).unwrap();
        run(&dir, &["add", "p.txt"]);
        std::fs::write(dir.join("p.txt"), con(20, &[(3, "X3"), (18, "X18")])).unwrap();
        let d = load(&dir).unwrap();
        let f = renombrado(&d);
        assert_eq!(f.stage(), Stage::Partial);
        apply_stage(&dir, f, &op("p.txt", &[0])).unwrap();
        let d = load(&dir).unwrap();
        assert_eq!(renombrado(&d).stage(), Stage::Full);
        assert!(salida(&dir, &["diff", "--name-only"]).is_empty());
    }

    #[test]
    fn linea_preparada_por_lado() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.txt"), lineas(20)).unwrap();
        commit_all(&dir);
        // Dos líneas añadidas tras la 3 y la 5 quitada; todo al índice.
        let mut v: Vec<String> = lineas(20).lines().map(String::from).collect();
        v.remove(4);
        v.insert(3, "A".into());
        v.insert(4, "B".into());
        std::fs::write(dir.join("a.txt"), v.join("\n") + "\n").unwrap();
        run(&dir, &["add", "a.txt"]);
        // Luego se cambia la 7 (HEAD), en el mismo bloque, sin preparar.
        let i7 = v.iter().position(|l| l == "l7").unwrap();
        v[i7] = "X7".into();
        std::fs::write(dir.join("a.txt"), v.join("\n") + "\n").unwrap();
        let d = load(&dir).unwrap();
        let f = archivo(&d, "a.txt");
        assert_eq!(f.hunks.len(), 1);
        let h = &f.hunks[0];
        let marca = |pred: &dyn Fn(&Line) -> bool| {
            let i = h.lines.iter().position(pred).unwrap();
            f.line_staged(0, i)
        };
        assert!(marca(&|l| l.kind == Kind::Added && l.text == "A"));
        assert!(marca(&|l| l.kind == Kind::Added && l.text == "B"));
        assert!(marca(&|l| l.kind == Kind::Removed && l.text == "l5"));
        assert!(!marca(&|l| l.kind == Kind::Removed && l.text == "l7"));
        assert!(!marca(&|l| l.kind == Kind::Added && l.text == "X7"));
        assert!(!marca(&|l| l.kind == Kind::Context));
        assert_eq!(f.hunk_stage(0), Stage::Partial);
        assert_eq!(f.stage(), Stage::Partial);
    }

    /// Repo con `a.txt` de 100 líneas y cambios sin preparar en la 5 y la 90.
    fn dos_bloques() -> PathBuf {
        let dir = repo();
        std::fs::write(dir.join("a.txt"), lineas(100)).unwrap();
        commit_all(&dir);
        std::fs::write(
            dir.join("a.txt"),
            con(100, &[(5, "cinco"), (90, "noventa")]),
        )
        .unwrap();
        dir
    }

    #[test]
    fn preparar_un_bloque_solo() {
        let dir = dos_bloques();
        let _g = Limpiar(dir.clone());
        let d = load(&dir).unwrap();
        let f = archivo(&d, "a.txt");
        assert_eq!(f.hunks.len(), 2);
        assert_eq!(f.stage(), Stage::None);
        apply_stage(&d.root, f, &op("a.txt", &[0])).unwrap();
        assert_eq!(
            salida(&dir, &["diff", "--cached", "--name-only"]),
            "a.txt\n"
        );
        let cached = salida(&dir, &["diff", "--cached", "-U0"]);
        assert!(cached.contains("@@ -5 +5 @@"), "{cached}");
        assert!(
            !cached.contains("noventa") && !cached.contains("-l90"),
            "{cached}"
        );
        let d = load(&dir).unwrap();
        let f = archivo(&d, "a.txt");
        assert_eq!(f.hunk_stage(0), Stage::Full);
        assert_eq!(f.hunk_stage(1), Stage::None);
        assert_eq!(f.stage(), Stage::Partial);
    }

    #[test]
    fn quitar_un_bloque_preparado() {
        let dir = dos_bloques();
        let _g = Limpiar(dir.clone());
        let d = load(&dir).unwrap();
        apply_stage(&d.root, archivo(&d, "a.txt"), &op("a.txt", &[0])).unwrap();
        let d = load(&dir).unwrap();
        apply_stage(&d.root, archivo(&d, "a.txt"), &op("a.txt", &[0])).unwrap();
        assert_eq!(salida(&dir, &["diff", "--cached"]), "");
        // El árbol de trabajo no se toca.
        let d = load(&dir).unwrap();
        assert_eq!(archivo(&d, "a.txt").hunks.len(), 2);
        assert_eq!(archivo(&d, "a.txt").stage(), Stage::None);
    }

    #[test]
    fn parcial_prepara_lo_que_falta() {
        let dir = dos_bloques();
        let _g = Limpiar(dir.clone());
        let d = load(&dir).unwrap();
        apply_stage(&d.root, archivo(&d, "a.txt"), &op("a.txt", &[0])).unwrap();
        // Una línea más en el bloque ya preparado.
        let mut t = con(100, &[(5, "cinco"), (90, "noventa")]);
        t = t.replacen("l6\n", "l6\nnueva\n", 1);
        std::fs::write(dir.join("a.txt"), &t).unwrap();
        let d = load(&dir).unwrap();
        let f = archivo(&d, "a.txt");
        assert_eq!(f.hunk_stage(0), Stage::Partial);
        apply_stage(&d.root, f, &op("a.txt", &[0])).unwrap();
        let d = load(&dir).unwrap();
        let f = archivo(&d, "a.txt");
        assert_eq!(f.hunk_stage(0), Stage::Full);
        // Solo lo que faltaba: el otro bloque sigue sin preparar.
        assert_eq!(f.hunk_stage(1), Stage::None);
    }

    #[test]
    fn archivo_entero_y_sin_seguir() {
        let dir = dos_bloques();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("nuevo.txt"), "x\n").unwrap();
        let d = load(&dir).unwrap();
        apply_stage(&d.root, archivo(&d, "a.txt"), &op("a.txt", &[])).unwrap();
        let n = archivo(&d, "nuevo.txt");
        assert_eq!(n.stage(), Stage::None);
        assert!(!n.line_staged(0, 0));
        // Sin seguir: entero aunque se pida un bloque.
        apply_stage(&d.root, n, &op("nuevo.txt", &[0])).unwrap();
        assert_eq!(salida(&dir, &["diff", "--name-only"]), "");
        assert!(
            salida(&dir, &["ls-files"])
                .lines()
                .any(|l| l == "nuevo.txt")
        );
        let d = load(&dir).unwrap();
        assert_eq!(archivo(&d, "a.txt").stage(), Stage::Full);
        assert_eq!(archivo(&d, "nuevo.txt").stage(), Stage::Full);
        // Entero otra vez: se quita.
        apply_stage(&d.root, archivo(&d, "a.txt"), &op("a.txt", &[])).unwrap();
        assert_eq!(
            salida(&dir, &["diff", "--cached", "--name-only"]),
            "nuevo.txt\n"
        );
    }

    #[test]
    fn repo_sin_commits_prepara_y_quita() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.txt"), "uno\ndos\n").unwrap();
        let d = load(&dir).unwrap();
        apply_stage(&d.root, archivo(&d, "a.txt"), &op("a.txt", &[])).unwrap();
        assert_eq!(salida(&dir, &["ls-files"]), "a.txt\n");
        let d = load(&dir).unwrap();
        let f = archivo(&d, "a.txt");
        assert_eq!(f.status, Status::Added);
        assert_eq!(f.stage(), Stage::Full);
        assert!(f.line_staged(0, 0));
        apply_stage(&d.root, f, &op("a.txt", &[])).unwrap();
        assert_eq!(salida(&dir, &["ls-files"]), "");
        // Por bloque también entra y sale.
        let d = load(&dir).unwrap();
        apply_stage(&d.root, archivo(&d, "a.txt"), &op("a.txt", &[])).unwrap();
        let d = load(&dir).unwrap();
        apply_stage(&d.root, archivo(&d, "a.txt"), &op("a.txt", &[0])).unwrap();
        assert_eq!(salida(&dir, &["ls-files"]), "");
    }

    #[test]
    fn ruta_con_espacios_y_acentos_aplica() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        let ruta = "mis notas/canción.md";
        std::fs::create_dir_all(dir.join("mis notas")).unwrap();
        std::fs::write(dir.join(ruta), lineas(30)).unwrap();
        commit_all(&dir);
        std::fs::write(dir.join(ruta), con(30, &[(2, "dos"), (25, "veinticinco")])).unwrap();
        let d = load(&dir).unwrap();
        apply_stage(&d.root, archivo(&d, ruta), &op(ruta, &[1])).unwrap();
        assert_eq!(
            salida(&dir, &["diff", "--cached", "--name-only"]),
            format!("{ruta}\n")
        );
        let d = load(&dir).unwrap();
        let f = archivo(&d, ruta);
        assert_eq!(
            (f.hunk_stage(0), f.hunk_stage(1)),
            (Stage::None, Stage::Full)
        );
        apply_stage(&d.root, f, &op(ruta, &[1])).unwrap();
        assert_eq!(salida(&dir, &["diff", "--cached"]), "");
    }

    #[test]
    fn fin_de_linea_crlf_aplica() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        let crlf = |t: String| t.replace('\n', "\r\n");
        std::fs::write(dir.join("a.txt"), crlf(lineas(30))).unwrap();
        commit_all(&dir);
        std::fs::write(dir.join("a.txt"), crlf(con(30, &[(3, "tres"), (28, "x")]))).unwrap();
        let d = load(&dir).unwrap();
        apply_stage(&d.root, archivo(&d, "a.txt"), &op("a.txt", &[0])).unwrap();
        let d = load(&dir).unwrap();
        let f = archivo(&d, "a.txt");
        assert_eq!(
            (f.hunk_stage(0), f.hunk_stage(1)),
            (Stage::Full, Stage::None)
        );
    }

    #[test]
    fn index_lock_da_error_sin_colgar() {
        let dir = dos_bloques();
        let _g = Limpiar(dir.clone());
        let d = load(&dir).unwrap();
        std::fs::write(dir.join(".git/index.lock"), "").unwrap();
        let f = archivo(&d, "a.txt");
        for o in [op("a.txt", &[0]), op("a.txt", &[])] {
            let t = Instant::now();
            let e = apply_stage(&d.root, f, &o).unwrap_err();
            assert!(t.elapsed() < Duration::from_secs(2));
            assert!(
                matches!(&e, StageError::Git(e) if e.contains("index.lock")),
                "{e:?}"
            );
        }
    }

    /// Lo que hay en el índice para `ruta`.
    fn indice(dir: &Path, ruta: &str) -> String {
        salida(dir, &["show", &format!(":{ruta}")])
    }

    /// Las líneas de `t` con `extra` insertadas tras la línea `tras` (desde 1; 0 = al principio).
    fn insertar(t: &str, tras: usize, extra: &[&str]) -> String {
        let mut v: Vec<&str> = t.lines().collect();
        for (i, e) in extra.iter().enumerate() {
            v.insert(tras + i, e);
        }
        v.join("\n") + "\n"
    }

    #[test]
    fn preparar_un_bloque_tras_otro_que_inserta() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.txt"), lineas(30)).unwrap();
        commit_all(&dir);
        let t = insertar(&lineas(30), 25, &["Y"]);
        let t = insertar(&t, 2, &["n1", "n2", "n3"]);
        std::fs::write(dir.join("a.txt"), t).unwrap();
        let d = load(&dir).unwrap();
        assert_eq!(archivo(&d, "a.txt").hunks.len(), 2);
        apply_stage(&d.root, archivo(&d, "a.txt"), &op("a.txt", &[1])).unwrap();
        assert_eq!(indice(&dir, "a.txt"), insertar(&lineas(30), 25, &["Y"]));
    }

    #[test]
    fn quitar_un_bloque_tras_otro_que_cambia_el_largo() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.txt"), lineas(30)).unwrap();
        commit_all(&dir);
        let con_tres = insertar(&lineas(30), 2, &["n1", "n2", "n3"]);
        std::fs::write(dir.join("a.txt"), con_tres.replace("l25\n", "")).unwrap();
        run(&dir, &["add", "a.txt"]);
        let d = load(&dir).unwrap();
        let f = archivo(&d, "a.txt");
        assert_eq!(
            (f.hunk_stage(0), f.hunk_stage(1)),
            (Stage::Full, Stage::Full)
        );
        apply_stage(&d.root, f, &op("a.txt", &[1])).unwrap();
        assert_eq!(indice(&dir, "a.txt"), con_tres);
    }

    #[test]
    fn preparar_con_lineas_repetidas_va_a_su_sitio() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        let ab: String = (0..40)
            .map(|i| if i % 2 == 0 { "a\n" } else { "b\n" })
            .collect();
        std::fs::write(dir.join("a.txt"), &ab).unwrap();
        commit_all(&dir);
        let mut v: Vec<&str> = ab.lines().collect();
        v[19] = "CHG";
        let cambiado = v.join("\n") + "\n";
        std::fs::write(dir.join("a.txt"), insertar(&cambiado, 0, &["x", "y"])).unwrap();
        let d = load(&dir).unwrap();
        assert_eq!(archivo(&d, "a.txt").hunks.len(), 2);
        apply_stage(&d.root, archivo(&d, "a.txt"), &op("a.txt", &[1])).unwrap();
        assert_eq!(indice(&dir, "a.txt"), cambiado);
        // Y al revés: quitar solo ese bloque con el de arriba también preparado.
        run(&dir, &["add", "a.txt"]);
        let d = load(&dir).unwrap();
        apply_stage(&d.root, archivo(&d, "a.txt"), &op("a.txt", &[1])).unwrap();
        assert_eq!(indice(&dir, "a.txt"), insertar(&ab, 0, &["x", "y"]));
    }

    #[test]
    fn rehacer_cabeceras_con_todos_los_bloques_no_cambia_nada() {
        // Diff -U0 con inserción (+3), borrado (−2) y cambio: con todos los bloques, las
        // cabeceras rehechas son las de git, en los dos sentidos.
        let t = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -2,0 +3,3 @@ f\n+a\n+b\n+c\n@@ -10,2 +12,0 @@\n-d\n-e\n@@ -20,1 +21,1 @@\n-f\n+g\n";
        let files = parse_raw(t);
        let hunks = &files[0].2;
        for reverse in [false, true] {
            let mut shift = 0;
            for h in hunks {
                assert_eq!(rebase_hunk(h, shift, reverse), h.text);
                shift += i64::from(h.new_len) - i64::from(h.old_len);
            }
        }
        // Solo el tercero, sin los dos de antes: su lado de destino vuelve a la línea 20.
        assert!(rebase_hunk(&hunks[2], 0, false).starts_with("@@ -20,1 +20,1 @@\n"));
        assert!(rebase_hunk(&hunks[2], 0, true).starts_with("@@ -21,1 +21,1 @@\n"));
        // Solo el borrado: «tras la línea 9» en el lado nuevo.
        assert!(rebase_hunk(&hunks[1], 0, false).starts_with("@@ -10,2 +9,0 @@\n"));
        // Archivo nuevo (`-0,0 +1,N`): sigue igual.
        let nuevo =
            &parse_raw("diff --git a/y b/y\n--- /dev/null\n+++ b/y\n@@ -0,0 +1 @@\n+h\n")[0].2[0];
        assert!(rebase_hunk(nuevo, 0, false).starts_with("@@ -0,0 +1,1 @@\n"));
        assert!(rebase_hunk(nuevo, 0, true).starts_with("@@ -0,0 +1,1 @@\n"));
    }

    #[test]
    fn diff_viejo_no_prepara_y_deja_el_indice() {
        // El caso de la revisión: se prepara el bloque que añade 3 líneas arriba y, con el diff
        // de antes, el que añade «Y» tras l25. Sin la comprobación, «Y» caía tras l22.
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.txt"), lineas(30)).unwrap();
        commit_all(&dir);
        let t = insertar(&lineas(30), 25, &["Y"]);
        let t = insertar(&t, 2, &["n1", "n2", "n3"]);
        std::fs::write(dir.join("a.txt"), t).unwrap();
        let viejo = load(&dir).unwrap();
        let f = archivo(&viejo, "a.txt");
        assert_eq!(f.hunks.len(), 2);
        apply_stage(&viejo.root, f, &op("a.txt", &[0])).unwrap();
        let antes = indice(&dir, "a.txt");
        assert_eq!(antes, insertar(&lineas(30), 2, &["n1", "n2", "n3"]));
        assert_eq!(
            apply_stage(&viejo.root, f, &op("a.txt", &[1])),
            Err(StageError::Stale)
        );
        assert_eq!(indice(&dir, "a.txt"), antes);
        // Lo mismo con el archivo entero y con un `git add` desde la terminal.
        let d = load(&dir).unwrap();
        run(&dir, &["add", "a.txt"]);
        let f = archivo(&d, "a.txt");
        assert_eq!(
            apply_stage(&d.root, f, &op("a.txt", &[])),
            Err(StageError::Stale)
        );
        // Con el diff nuevo, sí.
        let d = load(&dir).unwrap();
        apply_stage(&d.root, archivo(&d, "a.txt"), &op("a.txt", &[1])).unwrap();
        assert_eq!(
            indice(&dir, "a.txt"),
            insertar(&lineas(30), 2, &["n1", "n2", "n3"])
        );
    }

    #[test]
    fn diff_cc_no_se_cuela_en_el_archivo_anterior() {
        let t = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-x\n+y\ndiff --cc b\nindex 1,2..0\n--- a/b\n+++ b/b\n@@@ -1,1 -1,1 +1,5 @@@\n++<<<<<<< HEAD\ndiff --git a/c b/c\n--- a/c\n+++ b/c\n@@ -2,0 +3 @@\n+z\n";
        let fs = parse_raw(t);
        assert_eq!(fs.len(), 2);
        assert_eq!(fs[0].2[0].text, "@@ -1 +1 @@\n-x\n+y\n");
        assert_eq!(fs[1].0, "c");
        assert_eq!(
            unmerged("* Unmerged path a.txt\n* Unmerged path c ñ.txt\n"),
            ["a.txt", "c ñ.txt"]
        );
    }

    #[test]
    fn conflicto_no_se_prepara_ni_se_resuelve() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.txt"), "a\nb\nc\n").unwrap();
        std::fs::write(dir.join("z.txt"), "x\n").unwrap();
        commit_all(&dir);
        run(&dir, &["checkout", "-q", "-b", "otra"]);
        std::fs::write(dir.join("a.txt"), "a\nB\nc\n").unwrap();
        commit_all(&dir);
        run(&dir, &["checkout", "-q", "-"]);
        std::fs::write(dir.join("a.txt"), "a\nBB\nc\n").unwrap();
        commit_all(&dir);
        // El merge falla por el conflicto (no se usa `run`, que exige éxito).
        let ok = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["merge", "-q", "otra"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(!ok);
        std::fs::write(dir.join("z.txt"), "x\ny\n").unwrap();
        let d = load(&dir).unwrap();
        let f = archivo(&d, "a.txt");
        assert!(f.conflict);
        assert_ne!(f.stage(), Stage::Full);
        assert!(!f.hunks.is_empty());
        assert!((0..f.hunks[0].lines.len()).all(|i| !f.line_staged(0, i)));
        // El otro archivo sigue como siempre.
        let z = archivo(&d, "z.txt");
        assert!(!z.conflict && z.index.unstaged.len() == 1);
        for o in [op("a.txt", &[]), op("a.txt", &[0])] {
            assert_eq!(apply_stage(&d.root, f, &o), Err(StageError::Conflict));
        }
        // Aunque el diff fuera de antes del conflicto: lo ve la comprobación.
        let mut viejo = f.clone();
        viejo.conflict = false;
        assert_eq!(
            apply_stage(&d.root, &viejo, &op("a.txt", &[])),
            Err(StageError::Conflict)
        );
        assert!(salida(&dir, &["ls-files", "-u"]).contains("a.txt"));
    }

    #[test]
    fn seen_dice_si_el_diff_se_pidio_despues() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.txt"), "uno\n").unwrap();
        let ctx = egui::Context::default();
        let mut w = Watch::new();
        w.get(&ctx, &dir, 1, true);
        let (_, v) = esperar(&mut w, &ctx, &dir, 1);
        // Acaba un `s`: lo que hay se pidió antes.
        let l = launched();
        assert!(w.seen() <= l);
        // La consulta urgente de después da el mismo diff (no sube la versión), pero cuenta.
        w.get(&ctx, &dir, 1, true);
        for _ in 0..500 {
            let (_, v2) = w.get(&ctx, &dir, 1, false);
            if w.seen() > l {
                assert_eq!(v2, v);
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no llegó el diff pedido después");
    }

    /// Clases de los tramos de una línea, con su texto.
    fn clases(linea: &str, tramos: &[highlight::Span]) -> Vec<(String, highlight::Class)> {
        tramos
            .iter()
            .map(|s| (linea[s.start as usize..s.end as usize].to_string(), s.class))
            .collect()
    }

    #[test]
    fn resalta_lado_nuevo_y_viejo() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.rs"), "fn a() {\n    let x = 1;\n}\n").unwrap();
        commit_all(&dir);
        std::fs::write(dir.join("a.rs"), "fn a() {\n    let y = \"dos\";\n}\n").unwrap();
        let mut d = load(&dir).unwrap();
        highlight(&mut d, None);
        let f = archivo(&d, "a.rs");
        let hl = f.hl.as_ref().expect("un .rs modificado se resalta");
        let lineas = &f.hunks[0].lines;
        let nueva = lineas.iter().find(|l| l.kind == Kind::Added).unwrap();
        let vieja = lineas.iter().find(|l| l.kind == Kind::Removed).unwrap();
        let n = nueva.new.unwrap() as usize;
        let o = vieja.old.unwrap() as usize;
        let c = clases(&nueva.text, &hl.new[n - 1]);
        assert!(
            c.contains(&("let".into(), highlight::Class::Keyword)),
            "{c:?}"
        );
        assert!(
            c.contains(&("\"dos\"".into(), highlight::Class::String)),
            "{c:?}"
        );
        let c = clases(&vieja.text, &hl.old[o - 1]);
        assert!(
            c.contains(&("let".into(), highlight::Class::Keyword)),
            "{c:?}"
        );
        assert!(
            c.contains(&("1".into(), highlight::Class::Constant)),
            "{c:?}"
        );
        // El contexto (la primera línea) sale del lado nuevo.
        assert!(!hl.new[0].is_empty());
    }

    #[test]
    fn borrado_se_resalta_desde_head() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("b.rs"), "fn b() {}\n").unwrap();
        std::fs::write(dir.join("otro.txt"), "x\n").unwrap();
        commit_all(&dir);
        std::fs::remove_file(dir.join("b.rs")).unwrap();
        let mut d = load(&dir).unwrap();
        highlight(&mut d, None);
        let f = archivo(&d, "b.rs");
        assert_eq!(f.status, Status::Deleted);
        let hl = f.hl.as_ref().expect("un borrado se resalta desde HEAD");
        assert!(hl.new.is_empty());
        let c = clases("fn b() {}", &hl.old[0]);
        assert!(
            c.contains(&("fn".into(), highlight::Class::Keyword)),
            "{c:?}"
        );
    }

    #[test]
    fn renombrado_lee_el_viejo_de_su_ruta() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        let cuerpo: String = (0..20).map(|i| format!("let v{i} = {i};\n")).collect();
        std::fs::write(dir.join("viejo.rs"), &cuerpo).unwrap();
        commit_all(&dir);
        run(&dir, &["mv", "viejo.rs", "nuevo.rs"]);
        std::fs::write(
            dir.join("nuevo.rs"),
            cuerpo.replace("let v3 = 3;", "let w = 3;"),
        )
        .unwrap();
        let mut d = load(&dir).unwrap();
        highlight(&mut d, None);
        let f = archivo(&d, "nuevo.rs");
        assert!(matches!(f.status, Status::Renamed { .. }), "{:?}", f.status);
        let hl = f.hl.as_ref().unwrap();
        let c = clases("let v3 = 3;", &hl.old[3]);
        assert!(
            c.contains(&("let".into(), highlight::Class::Keyword)),
            "{c:?}"
        );
    }

    #[test]
    fn enorme_no_se_resalta() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        let cuerpo: String = (0..BIG_LINES + 10)
            .map(|i| format!("let v{i} = {i};\n"))
            .collect();
        std::fs::write(dir.join("e.rs"), &cuerpo).unwrap();
        commit_all(&dir);
        std::fs::write(
            dir.join("e.rs"),
            cuerpo.replace("let v5 = 5;", "let w = 5;"),
        )
        .unwrap();
        let mut d = load(&dir).unwrap();
        highlight(&mut d, None);
        let f = archivo(&d, "e.rs");
        assert!(!f.big && !f.heavy);
        assert!(f.hl.is_none());
    }

    #[test]
    fn sin_gramatica_none() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.xyz"), "let x = 1;\n").unwrap();
        commit_all(&dir);
        std::fs::write(dir.join("a.xyz"), "let x = 2;\n").unwrap();
        let mut d = load(&dir).unwrap();
        highlight(&mut d, None);
        assert!(archivo(&d, "a.xyz").hl.is_none());
    }

    #[test]
    fn sin_cambios_reutiliza() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.rs"), "let x = 1;\n").unwrap();
        std::fs::write(dir.join("b.ts"), "let y = 1;\n").unwrap();
        commit_all(&dir);
        std::fs::write(dir.join("a.rs"), "let x = 2;\n").unwrap();
        std::fs::write(dir.join("b.ts"), "let y = 2;\n").unwrap();
        let mut d1 = load(&dir).unwrap();
        highlight(&mut d1, None);
        let mut d2 = load(&dir).unwrap();
        highlight(&mut d2, Some(&d1));
        let hl = |d: &Diff, p: &str| archivo(d, p).hl.clone().unwrap();
        assert!(Arc::ptr_eq(&hl(&d1, "a.rs"), &hl(&d2, "a.rs")));
        assert!(Arc::ptr_eq(&hl(&d1, "b.ts"), &hl(&d2, "b.ts")));
        // Igual al anterior: la versión del `Watch` no sube.
        assert_eq!(d1, d2);
        // Solo el que cambió se resalta de nuevo.
        std::fs::write(dir.join("b.ts"), "let y = \"tres\";\n").unwrap();
        let mut d3 = load(&dir).unwrap();
        highlight(&mut d3, Some(&d2));
        assert!(Arc::ptr_eq(&hl(&d2, "a.rs"), &hl(&d3, "a.rs")));
        assert!(!Arc::ptr_eq(&hl(&d2, "b.ts"), &hl(&d3, "b.ts")));
        assert_ne!(hl(&d2, "b.ts"), hl(&d3, "b.ts"));
    }

    #[test]
    fn sin_seguir_se_resalta_y_el_watch_lo_trae() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("n.rs"), "fn n() {}\n").unwrap();
        let ctx = egui::Context::default();
        let mut w = Watch::new();
        w.get(&ctx, &dir, 1, true);
        let (l, _) = esperar(&mut w, &ctx, &dir, 1);
        let Loaded::Ready(d) = l else {
            panic!("sin diff")
        };
        let hl = archivo(&d, "n.rs").hl.clone().expect("el hilo resalta");
        assert!(hl.old.is_empty());
        let c = clases("fn n() {}", &hl.new[0]);
        assert!(
            c.contains(&("fn".into(), highlight::Class::Keyword)),
            "{c:?}"
        );
    }

    #[test]
    fn enlace_seguido_no_se_resalta() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("u.rs"), "fn u() {}\n").unwrap();
        std::fs::write(dir.join("v.rs"), "fn v() {}\n").unwrap();
        std::os::unix::fs::symlink("u.rs", dir.join("l.rs")).unwrap();
        commit_all(&dir);
        std::fs::remove_file(dir.join("l.rs")).unwrap();
        std::os::unix::fs::symlink("v.rs", dir.join("l.rs")).unwrap();
        let mut d = load(&dir).unwrap();
        highlight(&mut d, None);
        // El diff muestra el destino del enlace, no el código de `v.rs`.
        let f = archivo(&d, "l.rs");
        assert!(f.hl.as_ref().is_none_or(|h| h.new.is_empty()), "{:?}", f.hl);
    }

    /// `load` + `highlight` en otro hilo: Some si acaban antes de 5 s.
    fn carga_sin_colgar(dir: &Path) -> Option<Diff> {
        let (tx, rx) = std::sync::mpsc::channel();
        let dir = dir.to_path_buf();
        std::thread::spawn(move || {
            let mut d = load(&dir).unwrap();
            highlight(&mut d, None);
            let _ = tx.send(d);
        });
        rx.recv_timeout(std::time::Duration::from_secs(5)).ok()
    }

    fn mkfifo(path: &Path) {
        let ok = Command::new("mkfifo").arg(path).status().unwrap().success();
        assert!(ok);
    }

    #[test]
    fn fifo_no_cuelga_el_resaltado() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("u.rs"), "fn u() {}\n").unwrap();
        std::os::unix::fs::symlink("u.rs", dir.join("l.rs")).unwrap();
        commit_all(&dir);
        // Un enlace seguido que pasa a apuntar a un FIFO (sin seguir: git no lista los FIFO).
        // Nadie escribe en él: leerlo a través del enlace colgaría el hilo. (Un archivo
        // seguido cambiado por un FIFO no llega aquí: el propio `git diff` falla.)
        mkfifo(&dir.join("tubo.rs"));
        std::fs::remove_file(dir.join("l.rs")).unwrap();
        std::os::unix::fs::symlink("tubo.rs", dir.join("l.rs")).unwrap();
        let d = carga_sin_colgar(&dir).expect("load + highlight se colgaron con un FIFO");
        assert!(archivo(&d, "l.rs").hl.is_none());
    }

    #[test]
    fn lectura_con_tope() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a.rs"), vec![b'x'; 100]).unwrap();
        let leido = read_regular(&dir.join("a.rs"), 10).flatten().unwrap();
        assert_eq!(leido.len(), 11);
        assert!(read_regular(&dir, 10).is_none());
        assert_eq!(read_regular(&dir.join("no.rs"), 10), None);
    }

    #[test]
    fn blobs_por_lotes() {
        let dir = repo();
        let _g = Limpiar(dir.clone());
        std::fs::write(dir.join("a b.txt"), "uno\n").unwrap();
        std::fs::write(dir.join("c.txt"), "").unwrap();
        commit_all(&dir);
        let r = blobs(
            &dir,
            &[
                "HEAD:a b.txt".into(),
                "HEAD:no está blob 3".into(),
                "HEAD:c.txt".into(),
                "HEAD:".into(),
            ],
        );
        assert_eq!(
            r,
            vec![Some(b"uno\n".to_vec()), None, Some(Vec::new()), None]
        );
    }
}
