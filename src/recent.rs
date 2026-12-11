//! Sesiones pasadas de Claude Code: lectura de los `.jsonl` y filtro.
//!
//! Parte pura: no toca el disco por su cuenta ni abre hilos. Quien escanea
//! (`~/.claude/projects/*/*.jsonl`) le pasa lectores y trozos de bytes.

use crate::switch::Switch;
use crate::{agents, claude, proc};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// Tope de lectura al buscar carpeta y primer mensaje al principio del archivo.
const HEAD_LIMIT: u64 = 1 << 20;
/// Cuánto del final del archivo se lee al buscar el título.
const TAIL_LEN: u64 = 64 * 1024;
/// Largo máximo del primer mensaje, en caracteres.
const FIRST_MAX: usize = 200;

/// Lo que se saca del principio de un `.jsonl`.
#[derive(Debug, PartialEq, Default)]
pub struct Head {
    pub cwd: Option<PathBuf>,
    pub branch: Option<String>,
    pub first: Option<String>,
}

fn has(line: &[u8], needle: &[u8]) -> bool {
    line.windows(needle.len()).any(|w| w == needle)
}

/// Texto del mensaje de una línea `user` si es escrito por la persona: ni subagente, ni meta,
/// ni solo resultados de herramientas, ni órdenes (`<command-name>`…).
pub fn user_text(v: &Value) -> Option<String> {
    if v.get("type")?.as_str()? != "user" {
        return None;
    }
    if v.get("isSidechain").and_then(Value::as_bool) == Some(true)
        || v.get("isMeta").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let content = v.get("message")?.get("content")?;
    let raw = match content {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().find_map(|b| {
            (b.get("type")?.as_str()? == "text")
                .then(|| b.get("text")?.as_str().map(str::to_string))
                .flatten()
        })?,
        _ => return None,
    };
    let text = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() || text.starts_with('<') || text.starts_with("Caveat:") {
        return None;
    }
    if text.chars().count() > FIRST_MAX {
        let cut: String = text.chars().take(FIRST_MAX).collect();
        return Some(format!("{cut}…"));
    }
    Some(text)
}

/// Primer `cwd`, rama y primer mensaje de la persona. Para en cuanto tiene `cwd` y `first`,
/// o a 1 MB leído. Una línea que no se lee se ignora.
pub fn head(reader: impl BufRead) -> Head {
    let mut h = Head::default();
    for line in reader.take(HEAD_LIMIT).split(b'\n') {
        let Ok(line) = line else { break };
        let wants_cwd = h.cwd.is_none() && has(&line, b"\"cwd\"");
        let wants_first = h.first.is_none() && has(&line, b"\"type\":\"user\"");
        if !wants_cwd && !wants_first {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if h.cwd.is_none()
            && let Some(c) = v
                .get("cwd")
                .and_then(Value::as_str)
                .filter(|c| !c.is_empty())
        {
            h.cwd = Some(PathBuf::from(c));
            h.branch = v
                .get("gitBranch")
                .and_then(Value::as_str)
                .filter(|b| !b.is_empty())
                .map(str::to_string);
        }
        if h.first.is_none() {
            h.first = user_text(&v);
        }
        if h.cwd.is_some() && h.first.is_some() {
            break;
        }
    }
    h
}

/// Título de la sesión en el final del archivo: el personal (`custom-title`) gana al
/// automático (`ai-title`); de cada tipo vale el último. `whole_file`: el trozo empieza en
/// el byte 0; si no, la primera línea puede venir cortada y se descarta.
pub fn tail_title(bytes: &[u8], whole_file: bool) -> Option<String> {
    let mut lines = bytes.split(|b| *b == b'\n');
    if !whole_file {
        lines.next();
    }
    let (mut custom, mut ai) = (None, None);
    for line in lines {
        // Los bytes solo descartan rápido; el tipo lo decide `type`: un `aiTitle` cuyo
        // texto es «custom-title» no es un título personal.
        if !has(line, b"\"custom-title\"") && !has(line, b"\"ai-title\"") {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let (key, slot) = match v.get("type").and_then(Value::as_str) {
            Some("custom-title") => ("customTitle", &mut custom),
            Some("ai-title") => ("aiTitle", &mut ai),
            _ => continue,
        };
        if let Some(t) = v.get(key).and_then(Value::as_str).filter(|t| !t.is_empty()) {
            *slot = Some(t.to_string());
        }
    }
    custom.or(ai)
}

/// Una sesión pasada lista para mostrar.
#[derive(Clone, Debug, PartialEq)]
pub struct Past {
    pub id: String,
    pub dir: PathBuf,
    pub branch: Option<String>,
    pub title: Option<String>,
    pub first: Option<String>,
    pub modified: SystemTime,
    /// Si su carpeta seguía ahí en el último recorrido. La mira el hilo de `Scanner` en
    /// cada `scan` (no se guarda entre recorridos), no la interfaz: una carpeta en una
    /// unidad de red que no responde (o un enlace hacia ella) la dejaría parada. Si no se
    /// puede mirar, cuenta como que no existe.
    pub dir_exists: bool,
}

impl Past {
    /// Lo que se enseña como título: el título, o el primer mensaje entre «…» si no hay.
    pub fn label(&self) -> String {
        match (&self.title, &self.first) {
            (Some(t), _) => t.clone(),
            (None, Some(f)) => format!("«{f}»"),
            (None, None) => String::new(),
        }
    }
}

/// Dónde se busca: título, primer mensaje, nombre de la carpeta y rama, sin mayúsculas ni
/// tildes. Se hace una vez por fila (`rows`), no en cada cuadro.
fn haystack(p: &Past) -> String {
    agents::fold(&format!(
        "{} {} {} {}",
        p.title.as_deref().unwrap_or(""),
        p.first.as_deref().unwrap_or(""),
        proc::base_name(&p.dir),
        p.branch.as_deref().unwrap_or("")
    ))
}

/// Todas las palabras de `query` (sin mayúsculas ni tildes) aparecen en el pajar de la
/// fila. Una consulta vacía lo acepta todo sin más trabajo.
pub fn matches(r: &Row, query: &str) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    agents::fold(query)
        .split_whitespace()
        .all(|w| r.hay.contains(w))
}

/// Grupo de fecha de una sesión.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Day {
    Today,
    Yesterday,
    Week,
    Older,
}

/// Grupo por día de calendario local (`utc_offset_secs` respecto a UTC).
pub fn day(modified: SystemTime, now: SystemTime, utc_offset_secs: i64) -> Day {
    let secs = |t: SystemTime| match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    };
    let n = |t: SystemTime| (secs(t) + utc_offset_secs).div_euclid(86_400);
    match n(now) - n(modified) {
        ..=0 => Day::Today,
        1 => Day::Yesterday,
        2..=6 => Day::Week,
        _ => Day::Older,
    }
}

/// Más reciente primero.
pub fn sorted(v: &mut [Past]) {
    v.sort_by_key(|p| std::cmp::Reverse(p.modified));
}

/// Carpeta de proyectos de Claude Code: `COLIBRI_CLAUDE_PROJECTS` o `~/.claude/projects`.
pub fn projects_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("COLIBRI_CLAUDE_PROJECTS").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    Some(dirs::home_dir()?.join(".claude/projects"))
}

/// Lo ya leído de cada archivo: su mtime y tamaño al leerlo, y la sesión (`None` si no
/// tiene ni título ni primer mensaje).
#[derive(Default)]
pub struct Cache(HashMap<PathBuf, (SystemTime, u64, Option<Past>)>);

/// Lee un `.jsonl`: carpeta y primer mensaje al principio, título al final.
fn read_one(path: &Path, id: String, modified: SystemTime, len: u64) -> Option<Past> {
    let mut file = File::open(path).ok()?;
    let h = head(BufReader::new(&file));
    let start = len.saturating_sub(TAIL_LEN);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::new();
    file.take(TAIL_LEN).read_to_end(&mut tail).ok()?;
    let title = tail_title(&tail, start == 0);
    if title.is_none() && h.first.is_none() {
        return None;
    }
    // Sin carpeta no hay dónde retomarla: no se lista.
    let dir = h.cwd?;
    Some(Past {
        id,
        dir,
        branch: h.branch,
        title,
        first: h.first,
        modified,
        dir_exists: false,
    })
}

/// Recorre `<dir>/*/*.jsonl` (solo ese nivel). Relee solo los archivos cuyo mtime o tamaño
/// cambió; olvida del caché los que ya no están. Devuelve las sesiones, la más reciente primero,
/// con `dir_exists` mirado de nuevo en cada llamada (una vez por carpeta distinta). Corre en el
/// hilo de `Scanner`, nunca en el de la interfaz.
pub fn scan(dir: &Path, cache: &mut Cache) -> Vec<Past> {
    let mut seen = Vec::new();
    let projects = std::fs::read_dir(dir).into_iter().flatten().flatten();
    for project in projects {
        if !project.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let files = std::fs::read_dir(project.path())
            .into_iter()
            .flatten()
            .flatten();
        for f in files {
            let path = f.path();
            if path.extension().is_none_or(|e| e != "jsonl") {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| claude::safe_id(s))
                .map(str::to_string)
            else {
                continue;
            };
            let Ok(meta) = f.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let (Ok(modified), len) = (meta.modified(), meta.len()) else {
                continue;
            };
            let fresh = cache
                .0
                .get(&path)
                .is_some_and(|(m, l, _)| *m == modified && *l == len);
            if !fresh {
                let past = read_one(&path, id, modified, len);
                cache.0.insert(path.clone(), (modified, len, past));
            }
            seen.push(path);
        }
    }
    let seen: std::collections::HashSet<_> = seen.into_iter().collect();
    cache.0.retain(|p, _| seen.contains(p));
    let mut out: Vec<Past> = cache.0.values().filter_map(|(_, _, p)| p.clone()).collect();
    let mut exists: HashMap<PathBuf, bool> = HashMap::new();
    for p in &mut out {
        p.dir_exists = *exists
            .entry(p.dir.clone())
            .or_insert_with(|| p.dir.is_dir());
    }
    sorted(&mut out);
    out
}

/// Pestaña de Colibrí con Claude en marcha.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenTab {
    pub id: u64,
    pub session: String,
    pub pid: i32,
}

/// Estado de una fila del cuadro.
#[derive(Clone, Debug, PartialEq)]
pub enum RowState {
    /// Abierta en una pestaña de Colibrí.
    InTab(u64),
    /// Abierta (interactiva) en otra terminal.
    OtherTerminal,
    /// Sigue viva en segundo plano.
    Background,
    /// Su carpeta ya no existe.
    MissingDir,
    Normal,
}

/// Estado de `p`. Orden: pestaña > otra terminal > segundo plano > carpeta inexistente > normal.
/// `fg`: (pestaña, pid en primer plano) de todas las pestañas: un Claude interactivo de esa
/// sesión en primer plano de una pestaña es esa pestaña, aunque aún no se sepa su sesión.
pub fn state(
    p: &Past,
    tabs: &[OpenTab],
    fg: &[(u64, i32)],
    live: &[claude::Running],
    dir_exists: bool,
) -> RowState {
    if let Some(t) = tabs.iter().find(|t| t.session == p.id) {
        return RowState::InTab(t.id);
    }
    let mut mine = live.iter().filter(|r| !r.background && r.session == p.id);
    if let Some(&(id, _)) = mine
        .clone()
        .find_map(|r| fg.iter().find(|(_, pid)| *pid == r.pid))
    {
        return RowState::InTab(id);
    }
    let other = mine.any(|r| !tabs.iter().any(|t| t.pid == r.pid));
    if other {
        return RowState::OtherTerminal;
    }
    if live.iter().any(|r| r.background && r.session == p.id) {
        return RowState::Background;
    }
    if dir_exists {
        RowState::Normal
    } else {
        RowState::MissingDir
    }
}

/// Lo que hace Enter sobre una fila.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Focus(u64),
    /// Pestaña nueva en `dir` (o en la carpeta por defecto) que ejecuta `command`.
    Open {
        dir: Option<PathBuf>,
        command: String,
    },
    Nothing,
}

/// En segundo plano solo se puede conectar (`claude attach`) si se sabe su `jobId`; sin él,
/// retomarla abriría una segunda copia, así que no se hace nada.
pub fn action(p: &Past, st: &RowState, live: &[claude::Running], dir_exists: bool) -> Action {
    match st {
        RowState::InTab(id) => Action::Focus(*id),
        RowState::Background
            if !live
                .iter()
                .any(|r| r.background && r.session == p.id && r.job.is_some()) =>
        {
            Action::Nothing
        }
        RowState::Background => Action::Open {
            dir: dir_exists.then(|| p.dir.clone()),
            command: claude::resume_command(&p.id, "", live),
        },
        RowState::MissingDir | RowState::OtherTerminal => Action::Nothing,
        RowState::Normal => Action::Open {
            dir: Some(p.dir.clone()),
            command: claude::resume_command(&p.id, "", live),
        },
    }
}

/// Una fila del cuadro: la sesión con su estado, su grupo de fecha, el pajar de la búsqueda
/// y cómo se nombra su carpeta, calculados al recibir la lista o al abrir el cuadro (no en
/// cada cuadro: miran el disco y los procesos, y son cientos de filas).
#[derive(Clone, Debug)]
pub struct Row {
    pub past: Past,
    pub state: RowState,
    pub day: Day,
    /// Lo que mira `matches`, ya plegado.
    pub hay: String,
    /// Etiqueta de la carpeta, decidida sobre todas las filas: no cambia al teclear.
    pub folder: String,
}

/// Filas para `list`. Si la carpeta sigue ahí lo dice `Past::dir_exists`, del último
/// recorrido: aquí no se mira el disco. `fg`, como en `state`.
pub fn rows(
    list: &[Past],
    tabs: &[OpenTab],
    fg: &[(u64, i32)],
    live: &[claude::Running],
    now: SystemTime,
    utc_offset_secs: i64,
) -> Vec<Row> {
    let dirs: Vec<&Path> = list.iter().map(|p| p.dir.as_path()).collect();
    list.iter()
        .zip(folder_labels(&dirs))
        .map(|(p, folder)| Row {
            past: p.clone(),
            state: state(p, tabs, fg, live, p.dir_exists),
            day: day(p.modified, now, utc_offset_secs),
            hay: haystack(p),
            folder,
        })
        .collect()
}

/// Cómo se nombra cada carpeta: su nombre, o la ruta abreviada con `~` si otra carpeta
/// distinta de la lista se llama igual (como `agents::groups`).
pub fn folder_labels(dirs: &[&Path]) -> Vec<String> {
    let names: Vec<String> = dirs.iter().map(|d| proc::base_name(d)).collect();
    // Por nombre: la primera carpeta vista y si hay otra distinta con ese nombre. Una
    // pasada: puede haber cientos de filas.
    let mut seen: HashMap<&str, (&Path, bool)> = HashMap::new();
    for (d, n) in dirs.iter().zip(&names) {
        seen.entry(n.as_str())
            .and_modify(|(first, clash)| *clash |= first != d)
            .or_insert((d, false));
    }
    dirs.iter()
        .zip(&names)
        .map(|(d, n)| {
            if seen[n.as_str()].1 {
                proc::pretty_path(d)
            } else {
                n.clone()
            }
        })
        .collect()
}

/// Diferencia de la hora local con UTC, en segundos (cambia con el horario de verano).
pub fn utc_offset() -> i64 {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // localtime_r es reentrante: no comparte el búfer estático de localtime.
    if unsafe { libc::localtime_r(&now, &mut tm) }.is_null() {
        return 0;
    }
    tm.tm_gmtoff
}

/// Hilo que recorre las sesiones pasadas solo mientras el cuadro está abierto.
pub struct Scanner {
    /// `None`: aún no leyó nada.
    pub data: Arc<Mutex<Option<Vec<Past>>>>,
    /// Encendido mientras el cuadro se ve; apagado, el hilo ni lee ni despierta.
    pub switch: Arc<Switch>,
}

impl Scanner {
    pub fn start() -> Self {
        let data = Arc::new(Mutex::new(None));
        let switch = Arc::new(Switch::default());
        let (d, sw) = (data.clone(), switch.clone());
        std::thread::Builder::new()
            .name("colibri-recent".into())
            .spawn(move || {
                let mut cache = Cache::default();
                loop {
                    if sw.is_on()
                        && let Some(dir) = projects_dir()
                    {
                        let list = scan(&dir, &mut cache);
                        let mut guard = d.lock().unwrap_or_else(|e| e.into_inner());
                        if guard.as_ref() != Some(&list) {
                            *guard = Some(list);
                            drop(guard);
                            crate::shell::wake_all();
                        }
                    }
                    sw.wait(Duration::from_secs(3600));
                }
            })
            .ok();
        Self { data, switch }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    #[test]
    fn lee_el_primer_cwd_y_mensaje() {
        let t = concat!(
            r#"{"type":"user","cwd":"/a","gitBranch":"main","message":{"role":"user","content":"<command-name>/x</command-name>"}}"#,
            "\n",
            r#"{"type":"user","isSidechain":true,"cwd":"/a","message":{"content":"de subagente"}}"#,
            "\n",
            r#"{"type":"user","cwd":"/a","message":{"content":[{"type":"tool_result"},{"type":"text","text":"hola mundo"}]}}"#,
            "\n",
            r#"{"type":"user","cwd":"/b","message":{"content":"otra"}}"#,
            "\n",
        );
        assert_eq!(
            head(Cursor::new(t)),
            Head {
                cwd: Some(PathBuf::from("/a")),
                branch: Some("main".into()),
                first: Some("hola mundo".into())
            }
        );
    }

    #[test]
    fn primer_mensaje_en_una_linea() {
        let t = "{\"type\":\"user\",\"cwd\":\"/a\",\"message\":{\"content\":\"línea uno\\nlínea \\\"dos\\\"á\"}}\n";
        assert_eq!(
            head(Cursor::new(t)).first,
            Some("línea uno línea \"dos\"á".into())
        );
        let largo = "x".repeat(500);
        let t = format!(
            "{{\"type\":\"user\",\"cwd\":\"/a\",\"message\":{{\"content\":\"{largo}\"}}}}\n"
        );
        let f = head(Cursor::new(t)).first.unwrap();
        assert_eq!(f, format!("{}…", "x".repeat(200)));
    }

    #[test]
    fn titulo_personal_gana() {
        let l = |t: &str, k: &str, v: &str| format!("{{\"type\":\"{t}\",\"{k}\":\"{v}\"}}\n");
        let a = l("ai-title", "aiTitle", "A");
        let c = l("custom-title", "customTitle", "C");
        let b = l("ai-title", "aiTitle", "B");
        assert_eq!(
            tail_title(format!("{a}{c}{b}").as_bytes(), true),
            Some("C".into())
        );
        assert_eq!(
            tail_title(format!("{a}{b}").as_bytes(), true),
            Some("B".into())
        );
        assert_eq!(tail_title(b"{\"type\":\"user\"}\n", true), None);
    }

    #[test]
    fn final_con_linea_cortada() {
        let t = "\"aiTitle\":\"roto\"}\n{\"type\":\"ai-title\",\"aiTitle\":\"Bueno\"}\n{\"type\":\"ai-ti";
        assert_eq!(tail_title(t.as_bytes(), false), Some("Bueno".into()));
        let t = "{\"type\":\"ai-title\",\"aiTitle\":\"Bueno\"}\n{\"type\":\"ai-ti";
        assert_eq!(tail_title(t.as_bytes(), true), Some("Bueno".into()));
    }

    fn past(title: Option<&str>, dir: &str, branch: Option<&str>) -> Past {
        Past {
            id: "id".into(),
            dir: PathBuf::from(dir),
            branch: branch.map(Into::into),
            title: title.map(Into::into),
            first: None,
            modified: SystemTime::UNIX_EPOCH,
            dir_exists: true,
        }
    }

    /// Filas de `list` sin pestañas ni procesos, todas con su carpeta.
    fn filas(list: &[Past]) -> Vec<Row> {
        rows(list, &[], &[], &[], SystemTime::UNIX_EPOCH, 0)
    }

    #[test]
    fn filtra_sin_tildes_y_por_palabras() {
        let mut p = past(
            Some("Reintentos de notificación"),
            "/x/deliverynotifications-or",
            Some("feat/reintentos"),
        );
        p.first = Some("Arréglalo YA".into());
        let r = &filas(&[p])[0];
        assert!(matches(r, "notificacion delivery"));
        assert!(matches(r, "NOTIF reint"));
        assert!(matches(r, "arreglalo"));
        assert!(!matches(r, "pagos"));
        assert!(
            !matches(r, "x"),
            "la ruta de la carpeta no cuenta, solo su nombre"
        );
        assert!(matches(r, ""));
        assert!(matches(r, "   "));
    }

    #[test]
    fn la_etiqueta_de_carpeta_no_cambia_al_filtrar() {
        let home = dirs::home_dir().unwrap();
        let a = home.join("x/app");
        let uno = past(Some("Uno"), a.to_str().unwrap(), None);
        let dos = past(Some("Dos"), "/otro/app", None);
        let v = filas(&[uno, dos]);
        let shown: Vec<&Row> = v.iter().filter(|r| matches(r, "uno")).collect();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].folder, "~/x/app");
        assert_eq!(v[1].folder, "/otro/app");
    }

    #[test]
    fn un_ai_title_que_dice_custom_title() {
        let t = "{\"type\":\"ai-title\",\"aiTitle\":\"custom-title\"}\n";
        assert_eq!(tail_title(t.as_bytes(), true), Some("custom-title".into()));
        let t = "{\"type\":\"custom-title\",\"customTitle\":\"ai-title\"}\n{\"type\":\"ai-title\",\"aiTitle\":\"B\"}\n";
        assert_eq!(tail_title(t.as_bytes(), true), Some("ai-title".into()));
    }

    #[test]
    fn el_primer_mensaje_pasado_1_mb_no_se_lee() {
        let mut s = String::from("{\"type\":\"assistant\",\"cwd\":\"/a\"}\n");
        let relleno = "{\"type\":\"assistant\"}\n";
        s.push_str(&relleno.repeat((HEAD_LIMIT as usize) / relleno.len() + 1));
        s.push_str("{\"type\":\"user\",\"message\":{\"content\":\"tarde\"}}\n");
        let h = head(Cursor::new(s));
        assert_eq!(h.cwd, Some(PathBuf::from("/a")));
        assert_eq!(h.first, None);
    }

    #[test]
    fn grupos_por_dia() {
        let off = -5 * 3600;
        // 2026-12-10 00:30 local = 05:30 UTC.
        let now_utc = utc(2026, 12, 10, 5, 30);
        let loc = |d: u64, h: u64, m: u64| utc(2026, 12, d, h + 5, m);
        let now = now_utc;
        assert_eq!(day(loc(10, 0, 10), now, off), Day::Today);
        assert_eq!(day(loc(9, 23, 50), now, off), Day::Yesterday);
        assert_eq!(
            day(now - Duration::from_secs(3 * 86400), now, off),
            Day::Week
        );
        assert_eq!(
            day(now - Duration::from_secs(8 * 86400), now, off),
            Day::Older
        );
        // Bordes: hace 6 días de calendario aún es «esta semana»; hace 7, ya no.
        assert_eq!(day(loc(4, 0, 0), now, off), Day::Week);
        assert_eq!(day(loc(3, 23, 59), now, off), Day::Older);
    }

    use std::fs;
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Carpeta temporal única, borrada al soltarla.
    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let d = std::env::temp_dir().join(format!(
                "colibri-recent-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::SeqCst)
            ));
            fs::create_dir_all(&d).unwrap();
            Self(d)
        }
        fn put(&self, rel: &str, text: &str) -> PathBuf {
            let f = self.0.join(rel);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(&f, text).unwrap();
            f
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    const VALIDA: &str = concat!(
        r#"{"type":"user","cwd":"/a/b","gitBranch":"main","message":{"content":"hola"}}"#,
        "\n"
    );

    #[test]
    fn lee_solo_el_primer_nivel() {
        let t = Tmp::new();
        t.put("p1/aaaa-1111.jsonl", VALIDA);
        t.put("p1/aaaa-1111/subagents/x.jsonl", VALIDA);
        t.put("p1/mal;id.jsonl", VALIDA);
        t.put("p2/vacia.jsonl", "{\"type\":\"assistant\"}\n");
        let v = scan(&t.0, &mut Cache::default());
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].id, "aaaa-1111");
        assert_eq!(v[0].dir, PathBuf::from("/a/b"));
    }

    #[test]
    fn usa_el_cache() {
        let t = Tmp::new();
        let f = t.put("p/s1.jsonl", VALIDA);
        let mut c = Cache::default();
        let a = scan(&t.0, &mut c);
        assert_eq!(scan(&t.0, &mut c), a);
        assert_eq!(a[0].title, None);
        let mut h = fs::OpenOptions::new().append(true).open(&f).unwrap();
        writeln!(h, r#"{{"type":"custom-title","customTitle":"Nuevo"}}"#).unwrap();
        drop(h);
        let b = scan(&t.0, &mut c);
        assert_eq!(b[0].title.as_deref(), Some("Nuevo"));
    }

    #[test]
    fn quita_las_que_ya_no_estan() {
        let t = Tmp::new();
        let f = t.put("p/s1.jsonl", VALIDA);
        t.put("p/vacia.jsonl", "{}\n");
        let mut c = Cache::default();
        assert_eq!(scan(&t.0, &mut c).len(), 1);
        assert_eq!(c.0.len(), 2);
        fs::remove_file(&f).unwrap();
        fs::remove_file(t.0.join("p/vacia.jsonl")).unwrap();
        assert!(scan(&t.0, &mut c).is_empty());
        assert!(c.0.is_empty());
    }

    #[test]
    fn mira_si_la_carpeta_existe_en_cada_recorrido() {
        let t = Tmp::new();
        let carpeta = t.0.join("proyecto");
        fs::create_dir_all(&carpeta).unwrap();
        let linea = |cwd: &Path| {
            format!(
                "{{\"type\":\"user\",\"cwd\":{},\"message\":{{\"content\":\"hola\"}}}}\n",
                serde_json::to_string(cwd.to_str().unwrap()).unwrap()
            )
        };
        t.put("p/s1.jsonl", &linea(&carpeta));
        t.put("p/s2.jsonl", &linea(&t.0.join("no-existe")));
        let mut c = Cache::default();
        let ver = |v: Vec<Past>| -> Vec<(String, bool)> {
            let mut v: Vec<_> = v.into_iter().map(|p| (p.id, p.dir_exists)).collect();
            v.sort();
            v
        };
        assert_eq!(
            ver(scan(&t.0, &mut c)),
            [("s1".into(), true), ("s2".into(), false)]
        );
        // Sin tocar los .jsonl (sale del caché), la carpeta se vuelve a mirar.
        fs::remove_dir(&carpeta).unwrap();
        assert_eq!(
            ver(scan(&t.0, &mut c)),
            [("s1".into(), false), ("s2".into(), false)]
        );
    }

    #[test]
    fn carpeta_inexistente_da_lista_vacia() {
        assert_eq!(scan(Path::new("/no/existe"), &mut Cache::default()), vec![]);
    }

    #[test]
    fn archivo_grande_lee_el_final() {
        let t = Tmp::new();
        let mut s = String::from(VALIDA);
        let linea = "{\"type\":\"assistant\"}\n";
        s.push_str(&linea.repeat(2 * 1024 * 1024 / linea.len()));
        s.push_str("{\"type\":\"ai-title\",\"aiTitle\":\"Final\"}\n");
        t.put("p/grande.jsonl", &s);
        let v = scan(&t.0, &mut Cache::default());
        assert_eq!(v[0].title.as_deref(), Some("Final"));
        assert_eq!(v[0].first.as_deref(), Some("hola"));
    }

    fn running(pid: i32, session: &str, background: bool, job: Option<&str>) -> claude::Running {
        claude::Running {
            pid,
            session: session.into(),
            background,
            job: job.map(Into::into),
        }
    }

    fn con_id(id: &str, dir: &str) -> Past {
        Past {
            id: id.into(),
            ..past(Some("t"), dir, None)
        }
    }

    #[test]
    fn orden_de_estados() {
        let p = con_id("s1", "/a");
        let live = [
            running(10, "s1", false, None),
            running(11, "s1", true, Some("j1")),
        ];
        let tabs = [OpenTab {
            id: 7,
            session: "s1".into(),
            pid: 10,
        }];
        assert_eq!(state(&p, &tabs, &[], &live, true), RowState::InTab(7));
        assert_eq!(state(&p, &[], &[], &live, true), RowState::OtherTerminal);
        assert_eq!(state(&p, &[], &[], &live[1..], true), RowState::Background);
        assert_eq!(state(&p, &[], &[], &[], false), RowState::MissingDir);
        assert_eq!(state(&p, &[], &[], &[], true), RowState::Normal);
    }

    #[test]
    fn claude_en_primer_plano_de_una_pestana_cuenta_como_esa_pestana() {
        let p = con_id("s1", "/a");
        let live = [running(10, "s1", false, None)];
        // La pestaña 4 tiene el proceso en primer plano aunque aún no sepa su sesión.
        let fg = [(3, 99), (4, 10)];
        assert_eq!(state(&p, &[], &fg, &live, true), RowState::InTab(4));
        assert_eq!(
            state(&p, &[], &[(3, 99)], &live, true),
            RowState::OtherTerminal
        );
    }

    #[test]
    fn pestana_que_esta_retomando_cuenta_como_abierta() {
        let p = con_id("s1", "/a");
        // Lo que emite `claude_tabs` para una pestaña con `resuming`: sin pid aún.
        let tabs = [OpenTab {
            id: 9,
            session: "s1".into(),
            pid: 0,
        }];
        assert_eq!(state(&p, &tabs, &[], &[], true), RowState::InTab(9));
    }

    #[test]
    fn segundo_plano_sin_job_no_hace_nada() {
        let p = con_id("s1", "/a");
        let live = [running(11, "s1", true, None)];
        assert_eq!(state(&p, &[], &[], &live, true), RowState::Background);
        assert_eq!(
            action(&p, &RowState::Background, &live, true),
            Action::Nothing
        );
    }

    #[test]
    fn background_sin_carpeta_abre_igual() {
        let p = con_id("s1", "/no/existe");
        let live = [running(11, "s1", true, Some("j1"))];
        assert_eq!(
            action(&p, &RowState::Background, &live, false),
            Action::Open {
                dir: None,
                command: "claude attach j1".into()
            }
        );
    }

    #[test]
    fn normal_retoma() {
        let p = con_id("s1", "/a");
        assert_eq!(
            action(&p, &RowState::Normal, &[], true),
            Action::Open {
                dir: Some(PathBuf::from("/a")),
                command: "claude --resume s1".into()
            }
        );
        assert_eq!(action(&p, &RowState::InTab(3), &[], true), Action::Focus(3));
        assert_eq!(
            action(&p, &RowState::MissingDir, &[], false),
            Action::Nothing
        );
        assert_eq!(
            action(&p, &RowState::OtherTerminal, &[], true),
            Action::Nothing
        );
    }

    #[test]
    fn la_orden_no_lleva_la_carpeta() {
        let p = con_id("s1", "/tmp/a b;rm -rf ~");
        match action(&p, &RowState::Normal, &[], true) {
            Action::Open { dir, command } => {
                assert_eq!(command, "claude --resume s1");
                assert_eq!(dir, Some(PathBuf::from("/tmp/a b;rm -rf ~")));
            }
            otra => panic!("{otra:?}"),
        }
    }

    #[test]
    fn sin_cwd_no_sale() {
        let t = Tmp::new();
        t.put(
            "p/s1.jsonl",
            concat!(
                r#"{"type":"user","message":{"content":"hola"}}"#,
                "\n",
                r#"{"type":"ai-title","aiTitle":"Titulo"}"#,
                "\n"
            ),
        );
        assert_eq!(scan(&t.0, &mut Cache::default()), vec![]);
    }

    #[test]
    fn sin_titulo_se_ve_el_primer_mensaje_entre_comillas() {
        let mut p = past(None, "/a", None);
        p.first = Some("arregla esto".into());
        assert_eq!(p.label(), "«arregla esto»");
        p.title = Some("Arreglo".into());
        assert_eq!(p.label(), "Arreglo");
    }

    #[test]
    fn filas_con_estado_y_grupo() {
        let now = utc(2026, 12, 10, 12, 0);
        let mut hoy = con_id("s1", "/existe");
        hoy.modified = utc(2026, 12, 10, 9, 0);
        let mut ayer = con_id("s2", "/borrada");
        ayer.modified = utc(2026, 12, 9, 9, 0);
        ayer.dir_exists = false;
        let tabs = [OpenTab {
            id: 7,
            session: "s3".into(),
            pid: 40,
        }];
        let mut viva = con_id("s3", "/borrada");
        viva.modified = utc(2026, 12, 1, 9, 0);
        viva.dir_exists = false;
        let v = rows(&[hoy, ayer, viva], &tabs, &[], &[], now, 0);
        let got: Vec<(&str, RowState, Day)> = v
            .iter()
            .map(|r| (r.past.id.as_str(), r.state.clone(), r.day))
            .collect();
        assert_eq!(
            got,
            [
                ("s1", RowState::Normal, Day::Today),
                ("s2", RowState::MissingDir, Day::Yesterday),
                ("s3", RowState::InTab(7), Day::Older),
            ]
        );
    }

    #[test]
    fn carpetas_con_el_mismo_nombre() {
        let home = dirs::home_dir().unwrap();
        let a = home.join("x/app");
        let b = PathBuf::from("/otro/app");
        let c = PathBuf::from("/solo/colibri");
        let dirs = [a.as_path(), b.as_path(), c.as_path(), c.as_path()];
        assert_eq!(
            folder_labels(&dirs),
            ["~/x/app", "/otro/app", "colibri", "colibri"]
        );
    }

    /// Medida (no corre sola): lee la carpeta REAL de Claude Code, solo leyendo, e imprime
    /// únicamente cuántas sesiones hay y cuánto tarda cada pasada, nunca su contenido.
    /// `cargo test --release recent::tests::medir -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn medir() {
        let dir = projects_dir().unwrap();
        let mut cache = Cache::default();
        for pasada in 1..=2 {
            let t = std::time::Instant::now();
            let n = scan(&dir, &mut cache).len();
            println!("pasada {pasada}: {n} sesiones en {:?}", t.elapsed());
        }
    }

    /// Instante UTC de una fecha de diciembre de 2026 (h puede pasar de 23).
    fn utc(y: u64, m: u64, d: u64, h: u64, min: u64) -> SystemTime {
        assert_eq!((y, m), (2026, 12));
        // 2026-12-01 00:00 UTC = 20_788 días desde 1970.
        let days = 20_788 + (d - 1);
        SystemTime::UNIX_EPOCH + Duration::from_secs(days * 86400 + h * 3600 + min * 60)
    }
}
