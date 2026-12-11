//! Datos del panel de revisión de cambios: el diff de la carpeta contra `HEAD` (o contra el
//! árbol vacío si el repo aún no tiene commits) más los archivos sin seguir, leídos con el
//! `git` del sistema. Aquí solo hay datos: ni dibujo ni estado de la interfaz.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Por encima de este número de líneas cambiadas, un archivo se marca como grande.
pub const BIG_LINES: usize = 3_000;
/// Un archivo sin seguir más grande que esto no se lee.
pub const MAX_UNTRACKED: u64 = 1 << 20;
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

fn finish(mut f: File, out: &mut Vec<File>) {
    f.big = f.added + f.removed > BIG_LINES;
    out.push(f);
}

fn blank(path: String) -> File {
    File {
        path,
        status: Status::Modified,
        binary: false,
        big: false,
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
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(f) = cur.take() {
                finish(f, &mut files);
            }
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
            if let Some(h) = f.hunks.last_mut() {
                h.lines.push(Line {
                    kind,
                    old,
                    new,
                    text: body.to_string(),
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
        finish(f, &mut files);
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

/// Un archivo sin seguir, entero como líneas añadidas (o marcado grande/binario sin leerlo).
fn untracked(root: &Path, rel: &str) -> Option<File> {
    let path = root.join(rel);
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut f = blank(rel.to_string());
    f.status = Status::Untracked;
    if meta.len() > MAX_UNTRACKED {
        f.big = true;
        return Some(f);
    }
    let bytes = std::fs::read(&path).ok()?;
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
            text: t.to_string(),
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
    if let Some(list) = git(&root, &["ls-files", "-z", "--others", "--exclude-standard"]) {
        for rel in list.split(|b| *b == 0).filter(|s| !s.is_empty()) {
            if let Some(f) = untracked(&root, &String::from_utf8_lossy(rel)) {
                files.push(f);
            }
        }
    }
    Some(Diff { root, files })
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
        std::fs::write(
            dir.join("grande.txt"),
            vec![b'a'; MAX_UNTRACKED as usize + 1],
        )
        .unwrap();
        std::fs::write(dir.join("bin.dat"), b"ab\0cd").unwrap();
        let d = load(&dir).unwrap();
        let g = d.files.iter().find(|f| f.path == "grande.txt").unwrap();
        assert!(g.big && g.hunks.is_empty());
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
}
