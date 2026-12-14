//! Historial de comandos para la lista que abre ↑ en el prompt. Junta tres fuentes: el
//! registro que escribe la integración de zsh (`assets/shell/zshenv.zsh`: hora, carpeta y
//! comando de cada orden que se ejecuta), el archivo del propio shell (zsh, bash o fish, solo
//! en local) y, en las pestañas sin la integración, lo tecleado en Colibrí. Lo usado en la
//! carpeta del prompt va primero; el resto, por la hora real de uso.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// Basta con el final de cada archivo: ahí están los comandos recientes.
const TAIL_BYTES: u64 = 1_048_576;
const MAX_ENTRIES: usize = 3000;
/// Al arrancar, el registro se recorta si pasa de este tamaño…
const TRIM_AT: u64 = 2_097_152;
/// …y se queda con este final.
const TRIM_KEEP: u64 = 1_048_576;
/// Separa los campos de un registro (hora, carpeta, comando y, más adelante, los que se
/// añadan); cada registro acaba en NUL. Así caben comandos de varias líneas.
const FIELD: u8 = 0x1f;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Zsh,
    Bash,
    Fish,
}

/// Un uso de un comando: cuándo (segundos Unix) y en qué carpeta, si se sabe.
#[derive(Clone, PartialEq, Debug)]
pub struct Use {
    pub cmd: String,
    pub at: Option<u64>,
    pub dir: Option<PathBuf>,
}

/// Una fila de la lista de ↑. `here`: se usó en la carpeta actual (esas van primero).
/// `at` y `dir`: su último uso aquí si `here`; si no, su último uso en cualquier sitio.
#[derive(Clone, PartialEq, Debug)]
pub struct Entry {
    pub cmd: String,
    pub at: Option<u64>,
    pub dir: Option<PathBuf>,
    pub here: bool,
}

/// Dónde apunta la integración de zsh cada comando: `COLIBRI_CMDLOG` si viene puesta (las
/// pruebas la usan con un temporal); con un guion de depuración y sin ella, en ninguna parte,
/// para no tocar el historial real; si no, `~/.config/colibri/history`.
pub fn log_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("COLIBRI_CMDLOG").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    if std::env::var_os("COLIBRI_SCRIPT").is_some() {
        return None;
    }
    Some(dirs::home_dir()?.join(".config/colibri/history"))
}

/// Crea el registro (y su carpeta) si no existe, solo legible por el usuario, como el
/// historial de zsh. Tiene que existir antes de que zsh escriba: con `noclobber`, `>>` no
/// crea archivos.
pub fn ensure_log(path: &Path) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path);
}

/// Si el registro pasa de `TRIM_AT`, lo deja en su último `TRIM_KEEP`, cortado entre dos
/// registros. Se escribe aparte y se renombra encima: nunca queda a medias. Se llama al
/// arrancar; lo que una pestaña apunte justo mientras tanto puede perderse.
pub fn trim_log(path: &Path) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() <= TRIM_AT {
        return;
    }
    let Some(bytes) = tail(path, TRIM_KEEP, 0) else {
        return;
    };
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(&bytes));
    if written.is_ok() {
        let _ = std::fs::rename(&tmp, path);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Las filas de la lista: primero lo usado en `here` (lo más reciente primero) y luego el
/// resto, por hora real. `log` es el registro de la integración; `typed`, lo tecleado en las
/// pestañas que no la tienen. `resolve`: `here` no sale de la marca del prompt (es la ruta
/// física del sondeo), así que se compara también con las rutas resueltas.
pub fn load(
    shell: &str,
    log: Option<&Path>,
    typed: &[Use],
    here: &Path,
    resolve: bool,
) -> Vec<Entry> {
    let mut uses: Vec<Use> = Vec::new();
    if let Some((path, kind)) = source(shell)
        && let Some(bytes) = tail(&path, TAIL_BYTES, b'\n')
    {
        uses = parse(&bytes, kind);
    }
    if let Some(bytes) = log.and_then(|p| tail(p, TAIL_BYTES, 0)) {
        uses.extend(parse_log(&bytes));
    }
    uses.extend(typed.iter().cloned());
    rank(uses, here, resolve)
}

/// Orden de un uso: lo que trae hora va antes que lo que no; después, la hora; a igualdad,
/// el que va más tarde en la entrada (cada archivo va del más antiguo al más reciente).
type Key = (bool, u64, usize);

/// Agrupa los usos por comando (cada uno sale una vez) y los ordena: primero los que se
/// usaron en `here`, por su último uso aquí; luego el resto, por su último uso. Con
/// `resolve`, una carpeta también cuenta como `here` si resuelta es la misma.
fn rank(uses: Vec<Use>, here: &Path, resolve: bool) -> Vec<Entry> {
    struct Best {
        cmd: String,
        any: (Key, Option<u64>),
        dir: Option<(Key, PathBuf)>,
        here: Option<(Key, Option<u64>, PathBuf)>,
    }
    // El registro apunta la ruta lógica (`$PWD`), igual que la marca del prompt; sin marca,
    // `here` es la física del sondeo y se compara resuelta, una vez por carpeta distinta.
    // Con marca no se resuelve nada: cuesta una llamada al sistema por carpeta y una de red
    // colgada bloquearía la interfaz.
    let canon_here = if resolve {
        std::fs::canonicalize(here).ok()
    } else {
        None
    };
    let mut same: HashMap<PathBuf, bool> = HashMap::new();
    let mut is_here = |dir: &Path| -> bool {
        if dir == here {
            return true;
        }
        let Some(canon) = &canon_here else {
            return false;
        };
        *same
            .entry(dir.to_path_buf())
            .or_insert_with(|| std::fs::canonicalize(dir).ok().as_ref() == Some(canon))
    };
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut bests: Vec<Best> = Vec::new();
    for (i, u) in uses.into_iter().enumerate() {
        let key: Key = (u.at.is_some(), u.at.unwrap_or(0), i);
        let inside = u.dir.as_deref().is_some_and(&mut is_here);
        let b = match index.get(&u.cmd) {
            Some(&j) => &mut bests[j],
            None => {
                index.insert(u.cmd.clone(), bests.len());
                bests.push(Best {
                    cmd: u.cmd.clone(),
                    any: (key, u.at),
                    dir: None,
                    here: None,
                });
                bests.last_mut().expect("recién añadido")
            }
        };
        if key > b.any.0 {
            b.any = (key, u.at);
        }
        if let Some(dir) = u.dir {
            if inside && b.here.as_ref().is_none_or(|(k, _, _)| key > *k) {
                b.here = Some((key, u.at, dir.clone()));
            }
            if b.dir.as_ref().is_none_or(|(k, _)| key > *k) {
                b.dir = Some((key, dir));
            }
        }
    }
    let mut near: Vec<(Key, Entry)> = Vec::new();
    let mut rest: Vec<(Key, Entry)> = Vec::new();
    for b in bests {
        match b.here {
            Some((key, at, dir)) => near.push((
                key,
                Entry {
                    cmd: b.cmd,
                    at,
                    dir: Some(dir),
                    here: true,
                },
            )),
            None => rest.push((
                b.any.0,
                Entry {
                    cmd: b.cmd,
                    at: b.any.1,
                    dir: b.dir.map(|(_, d)| d),
                    here: false,
                },
            )),
        }
    }
    near.sort_by_key(|e| std::cmp::Reverse(e.0));
    rest.sort_by_key(|e| std::cmp::Reverse(e.0));
    near.into_iter()
        .chain(rest)
        .map(|(_, e)| e)
        .take(MAX_ENTRIES)
        .collect()
}

/// Los registros de la integración, en el orden del archivo. Un registro que no se entiende
/// (hora que no es un número, sin carpeta o sin comando) se salta; lo que va tras el último
/// NUL es uno a medias (se está escribiendo, o se cortó) y también. Los campos de más se
/// ignoran: quedan para lo que se añada.
fn parse_log(bytes: &[u8]) -> Vec<Use> {
    let mut records: Vec<&[u8]> = bytes.split(|b| *b == 0).collect();
    records.pop();
    records
        .into_iter()
        .filter_map(|rec| {
            let mut fields = rec.split(|b| *b == FIELD);
            let at: u64 = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
            let dir = fields.next().filter(|d| d.first() == Some(&b'/'))?;
            let cmd = String::from_utf8_lossy(fields.next()?);
            let cmd = cmd.trim_end_matches('\n');
            (!cmd.trim().is_empty()).then(|| Use {
                cmd: cmd.to_string(),
                at: Some(at),
                dir: Some(PathBuf::from(OsString::from_vec(dir.to_vec()))),
            })
        })
        .collect()
}

fn source(shell: &str) -> Option<(PathBuf, Kind)> {
    let name = shell.rsplit('/').next().unwrap_or(shell);
    let kind = match name {
        "bash" | "sh" => Kind::Bash,
        "fish" => Kind::Fish,
        _ => Kind::Zsh,
    };
    if let Some(p) = std::env::var_os("HISTFILE").filter(|p| !p.is_empty()) {
        return Some((PathBuf::from(p), kind));
    }
    let home = dirs::home_dir()?;
    Some(match kind {
        Kind::Zsh => {
            let dir = std::env::var_os("ZDOTDIR")
                .map(PathBuf::from)
                .unwrap_or(home);
            (dir.join(".zsh_history"), kind)
        }
        Kind::Bash => (home.join(".bash_history"), kind),
        Kind::Fish => (home.join(".local/share/fish/fish_history"), kind),
    })
}

/// El final de un archivo, como mucho `max` bytes. Si hubo que cortar, se descarta hasta el
/// primer `sep` incluido: el corte cae a mitad de una línea (o de un registro).
fn tail(path: &Path, max: u64, sep: u8) -> Option<Vec<u8>> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let cut = len > max;
    if cut {
        file.seek(SeekFrom::Start(len - max)).ok()?;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    if cut {
        let first = bytes.iter().position(|b| *b == sep).map_or(0, |i| i + 1);
        bytes.drain(..first);
    }
    Some(bytes)
}

/// Comandos en el orden del archivo (el más antiguo primero).
fn parse(bytes: &[u8], kind: Kind) -> Vec<Use> {
    let text = match kind {
        Kind::Zsh => String::from_utf8_lossy(&unmetafy(bytes)).into_owned(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    };
    let mut out: Vec<Use> = Vec::new();
    match kind {
        Kind::Zsh => {
            let mut lines = text.lines();
            while let Some(line) = lines.next() {
                // Un comando de varias líneas se guarda con «\» al final de cada una.
                let mut cmd = line.to_string();
                while cmd.ends_with('\\') {
                    let Some(next) = lines.next() else { break };
                    cmd.pop();
                    cmd.push('\n');
                    cmd.push_str(next);
                }
                let (at, cmd) = split_zsh_stamp(&cmd);
                out.push(Use {
                    cmd: cmd.to_string(),
                    at,
                    dir: None,
                });
            }
        }
        Kind::Bash => {
            let stamp = |l: &str| {
                l.len() > 1 && l.starts_with('#') && l[1..].bytes().all(|b| b.is_ascii_digit())
            };
            // Con HISTTIMEFORMAT, cada comando va precedido de una línea «#1700000000».
            let mut at = None;
            for line in text.lines() {
                if stamp(line) {
                    at = line[1..].parse().ok();
                } else {
                    out.push(Use {
                        cmd: line.to_string(),
                        at: at.take(),
                        dir: None,
                    });
                }
            }
        }
        Kind::Fish => {
            for line in text.lines() {
                if let Some(cmd) = line.strip_prefix("- cmd: ") {
                    out.push(Use {
                        cmd: cmd.replace("\\n", "\n").replace("\\\\", "\\"),
                        at: None,
                        dir: None,
                    });
                } else if let (Some(when), Some(last)) =
                    (line.trim().strip_prefix("when: "), out.last_mut())
                {
                    last.at = when.trim().parse().ok();
                }
            }
        }
    }
    out.retain(|e| !e.cmd.trim().is_empty());
    out
}

/// Separa el prefijo «: 1700000000:0;» del formato extendido de zsh: la fecha y el comando.
fn split_zsh_stamp(line: &str) -> (Option<u64>, &str) {
    let Some(rest) = line.strip_prefix(": ") else {
        return (None, line);
    };
    match rest.split_once(';') {
        Some((stamp, cmd)) if stamp.bytes().all(|b| b.is_ascii_digit() || b == b':') => {
            (stamp.split(':').next().and_then(|n| n.parse().ok()), cmd)
        }
        _ => (None, line),
    }
}

/// zsh guarda ciertos bytes (los de tildes y ñ entre ellos) como 0x83 + (byte ^ 0x20).
fn unmetafy(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut it = bytes.iter();
    while let Some(&b) = it.next() {
        if b == 0x83 {
            if let Some(&next) = it.next() {
                out.push(next ^ 0x20);
            }
        } else {
            out.push(b);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmds(bytes: &[u8], kind: Kind) -> Vec<String> {
        parse(bytes, kind).into_iter().map(|e| e.cmd).collect()
    }

    #[test]
    fn zsh_extended_and_multiline() {
        let text = ": 1700000000:0;git status\nls -la\n: 1700000005:2;echo uno \\\n  dos\n";
        assert_eq!(
            cmds(text.as_bytes(), Kind::Zsh),
            vec!["git status", "ls -la", "echo uno \n  dos"]
        );
    }

    #[test]
    fn stamps() {
        let zsh = parse(b": 1700000000:0;git status\nls\n", Kind::Zsh);
        assert_eq!((zsh[0].at, zsh[1].at), (Some(1700000000), None));
        let bash = parse(b"#1700000001\nmake\nls\n", Kind::Bash);
        assert_eq!((bash[0].at, bash[1].at), (Some(1700000001), None));
        let fish = parse(b"- cmd: ls\n  when: 1700000002\n", Kind::Fish);
        assert_eq!(fish[0].at, Some(1700000002));
    }

    #[test]
    fn zsh_metafied_bytes() {
        // «ñ» es c3 b1; zsh escribe b1 como 83 91.
        let bytes = [b'e', b'c', b'h', b'o', b' ', 0xc3, 0x83, 0x91, b'\n'];
        assert_eq!(cmds(&bytes, Kind::Zsh), vec!["echo ñ"]);
    }

    #[test]
    fn bash_skips_timestamps() {
        assert_eq!(
            cmds(b"#1700000000\nmake test\n# nota\n", Kind::Bash),
            vec!["make test", "# nota"]
        );
    }

    #[test]
    fn fish_commands() {
        let text = "- cmd: cargo build\n  when: 1700000000\n- cmd: echo a\\nb\n";
        assert_eq!(
            cmds(text.as_bytes(), Kind::Fish),
            vec!["cargo build", "echo a\nb"]
        );
    }

    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    fn u(cmd: &str, at: Option<u64>, dir: Option<&str>) -> Use {
        Use {
            cmd: cmd.to_string(),
            at,
            dir: dir.map(PathBuf::from),
        }
    }

    fn order(e: &[Entry]) -> Vec<(&str, bool)> {
        e.iter().map(|e| (e.cmd.as_str(), e.here)).collect()
    }

    /// Archivo temporal propio de esta prueba (con el pid, para no chocar entre ejecuciones).
    fn temp_file(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("colibri-hist-{}-{name}", std::process::id()))
    }

    #[test]
    fn log_records() {
        let uses = parse_log(
            b"1700000000\x1f/tmp/a\x1fgit status\x001700000005\x1f/tmp/b\x1fecho uno\necho dos\x00",
        );
        assert_eq!(
            uses,
            vec![
                u("git status", Some(1700000000), Some("/tmp/a")),
                u("echo uno\necho dos", Some(1700000005), Some("/tmp/b")),
            ]
        );
    }

    #[test]
    fn log_skips_damaged_and_partial() {
        // Hora no numérica, registro sin comando, campos de más (se ignoran) y el último a
        // medias (sin su NUL final).
        let bytes = b"x\x1f/tmp\x1fls\x001700000001\x1f/tmp\x001700000002\x1f/tmp\x1fls -a\x1f0\x1f15\x001700000003\x1f/tmp\x1fmak";
        assert_eq!(
            parse_log(bytes),
            vec![u("ls -a", Some(1700000002), Some("/tmp"))]
        );
    }

    #[test]
    fn here_first_then_rest_by_time() {
        let uses = vec![
            u("gl", Some(300), None),
            u("npx run", Some(100), Some("/a")),
            u("zed .", Some(200), Some("/b")),
            u("cd pkg", Some(150), Some("/a")),
        ];
        assert_eq!(
            order(&rank(uses, Path::new("/a"), true)),
            vec![
                ("cd pkg", true),
                ("npx run", true),
                ("gl", false),
                ("zed .", false)
            ]
        );
    }

    #[test]
    fn repeated_command_once_with_latest_use() {
        let uses = vec![
            u("git pull", Some(100), Some("/a")),
            u("git pull", Some(500), Some("/b")),
        ];
        let here = rank(uses.clone(), Path::new("/a"), true);
        assert_eq!((here.len(), here[0].here, here[0].at), (1, true, Some(100)));
        let other = rank(uses, Path::new("/c"), true);
        assert_eq!(
            (
                other.len(),
                other[0].here,
                other[0].at,
                other[0].dir.as_deref()
            ),
            (1, false, Some(500), Some(Path::new("/b")))
        );
    }

    #[test]
    fn typed_goes_by_time_not_on_top() {
        // El fallo de partida: lo tecleado (al final de la entrada) iba siempre encima.
        let uses = vec![
            u("npx concurrently", Some(200), None),
            u("cd ..", Some(100), None),
        ];
        assert_eq!(
            order(&rank(uses, Path::new("/a"), true))[0].0,
            "npx concurrently"
        );
    }

    #[test]
    fn untimed_go_last_in_file_order() {
        let uses = vec![
            u("old1", None, None),
            u("old2", None, None),
            u("new", Some(100), Some("/x")),
        ];
        let ranked = rank(uses, Path::new("/y"), true);
        let got: Vec<_> = order(&ranked).into_iter().map(|(c, _)| c).collect();
        assert_eq!(got, vec!["new", "old2", "old1"]);
    }

    #[test]
    fn same_second_keeps_file_order() {
        let uses = vec![
            u("echo uno", Some(100), Some("/a")),
            u("echo dos", Some(100), Some("/a")),
        ];
        assert_eq!(
            order(&rank(uses, Path::new("/a"), true)),
            vec![("echo dos", true), ("echo uno", true)]
        );
    }

    #[test]
    fn symlinked_here_matches() {
        // En macOS `temp_dir()` está en /var/folders, que es un enlace a /private/var/folders.
        let real = temp_file("enlace");
        std::fs::create_dir_all(&real).unwrap();
        let canon = std::fs::canonicalize(&real).unwrap();
        assert_ne!(real, canon, "la prueba necesita una ruta con enlace");
        let got = rank(vec![u("ls", Some(1), real.to_str())], &canon, true);
        std::fs::remove_dir_all(&real).ok();
        assert!(got[0].here);
    }

    #[test]
    fn trim_keeps_whole_records_at_the_end() {
        let path = temp_file("recorte");
        let mut bytes = Vec::new();
        for i in 0..80_000 {
            bytes.extend_from_slice(format!("1700000000\x1f/tmp/a\x1fecho {i}\0").as_bytes());
        }
        assert!(bytes.len() as u64 > TRIM_AT);
        std::fs::write(&path, &bytes).unwrap();
        trim_log(&path);
        let after = std::fs::read(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        std::fs::remove_file(&path).ok();
        assert!(after.len() as u64 <= TRIM_KEEP);
        let uses = parse_log(&after);
        assert!(uses[0].cmd.starts_with("echo "));
        assert_eq!(uses.last().unwrap().cmd, "echo 79999");
        // Todo lo que queda son registros enteros.
        assert_eq!(uses.len(), after.iter().filter(|b| **b == 0).count());
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn trim_leaves_small_files_alone() {
        let path = temp_file("pequeno");
        let bytes = b"1700000000\x1f/tmp/a\x1fls\x00".to_vec();
        std::fs::write(&path, &bytes).unwrap();
        trim_log(&path);
        let after = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(after, bytes);
    }

    #[test]
    fn marked_here_compares_exactly() {
        // Con la marca del prompt, `here` es el mismo `$PWD` que apunta zsh: se compara tal
        // cual, sin resolver rutas (eso cuesta llamadas al sistema por carpeta, y una carpeta
        // de red colgada bloquearía la interfaz).
        let real = temp_file("exacta");
        std::fs::create_dir_all(&real).unwrap();
        let canon = std::fs::canonicalize(&real).unwrap();
        let got = rank(vec![u("ls", Some(1), real.to_str())], &canon, false);
        std::fs::remove_dir_all(&real).ok();
        assert!(!got[0].here);
    }

    /// Ejecuta `body` en un zsh interactivo con la integración cargada, con `HOME` en `dir`
    /// (no se lee ningún archivo del usuario) y el registro en `log`. Devuelve lo que salió
    /// por stderr.
    fn zsh_hook(dir: &Path, log: &Path, body: &str) -> String {
        let integration = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/shell/zshenv.zsh");
        let out = std::process::Command::new("/bin/zsh")
            .args(["-f", "-i", "-c"])
            .arg(format!("source {integration}\n{body}"))
            .current_dir(dir)
            .env("HOME", dir)
            .env("COLIBRI_CMDLOG", log)
            .env_remove("ZDOTDIR")
            .env_remove("COLIBRI_ZDOTDIR")
            .stdin(std::process::Stdio::null())
            .output()
            .expect("zsh");
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    #[test]
    fn zsh_hook_records_only_what_zsh_would_keep() {
        let dir = temp_file("gancho");
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("history");
        let err = zsh_hook(
            &dir,
            &log,
            "HISTORY_IGNORE='*TOKEN*'
_colibri_preexec 'echo uno'
_colibri_preexec ' echo secreto'
_colibri_preexec ''
_colibri_preexec 'export TOKEN=abc'
_colibri_preexec $'echo pegado\\necho dos'",
        );
        let uses = parse_log(&std::fs::read(&log).unwrap_or_default());
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(err, "");
        let cmds: Vec<&str> = uses.iter().map(|u| u.cmd.as_str()).collect();
        assert_eq!(cmds, vec!["echo uno", "echo pegado\necho dos"]);
    }

    #[test]
    fn zsh_hook_is_silent_when_the_log_cannot_be_opened() {
        let dir = temp_file("sin-carpeta");
        std::fs::create_dir_all(&dir).unwrap();
        let err = zsh_hook(
            &dir,
            &dir.join("no-existe").join("history"),
            "_colibri_preexec 'ls'",
        );
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(err, "");
    }

    #[test]
    fn zsh_hook_recreates_a_deleted_log_private_even_with_noclobber() {
        let dir = temp_file("borrado");
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("history");
        let err = zsh_hook(
            &dir,
            &log,
            &format!(
                "setopt noclobber\nrm -f {}\n_colibri_preexec 'echo uno'",
                log.display()
            ),
        );
        let uses = parse_log(&std::fs::read(&log).unwrap_or_default());
        let mode = std::fs::metadata(&log).map(|m| m.permissions().mode() & 0o777);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(err, "");
        assert_eq!(uses.len(), 1);
        assert_eq!(mode.ok(), Some(0o600));
    }

    #[test]
    fn ensure_log_creates_private_file() {
        let dir = temp_file("crear");
        let path = dir.join("sub").join("history");
        ensure_log(&path);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        std::fs::write(&path, b"algo").unwrap();
        ensure_log(&path);
        let after = std::fs::read(&path).unwrap();
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(after, b"algo");
    }
}
