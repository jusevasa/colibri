//! Edición de un archivo desde el panel de cambios: una copia en memoria del archivo entero
//! (`Buffer`) con cursor, deshacer/rehacer por pasos, qué líneas se tocaron, el mapa entre las
//! líneas del disco (las del lado nuevo del diff) y las del `Buffer`, y el guardado atómico
//! que no pisa lo que otro (el agente) haya escrito entretanto. Puro: sin interfaz.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Posición del cursor: `line` es el índice (desde 0) en el `Buffer` y `col` cuenta `char`s,
/// no bytes, así que nunca cae a mitad de un carácter UTF-8.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub line: usize,
    pub col: usize,
}

/// Huella del archivo en el disco (tamaño y fecha de modificación) al leerlo o guardarlo:
/// si al guardar no coincide, otro lo cambió.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub len: u64,
    pub modified: SystemTime,
}

impl Stamp {
    fn of(meta: &std::fs::Metadata) -> Stamp {
        Stamp {
            len: meta.len(),
            modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        }
    }
}

#[derive(Debug)]
pub enum SaveError {
    /// El archivo cambió en el disco (o desapareció) desde que se leyó: no se escribió nada.
    Changed,
    /// No se pudo escribir; el archivo original sigue como estaba.
    Io(String),
}

/// Qué tipo de edición abrió el paso de deshacer en curso. Escribir letras seguidas o borrar
/// seguido cuenta como un solo paso; lo demás (un salto de línea, un pegado) es un paso suyo.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Type,
    Erase,
    Other,
}

/// Un paso de deshacer: ahora mismo `len` líneas desde `start` ocupan el sitio de `old`
/// (con sus orígenes). Deshacer las cambia por `old`, y lo quitado es el paso de rehacer.
struct Step {
    start: usize,
    len: usize,
    old: Vec<String>,
    old_origin: Vec<Option<u32>>,
    before: Cursor,
    after: Cursor,
}

pub struct Buffer {
    path: PathBuf,
    lines: Vec<String>,
    /// Por cada línea del `Buffer`, la del disco (desde 1) de la que viene, o `None` si es nueva.
    /// Partir una línea deja el origen en la mitad que conserva el principio (o, si se parte
    /// en la columna 0, en la de abajo, que se lleva el texto); unir dos deja el de la primera.
    /// Así el mapa con las líneas del diff sigue exacto se edite donde se edite.
    origin: Vec<Option<u32>>,
    /// Las líneas tal como están en el disco (al abrir o tras el último guardado).
    disk: Vec<String>,
    crlf: bool,
    final_newline: bool,
    /// Permisos al abrir, para recrear el archivo si lo borraron y se fuerza el guardado.
    mode: u32,
    stamp: Stamp,
    cursor: Cursor,
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// El paso abierto (el último de `undo`), si las ediciones siguientes pueden sumarse a él.
    open: Option<Kind>,
}

/// Parte el texto en líneas. Devuelve también si los finales son CRLF y si hay salto final.
/// Con finales mezclados manda la mayoría: con CRLF se quita el `\r` de las que lo traen y al
/// guardar todas salen con CRLF; con LF el `\r` suelto se queda como parte del texto de su
/// línea, así que se guarda tal cual.
fn split(text: &str) -> (Vec<String>, bool, bool) {
    let mut parts: Vec<&str> = text.split('\n').collect();
    let final_newline = text.ends_with('\n');
    if final_newline {
        parts.pop();
    }
    // Solo las partes seguidas de '\n' tienen final de línea.
    let ended = if final_newline {
        parts.len()
    } else {
        parts.len() - 1
    };
    let with_cr = parts[..ended].iter().filter(|p| p.ends_with('\r')).count();
    let crlf = with_cr * 2 > ended;
    let lines = parts
        .iter()
        .enumerate()
        .map(|(i, p)| match p.strip_suffix('\r') {
            Some(s) if crlf && i < ended => s.to_string(),
            _ => p.to_string(),
        })
        .collect::<Vec<_>>();
    let lines = if lines.is_empty() {
        vec![String::new()]
    } else {
        lines
    };
    (lines, crlf, final_newline)
}

/// Índice en bytes del `char` número `col` de `s` (o su longitud si se pasa).
fn byte_at(s: &str, col: usize) -> usize {
    s.char_indices().nth(col).map_or(s.len(), |(i, _)| i)
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

impl Buffer {
    /// Lee el archivo y anota su huella. No abre enlaces simbólicos, lo que no sea un archivo
    /// normal ni lo que no sea UTF-8 válido: el panel no ofrece editarlos.
    pub fn open(path: &Path) -> std::io::Result<Buffer> {
        let meta = std::fs::symlink_metadata(path)?;
        if !meta.file_type().is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "no es un archivo normal",
            ));
        }
        let mut file = std::fs::File::open(path)?;
        // La huella se toma antes de leer: si alguien escribe entre medias, al guardar no
        // coincidirá y se preguntará, que es lo seguro.
        let meta = file.metadata()?;
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut file, &mut bytes)?;
        let text = String::from_utf8(bytes)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let (lines, crlf, final_newline) = split(&text);
        Ok(Buffer {
            path: path.to_path_buf(),
            origin: (1..=lines.len() as u32).map(Some).collect(),
            disk: lines.clone(),
            lines,
            crlf,
            final_newline,
            mode: meta.permissions().mode() & 0o7777,
            stamp: Stamp::of(&meta),
            cursor: Cursor { line: 0, col: 0 },
            undo: Vec::new(),
            redo: Vec::new(),
            open: None,
        })
    }

    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    fn clamp(&self, c: Cursor) -> Cursor {
        let line = c.line.min(self.lines.len() - 1);
        Cursor {
            line,
            col: c.col.min(chars(&self.lines[line])),
        }
    }

    /// Lleva el cursor a `c`, recortado a las líneas y a la longitud de la línea. Cierra el
    /// paso de deshacer en curso.
    pub fn set_cursor(&mut self, c: Cursor) {
        self.cursor = self.clamp(c);
        self.open = None;
    }

    /// Escribe `text` en el cursor; cada '\n' parte la línea. Un solo carácter se suma al
    /// paso de escritura en curso; varios (un pegado) o un salto de línea son un paso aparte.
    pub fn insert(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let c = self.clamp(self.cursor);
        let line = &self.lines[c.line];
        let at = byte_at(line, c.col);
        let (head, tail) = line.split_at(at);
        let pieces: Vec<&str> = text.split('\n').collect();
        let last = pieces.len() - 1;
        let mut new: Vec<String> = pieces.iter().map(|p| p.to_string()).collect();
        new[0].insert_str(0, head);
        let col = chars(&new[last]);
        new[last].push_str(tail);
        let origin = self.origin[c.line];
        let mut origins = vec![None; new.len()];
        // Partida en la columna 0: el texto de la línea del disco baja con la última pieza.
        if last > 0 && c.col == 0 {
            origins[last] = origin;
        } else {
            origins[0] = origin;
        }
        let kind = if last == 0 && text.chars().count() == 1 {
            Kind::Type
        } else {
            Kind::Other
        };
        let after = Cursor {
            line: c.line + last,
            col,
        };
        self.edit(kind, c.line, 1, new, origins, c, after);
    }

    /// Borra el carácter antes del cursor; al principio de una línea la une con la anterior.
    pub fn backspace(&mut self) {
        let c = self.clamp(self.cursor);
        if c.col > 0 {
            let mut text = self.lines[c.line].clone();
            let at = byte_at(&text, c.col - 1);
            text.remove(at);
            let after = Cursor {
                line: c.line,
                col: c.col - 1,
            };
            let origin = vec![self.origin[c.line]];
            self.edit(Kind::Erase, c.line, 1, vec![text], origin, c, after);
        } else if c.line > 0 {
            self.join(c.line - 1, c);
        }
    }

    /// Borra el carácter tras el cursor; al final de una línea le une la siguiente.
    pub fn delete(&mut self) {
        let c = self.clamp(self.cursor);
        let text = &self.lines[c.line];
        if c.col < chars(text) {
            let mut text = text.clone();
            let at = byte_at(&text, c.col);
            text.remove(at);
            let origin = vec![self.origin[c.line]];
            self.edit(Kind::Erase, c.line, 1, vec![text], origin, c, c);
        } else if c.line + 1 < self.lines.len() {
            self.join(c.line, c);
        }
    }

    /// Une la línea `top + 1` al final de `top`; la unida pierde su origen.
    fn join(&mut self, top: usize, c: Cursor) {
        let col = chars(&self.lines[top]);
        let text = format!("{}{}", self.lines[top], self.lines[top + 1]);
        let origin = vec![self.origin[top]];
        let after = Cursor { line: top, col };
        self.edit(Kind::Erase, top, 2, vec![text], origin, c, after);
    }

    /// Cambia `n` líneas desde `at` por `new` y lo apunta para deshacer: si el paso abierto
    /// es del mismo tipo, se suma a él (su tramo crece hasta cubrir los dos).
    #[expect(clippy::too_many_arguments, reason = "cada dato del cambio va aparte")]
    fn edit(
        &mut self,
        kind: Kind,
        at: usize,
        n: usize,
        new: Vec<String>,
        origins: Vec<Option<u32>>,
        before: Cursor,
        after: Cursor,
    ) {
        self.redo.clear();
        let m = new.len();
        match self.undo.last_mut() {
            Some(step) if kind != Kind::Other && self.open == Some(kind) => {
                // Lo que queda fuera del tramo del paso aún no se ha tocado en este paso, así
                // que lo que hay ahora es lo que había antes.
                let (s, e) = (step.start, step.start + step.len);
                let (ns, ne) = (s.min(at), e.max(at + n));
                let mut old = self.lines[ns..s].to_vec();
                let mut old_origin = self.origin[ns..s].to_vec();
                old.append(&mut step.old);
                old_origin.append(&mut step.old_origin);
                old.extend_from_slice(&self.lines[e..ne]);
                old_origin.extend_from_slice(&self.origin[e..ne]);
                step.old = old;
                step.old_origin = old_origin;
                step.start = ns;
                step.len = ne - ns - n + m;
                step.after = after;
            }
            _ => self.undo.push(Step {
                start: at,
                len: m,
                old: self.lines[at..at + n].to_vec(),
                old_origin: self.origin[at..at + n].to_vec(),
                before,
                after,
            }),
        }
        self.lines.splice(at..at + n, new);
        self.origin.splice(at..at + n, origins);
        self.cursor = after;
        self.open = (kind != Kind::Other).then_some(kind);
    }

    /// Aplica `step` y devuelve el paso contrario.
    fn swap(&mut self, step: Step) -> Step {
        let range = step.start..step.start + step.len;
        let len = step.old.len();
        let old = self.lines.splice(range.clone(), step.old).collect();
        let old_origin = self.origin.splice(range, step.old_origin).collect();
        Step {
            start: step.start,
            len,
            old,
            old_origin,
            before: step.before,
            after: step.after,
        }
    }

    pub fn left(&mut self) {
        let c = self.clamp(self.cursor);
        let c = if c.col > 0 {
            Cursor {
                col: c.col - 1,
                ..c
            }
        } else if c.line > 0 {
            Cursor {
                line: c.line - 1,
                col: chars(&self.lines[c.line - 1]),
            }
        } else {
            c
        };
        self.set_cursor(c);
    }

    pub fn right(&mut self) {
        let c = self.clamp(self.cursor);
        let c = if c.col < chars(&self.lines[c.line]) {
            Cursor {
                col: c.col + 1,
                ..c
            }
        } else if c.line + 1 < self.lines.len() {
            Cursor {
                line: c.line + 1,
                col: 0,
            }
        } else {
            c
        };
        self.set_cursor(c);
    }

    pub fn home(&mut self) {
        self.set_cursor(Cursor {
            col: 0,
            ..self.cursor
        });
    }

    pub fn end(&mut self) {
        self.set_cursor(Cursor {
            col: usize::MAX,
            ..self.cursor
        });
    }

    /// Deshace el último paso; el cursor vuelve a donde estaba antes de él.
    pub fn undo(&mut self) -> bool {
        self.open = None;
        let Some(step) = self.undo.pop() else {
            return false;
        };
        let back = self.swap(step);
        self.cursor = self.clamp(back.before);
        self.redo.push(back);
        true
    }

    /// Rehace el último paso deshecho; el cursor queda donde quedó al hacerlo.
    pub fn redo(&mut self) -> bool {
        self.open = None;
        let Some(step) = self.redo.pop() else {
            return false;
        };
        let back = self.swap(step);
        self.cursor = self.clamp(back.after);
        self.undo.push(back);
        true
    }

    /// Si el texto es distinto del que hay en el disco (el leído o el último guardado).
    pub fn dirty(&self) -> bool {
        self.lines != self.disk
    }

    /// Si la línea `line` del `Buffer` es nueva o su texto ya no es el de su línea del disco.
    pub fn touched(&self, line: usize) -> bool {
        match self.origin.get(line) {
            Some(Some(n)) => self.disk.get(*n as usize - 1) != self.lines.get(line),
            Some(None) => true,
            None => false,
        }
    }

    /// Línea del `Buffer` que corresponde a la línea `n` (desde 1) del archivo en el disco, o
    /// `None` si se unió a otra o se borró.
    #[expect(
        clippy::wrong_self_convention,
        reason = "«desde el disco» habla de la línea, no de construir un Buffer"
    )]
    pub fn from_disk(&self, n: u32) -> Option<usize> {
        // Los orígenes que quedan van siempre en orden creciente: se busca por bisección.
        let mut lo = 0;
        let mut hi = self.origin.len();
        while lo < hi {
            let mid = (lo + hi) / 2;
            // Las nuevas (`None`) no ordenan: se mira el origen más cercano por arriba.
            let found = self.origin[mid..hi].iter().position(Option::is_some);
            let Some(off) = found else {
                hi = mid;
                continue;
            };
            let k = mid + off;
            let o = self.origin[k].unwrap_or(0);
            if o == n {
                return Some(k);
            } else if o < n {
                lo = k + 1;
            } else {
                hi = mid;
            }
        }
        None
    }

    /// Línea del disco (desde 1) de la que viene la línea `line` del `Buffer`, o `None` si
    /// es nueva (escrita o salida de partir otra).
    pub fn to_disk(&self, line: usize) -> Option<u32> {
        self.origin.get(line).copied().flatten()
    }

    /// Escribe el `Buffer` en su archivo: a un temporal `.<nombre>.colibri-<pid>` en la misma
    /// carpeta, con los permisos del original, y lo renombra encima; conserva LF o CRLF y si
    /// había salto final. Si la huella del disco no es la anotada (otro lo escribió o lo
    /// borró) y no se fuerza, no escribe nada y devuelve `Changed`.
    ///
    /// Tras guardar, lo guardado pasa a ser el original: `dirty` es falso, ninguna línea sale
    /// tocada, el mapa con el disco empieza de nuevo y el historial de deshacer se vacía (sus
    /// pasos hablan de las líneas del disco anterior, que el diff ya no enseña).
    pub fn save(&mut self, force: bool) -> Result<(), SaveError> {
        let now = std::fs::symlink_metadata(&self.path);
        let mode = match &now {
            Ok(meta) => {
                if !force && Stamp::of(meta) != self.stamp {
                    return Err(SaveError::Changed);
                }
                meta.permissions().mode() & 0o7777
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !force {
                    return Err(SaveError::Changed);
                }
                self.mode
            }
            Err(e) => return Err(SaveError::Io(e.to_string())),
        };
        let eol = if self.crlf { "\r\n" } else { "\n" };
        let mut text = self.lines.join(eol);
        if self.final_newline {
            text.push_str(eol);
        }
        let dir = self.path.parent().unwrap_or(Path::new("."));
        let name = self
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let tmp = dir.join(format!(".{name}.colibri-{}", std::process::id()));
        let written = (|| -> std::io::Result<std::fs::Metadata> {
            let mut file = std::fs::File::create(&tmp)?;
            // Tras crear, para que la máscara del proceso (umask) no recorte los permisos.
            file.set_permissions(std::fs::Permissions::from_mode(mode))?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&tmp, &self.path)?;
            // Que el cambio de nombre también llegue al disco; si la carpeta no se deja, da igual.
            if let Ok(d) = std::fs::File::open(dir) {
                let _ = d.sync_all();
            }
            std::fs::symlink_metadata(&self.path)
        })();
        let meta = match written {
            Ok(meta) => meta,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(SaveError::Io(e.to_string()));
            }
        };
        self.stamp = Stamp::of(&meta);
        self.mode = mode;
        self.disk = self.lines.clone();
        self.origin = (1..=self.lines.len() as u32).map(Some).collect();
        self.undo.clear();
        self.redo.clear();
        self.open = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::PathBuf;

    /// Carpeta temporal propia de cada prueba; se borra al acabar.
    struct Tmp(PathBuf);

    impl Tmp {
        fn new(name: &str) -> Tmp {
            let dir =
                std::env::temp_dir().join(format!("colibri-edit-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Tmp(dir)
        }

        fn file(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn at(line: usize, col: usize) -> Cursor {
        Cursor { line, col }
    }

    fn type_chars(b: &mut Buffer, text: &str) {
        for c in text.chars() {
            b.insert(&c.to_string());
        }
    }

    #[test]
    fn insertar_partir_unir() {
        let tmp = Tmp::new("partir");
        let path = tmp.file("a.txt", "uno\nxyz\ntres\n");
        let mut b = Buffer::open(&path).unwrap();
        b.set_cursor(at(1, 1));
        b.insert("ab\ncd");
        assert_eq!(b.lines(), ["uno", "xab", "cdyz", "tres"]);
        assert_eq!(b.cursor(), at(2, 2));
        // Retroceso al principio de una línea la une con la anterior.
        b.set_cursor(at(2, 0));
        b.backspace();
        assert_eq!(b.lines(), ["uno", "xabcdyz", "tres"]);
        assert_eq!(b.cursor(), at(1, 3));
        // Supr al final de una línea la une con la siguiente.
        b.end();
        assert_eq!(b.cursor(), at(1, 7));
        b.delete();
        assert_eq!(b.lines(), ["uno", "xabcdyztres"]);
        assert_eq!(b.cursor(), at(1, 7));
        // En los bordes del archivo no hace nada.
        b.set_cursor(at(0, 0));
        b.backspace();
        b.set_cursor(at(1, 99));
        assert_eq!(b.cursor(), at(1, 11));
        b.delete();
        assert_eq!(b.lines(), ["uno", "xabcdyztres"]);
        b.home();
        assert_eq!(b.cursor(), at(1, 0));
        b.left();
        assert_eq!(b.cursor(), at(0, 3));
        b.right();
        assert_eq!(b.cursor(), at(1, 0));
        // El cursor se recorta también a la última línea.
        b.set_cursor(at(50, 0));
        assert_eq!(b.cursor(), at(1, 0));
    }

    #[test]
    fn deshacer_por_pasos() {
        let tmp = Tmp::new("deshacer");
        let path = tmp.file("a.txt", "uno\ndos\n");
        let mut b = Buffer::open(&path).unwrap();
        assert!(!b.dirty());
        b.set_cursor(at(0, 3));
        type_chars(&mut b, "hola");
        b.insert("\n");
        assert_eq!(b.lines(), ["unohola", "", "dos"]);
        assert!(b.dirty());
        assert!(b.touched(0) && b.touched(1) && !b.touched(2));
        // Deshacer quita primero el salto de línea y luego «hola» entero.
        assert!(b.undo());
        assert_eq!(b.lines(), ["unohola", "dos"]);
        assert_eq!(b.cursor(), at(0, 7));
        assert!(b.undo());
        assert_eq!(b.lines(), ["uno", "dos"]);
        assert_eq!(b.cursor(), at(0, 3));
        assert!(!b.dirty());
        assert!(!b.touched(0));
        assert!(!b.undo());
        // Rehacer vuelve a lo escrito, paso a paso.
        assert!(b.redo());
        assert_eq!(b.lines(), ["unohola", "dos"]);
        assert!(b.redo());
        assert_eq!(b.lines(), ["unohola", "", "dos"]);
        assert_eq!(b.cursor(), at(1, 0));
        assert!(!b.redo());
        // Borrar seguido también es un paso; mover el cursor lo cierra.
        b.set_cursor(at(0, 7));
        b.backspace();
        b.backspace();
        b.left();
        b.backspace();
        assert_eq!(b.lines(), ["unoo", "", "dos"]);
        assert!(b.undo());
        assert_eq!(b.lines(), ["unoho", "", "dos"]);
        assert!(b.undo());
        assert_eq!(b.lines(), ["unohola", "", "dos"]);
        // Una edición nueva vacía lo que había para rehacer.
        b.insert("x");
        assert!(!b.redo());
        // Un pegado de varias letras es su propio paso.
        b.set_cursor(at(2, 0));
        type_chars(&mut b, "ab");
        b.insert("XYZ");
        assert_eq!(b.lines()[2], "abXYZdos");
        assert!(b.undo());
        assert_eq!(b.lines()[2], "abdos");
    }

    #[test]
    fn mapa_disco_buffer() {
        let tmp = Tmp::new("mapa");
        let path = tmp.file("a.txt", "l1\nl2\nl3\nl4\nl5\nl6\nl7\n");
        let mut b = Buffer::open(&path).unwrap();
        assert_eq!(b.from_disk(1), Some(0));
        assert_eq!(b.to_disk(6), Some(7));
        assert_eq!(b.from_disk(0), None);
        assert_eq!(b.from_disk(8), None);
        // Partir la línea 3 del disco (índice 2) en dos: la segunda mitad es nueva.
        b.set_cursor(at(2, 1));
        b.insert("\n");
        assert_eq!(b.lines(), ["l1", "l2", "l", "3", "l4", "l5", "l6", "l7"]);
        assert_eq!(b.to_disk(2), Some(3));
        assert_eq!(b.to_disk(3), None);
        assert_eq!(b.from_disk(3), Some(2));
        assert_eq!(b.from_disk(4), Some(4));
        assert_eq!(b.to_disk(4), Some(4));
        assert!(b.touched(2) && b.touched(3) && !b.touched(4));
        // Unir la línea 6 del disco (índice 6) con la anterior: la 6 ya no está.
        b.set_cursor(at(6, 0));
        b.backspace();
        assert_eq!(b.lines(), ["l1", "l2", "l", "3", "l4", "l5l6", "l7"]);
        assert_eq!(b.from_disk(6), None);
        assert_eq!(b.from_disk(5), Some(5));
        assert_eq!(b.from_disk(7), Some(6));
        assert_eq!(b.to_disk(6), Some(7));
        // Intro al principio de una línea deja la del disco abajo y la vacía, nueva, arriba.
        b.set_cursor(at(6, 0));
        b.insert("\n");
        assert_eq!(b.to_disk(6), None);
        assert_eq!(b.from_disk(7), Some(7));
        assert!(!b.touched(7));
        // Deshacer todo vuelve al mapa del principio.
        while b.undo() {}
        assert!(!b.dirty());
        for n in 1..=7 {
            assert_eq!(b.from_disk(n), Some(n as usize - 1));
        }
    }

    #[test]
    fn lectura_lf_crlf_y_salto_final() {
        let tmp = Tmp::new("lectura");
        let lf = tmp.file("lf.txt", "a\nb\n");
        let b = Buffer::open(&lf).unwrap();
        assert_eq!(b.lines(), ["a", "b"]);
        let crlf = tmp.file("crlf.txt", "a\r\nb\r\n");
        let b = Buffer::open(&crlf).unwrap();
        assert_eq!(b.lines(), ["a", "b"]);
        let empty = tmp.file("vacio.txt", "");
        let b = Buffer::open(&empty).unwrap();
        assert_eq!(b.lines(), [""]);
        // Guardar sin tocar nada deja cada archivo byte a byte como estaba.
        for (name, text) in [
            ("1", "a\nb\n"),
            ("2", "a\nb"),
            ("3", "a\r\nb\r\n"),
            ("4", "a\r\nb"),
            ("5", ""),
            ("6", "\n"),
            ("7", "a\n\n"),
        ] {
            let path = tmp.file(name, text);
            let mut b = Buffer::open(&path).unwrap();
            assert!(b.save(false).is_ok());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "{text:?}");
        }
        // Con finales mezclados manda la mayoría: aquí CRLF, y la línea LF pasa a CRLF al editar.
        let mixed = tmp.file("mezcla.txt", "a\r\nb\nc\r\n");
        let mut b = Buffer::open(&mixed).unwrap();
        assert_eq!(b.lines(), ["a", "b", "c"]);
        b.set_cursor(at(0, 1));
        b.insert("!");
        assert!(b.save(false).is_ok());
        assert_eq!(std::fs::read_to_string(&mixed).unwrap(), "a!\r\nb\r\nc\r\n");
    }

    #[test]
    fn guardar_conserva_crlf_y_sin_salto_final() {
        let tmp = Tmp::new("crlf");
        let path = tmp.file("a.txt", "a\r\nb\r\nc");
        let mut b = Buffer::open(&path).unwrap();
        b.set_cursor(at(1, 1));
        b.backspace();
        b.insert("B");
        assert!(b.save(false).is_ok());
        assert_eq!(std::fs::read(&path).unwrap(), b"a\r\nB\r\nc");
        // Tras guardar, lo guardado es el nuevo original.
        assert!(!b.dirty());
        assert!(!b.touched(1));
        assert!(!b.undo());
        assert_eq!(b.from_disk(2), Some(1));
        // Y se puede seguir editando y guardando sin que salte «cambió fuera».
        b.end();
        b.insert("\nd");
        assert!(b.save(false).is_ok());
        assert_eq!(std::fs::read(&path).unwrap(), b"a\r\nB\r\nd\r\nc");
    }

    #[test]
    fn guardar_conserva_permisos() {
        let tmp = Tmp::new("permisos");
        let path = tmp.file("run.sh", "#!/bin/sh\necho hola\n");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut b = Buffer::open(&path).unwrap();
        b.set_cursor(at(1, 10));
        b.insert("!");
        assert!(b.save(false).is_ok());
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o755);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "#!/bin/sh\necho hola!\n"
        );
    }

    #[test]
    fn guardar_es_atomico() {
        let tmp = Tmp::new("atomico");
        let path = tmp.file("a.txt", "uno\n");
        let before = std::fs::metadata(&path).unwrap().ino();
        let mut b = Buffer::open(&path).unwrap();
        b.insert("x");
        assert!(b.save(false).is_ok());
        let after = std::fs::metadata(&path).unwrap().ino();
        assert_ne!(before, after, "se escribe aparte y se renombra encima");
        let names: Vec<_> = std::fs::read_dir(&tmp.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, ["a.txt"]);
        // Si no se puede escribir en la carpeta, error y no queda nada a medias.
        std::fs::set_permissions(&tmp.0, std::fs::Permissions::from_mode(0o555)).unwrap();
        b.insert("y");
        let result = b.save(false);
        std::fs::set_permissions(&tmp.0, std::fs::Permissions::from_mode(0o755)).unwrap();
        let Err(SaveError::Io(msg)) = result else {
            panic!("debía fallar al escribir");
        };
        assert!(!msg.is_empty());
        assert!(b.dirty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "xuno\n");
    }

    #[test]
    fn cambio_fuera_no_se_pisa() {
        let tmp = Tmp::new("fuera");
        let path = tmp.file("a.txt", "uno\ndos\n");
        let mut b = Buffer::open(&path).unwrap();
        b.insert("mío ");
        std::fs::write(&path, "del agente\n").unwrap();
        assert!(matches!(b.save(false), Err(SaveError::Changed)));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "del agente\n");
        assert!(b.dirty());
        assert!(b.save(true).is_ok());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mío uno\ndos\n");
        // Borrado fuera también cuenta como cambio; forzado lo vuelve a crear.
        b.insert("x");
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(b.save(false), Err(SaveError::Changed)));
        assert!(!path.exists());
        assert!(b.save(true).is_ok());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mío xuno\ndos\n");
    }

    #[test]
    fn no_abre_enlaces_ni_binarios() {
        let tmp = Tmp::new("rechazo");
        let path = tmp.file("a.txt", "uno\n");
        let link = tmp.0.join("enlace.txt");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(Buffer::open(&link).is_err());
        assert!(Buffer::open(&tmp.0).is_err());
        let bad = tmp.0.join("bin");
        std::fs::write(&bad, [0x66, 0xff, 0x0a]).unwrap();
        assert!(Buffer::open(&bad).is_err());
        assert!(Buffer::open(&tmp.0.join("no-existe")).is_err());
    }

    #[test]
    fn acentos_y_emoji() {
        let tmp = Tmp::new("utf8");
        let path = tmp.file("a.txt", "añ😀b\nü\n");
        let mut b = Buffer::open(&path).unwrap();
        b.end();
        assert_eq!(b.cursor(), at(0, 4));
        b.left();
        b.left();
        assert_eq!(b.cursor(), at(0, 2));
        b.insert("é");
        assert_eq!(b.lines()[0], "añé😀b");
        b.delete();
        assert_eq!(b.lines()[0], "añéb");
        b.backspace();
        b.backspace();
        assert_eq!(b.lines()[0], "ab");
        assert_eq!(b.cursor(), at(0, 1));
        b.insert("😀\nñ");
        assert_eq!(b.lines(), ["a😀", "ñb", "ü"]);
        assert_eq!(b.cursor(), at(1, 1));
        b.right();
        b.right();
        assert_eq!(b.cursor(), at(2, 0));
        b.right();
        b.right();
        assert_eq!(b.cursor(), at(2, 1));
        b.set_cursor(at(2, 1));
        b.backspace();
        assert_eq!(b.lines()[2], "");
        assert!(b.save(false).is_ok());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a😀\nñb\n\n");
    }
}
