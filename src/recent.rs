//! Sesiones pasadas de Claude Code: lectura de los `.jsonl` y filtro.
//!
//! Parte pura: no toca el disco por su cuenta ni abre hilos. Quien escanea
//! (`~/.claude/projects/*/*.jsonl`) le pasa lectores y trozos de bytes.

// Temporal: el escáner y el cuadro (tareas siguientes) aún no lo usan; quitar entonces.
#![allow(dead_code)]

use crate::{agents, proc};
use serde_json::Value;
use std::io::BufRead;
use std::path::PathBuf;
use std::time::SystemTime;

/// Tope de lectura al buscar carpeta y primer mensaje al principio del archivo.
const HEAD_LIMIT: u64 = 1 << 20;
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
fn user_text(v: &Value) -> Option<String> {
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
        let is_custom = has(line, b"\"custom-title\"");
        if !is_custom && !has(line, b"\"ai-title\"") {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let (kind, key, slot) = if is_custom {
            ("custom-title", "customTitle", &mut custom)
        } else {
            ("ai-title", "aiTitle", &mut ai)
        };
        if v.get("type").and_then(Value::as_str) == Some(kind)
            && let Some(t) = v.get(key).and_then(Value::as_str).filter(|t| !t.is_empty())
        {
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
}

impl Past {
    /// Título, o el primer mensaje si no hay.
    pub fn label(&self) -> String {
        self.title
            .as_ref()
            .or(self.first.as_ref())
            .cloned()
            .unwrap_or_default()
    }
}

/// Todas las palabras de `query` (sin mayúsculas ni tildes) aparecen en título, primer
/// mensaje, nombre de la carpeta o rama. Una consulta vacía lo acepta todo.
pub fn matches(p: &Past, query: &str) -> bool {
    let hay = agents::fold(&format!(
        "{} {} {} {}",
        p.title.as_deref().unwrap_or(""),
        p.first.as_deref().unwrap_or(""),
        proc::base_name(&p.dir),
        p.branch.as_deref().unwrap_or("")
    ));
    agents::fold(query)
        .split_whitespace()
        .all(|w| hay.contains(w))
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
        }
    }

    #[test]
    fn filtra_sin_tildes_y_por_palabras() {
        let p = past(
            Some("Reintentos de notificación"),
            "/x/deliverynotifications-or",
            Some("feat/reintentos"),
        );
        assert!(matches(&p, "notificacion delivery"));
        assert!(matches(&p, "NOTIF reint"));
        assert!(!matches(&p, "pagos"));
        assert!(matches(&p, ""));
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
    }

    /// Instante UTC de una fecha de diciembre de 2026 (h puede pasar de 23).
    fn utc(y: u64, m: u64, d: u64, h: u64, min: u64) -> SystemTime {
        assert_eq!((y, m), (2026, 12));
        // 2026-12-01 00:00 UTC = 20_788 días desde 1970.
        let days = 20_788 + (d - 1);
        SystemTime::UNIX_EPOCH + Duration::from_secs(days * 86400 + h * 3600 + min * 60)
    }
}
