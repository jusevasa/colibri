//! Datos del panel de revisión de cambios: el diff de la carpeta contra `HEAD` (o contra el
//! árbol vacío si el repo aún no tiene commits) más los archivos sin seguir, leídos con el
//! `git` del sistema. Aquí solo hay datos: ni dibujo ni estado de la interfaz.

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

/// El texto de una línea, cortado a `MAX_LINE_CHARS` caracteres con «…» al final.
fn cut(s: &str) -> String {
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
    )?;
    let mut files = parse(&String::from_utf8_lossy(&out));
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

type Stored = (PathBuf, u64, Option<Arc<Diff>>);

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
}

impl Watch {
    pub fn new() -> Self {
        Self {
            result: Arc::new(Mutex::new((PathBuf::new(), 0, None))),
            running: Arc::new(AtomicBool::new(false)),
            asked: None,
            asked_at: Instant::now() - MIN_GAP,
            force: false,
        }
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
                std::thread::spawn(move || {
                    let diff = load(&dir).map(Arc::new);
                    {
                        let mut r = result.lock().unwrap();
                        // Un resultado igual al anterior no sube la versión: la interfaz no
                        // rehace sus filas ni vuelve a leer los tramos abiertos (con un agente
                        // trabajando, cada 3 s aunque no toque archivos).
                        if r.1 == 0 || r.0 != dir || r.2 != diff {
                            let version = r.1 + 1;
                            *r = (dir, version, diff);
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
            Loaded::Pending
        } else {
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
    fn linea_larguisima_se_corta() {
        let largo = "é".repeat(MAX_LINE_CHARS + 500);
        let t = format!("diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -0,0 +1 @@\n+{largo}\n");
        let f = &parse(&t)[0];
        let text = &f.hunks[0].lines[0].text;
        assert_eq!(text.chars().count(), MAX_LINE_CHARS + 1);
        assert!(text.ends_with('\u{2026}'));
        assert_eq!(cut("corta"), "corta");
    }
}
