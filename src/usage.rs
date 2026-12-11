//! Uso de los agentes (Claude Code y Codex) para el cuadro de ⌘⇧U: tokens, tareas, tiempo,
//! modelos y horas, leídos de sus transcripciones (`~/.claude/projects/**/*.jsonl`,
//! `~/.codex/sessions/**/*.jsonl`). Solo se leen: nada se escribe ni sale del Mac.
//!
//! Cada archivo es una sesión y se resume por horas (`FileSum`). Se lee por trozos desde
//! donde se quedó la vez anterior: las sesiones vivas solo crecen, así que volver a abrir el
//! cuadro solo lee lo nuevo. El resumen de un periodo (`Summary`) sale de esos resúmenes.

use crate::switch::Switch;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// Una pausa más larga que esto corta el tiempo activo de una sesión.
const IDLE_GAP: i64 = 5 * 60;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default, PartialOrd, Ord)]
pub enum Agent {
    #[default]
    Claude,
    Codex,
}

impl Agent {
    pub fn name(self) -> &'static str {
        match self {
            Agent::Claude => "Claude Code",
            Agent::Codex => "Codex",
        }
    }
}

/// Tokens y respuestas de una hora y un modelo. `input` cuenta todo lo que entró (también lo
/// que vino de caché); `cache`, la parte de caché.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Tally {
    pub input: u64,
    pub cache: u64,
    pub output: u64,
    pub turns: u64,
}

impl Tally {
    fn add(&mut self, o: &Tally) {
        self.input += o.input;
        self.cache += o.cache;
        self.output += o.output;
        self.turns += o.turns;
    }

    fn sub(&mut self, o: &Tally) {
        self.input = self.input.saturating_sub(o.input);
        self.cache = self.cache.saturating_sub(o.cache);
        self.output = self.output.saturating_sub(o.output);
        self.turns = self.turns.saturating_sub(o.turns);
    }
}

/// Lo leído de un archivo (una sesión), por horas UTC (`segundos / 3600`).
#[derive(Default, Debug)]
pub struct FileSum {
    pub agent: Agent,
    /// Por (hora, modelo); el modelo es su índice en `models`.
    pub hours: BTreeMap<(i64, u16), Tally>,
    /// Mensajes escritos por la persona, por hora.
    pub tasks: BTreeMap<i64, u32>,
    /// Tramos de actividad (segundos unix): una pausa de más de `IDLE_GAP` empieza otro.
    pub spans: Vec<(i64, i64)>,
    /// Hasta dónde se leyó (siempre tras un salto de línea) y cómo era el archivo entonces.
    offset: u64,
    len: u64,
    modified: Option<SystemTime>,
    /// Claude Code escribe cada respuesta en varias líneas seguidas con el mismo id (una por
    /// bloque) y los mismos tokens: la última vista, para no contarla dos veces.
    last: Option<(u64, (i64, u16), Tally)>,
    /// Codex: el modelo en uso (lo dice `turn_context`).
    model: Option<u16>,
    /// Nombres de los modelos de este archivo (cada archivo los suyos: se leen en paralelo).
    pub models: Models,
}

/// Lo que se lee de una respuesta de Claude Code; el resto de la línea (el contenido, lo que
/// más pesa) se salta sin construirlo.
#[derive(serde::Deserialize)]
struct ClaudeLine {
    timestamp: Option<String>,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
    message: Option<ClaudeMsg>,
}

#[derive(serde::Deserialize)]
struct ClaudeMsg {
    id: Option<String>,
    model: Option<String>,
    usage: Option<ClaudeUsage>,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct ClaudeUsage {
    input_tokens: u64,
    cache_creation_input_tokens: u64,
    cache_read_input_tokens: u64,
    output_tokens: u64,
}

impl FileSum {
    fn new(agent: Agent) -> FileSum {
        FileSum {
            agent,
            ..Default::default()
        }
    }

    fn touch(&mut self, ts: i64) {
        match self.spans.last_mut() {
            Some(last) if ts >= last.0 && ts - last.1 <= IDLE_GAP => last.1 = last.1.max(ts),
            _ => self.spans.push((ts, ts)),
        }
    }

    /// Lee las líneas completas de `bytes` (lo que siga al último salto de línea se queda
    /// para la próxima vez) y devuelve cuántos bytes consumió.
    fn codex_model(&mut self) -> u16 {
        match self.model {
            Some(m) => m,
            None => self.models.index("codex"),
        }
    }

    #[cfg(test)]
    fn feed(&mut self, bytes: &[u8]) -> usize {
        let end = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        for line in bytes[..end].split(|&b| b == b'\n') {
            self.line(line);
        }
        end
    }

    fn line(&mut self, line: &[u8]) {
        match self.agent {
            Agent::Claude => self.claude_line(line),
            Agent::Codex => self.codex_line(line),
        }
    }

    fn claude_line(&mut self, line: &[u8]) {
        if has(line, b"\"usage\"") {
            if let Ok(l) = serde_json::from_slice::<ClaudeLine>(line) {
                self.claude_answer(l);
            }
            return;
        }
        // Las líneas con resultados de herramientas son las que más pesan: ni se parsean.
        if !has(line, b"\"type\":\"user\"") || has(line, b"\"tool_result\"") {
            return;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        let Some(ts) = v
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_ts)
        else {
            return;
        };
        if crate::recent::user_text(&v).is_some() {
            *self.tasks.entry(ts.div_euclid(3600)).or_default() += 1;
            self.touch(ts);
        }
    }

    fn claude_answer(&mut self, l: ClaudeLine) {
        let (Some(ts), Some(msg)) = (l.timestamp.as_deref().and_then(parse_ts), l.message) else {
            return;
        };
        let (Some(u), Some(model)) = (msg.usage, msg.model) else {
            return;
        };
        if model.starts_with('<') {
            // «<synthetic>»: mensajes que pone Claude Code, no respuestas de un modelo.
            return;
        }
        let tally = Tally {
            input: u.input_tokens + u.cache_creation_input_tokens + u.cache_read_input_tokens,
            cache: u.cache_read_input_tokens,
            output: u.output_tokens,
            turns: 1,
        };
        let id = msg.id.or(l.request_id).map_or(0, |s| hash(&s));
        let key = (ts.div_euclid(3600), self.models.index(&model));
        // La misma respuesta otra vez: vale la última (los tokens de salida pueden crecer).
        if let Some((last_id, last_key, last)) = self.last.take()
            && last_id == id
            && id != 0
            && let Some(t) = self.hours.get_mut(&last_key)
        {
            t.sub(&last);
        }
        self.hours.entry(key).or_default().add(&tally);
        self.last = Some((id, key, tally));
        self.touch(ts);
    }

    fn codex_line(&mut self, line: &[u8]) {
        if ![
            &b"\"turn_context\""[..],
            b"\"user_message\"",
            b"\"token_count\"",
            b"\"role\":\"assistant\"",
        ]
        .iter()
        .any(|n| has(line, n))
        {
            return;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        let Some(ts) = v
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_ts)
        else {
            return;
        };
        let payload = v.get("payload");
        let kind = payload.and_then(|p| p.get("type")).and_then(Value::as_str);
        match (v.get("type").and_then(Value::as_str), kind) {
            (Some("turn_context"), _) => {
                if let Some(name) = payload.and_then(|p| p.get("model")).and_then(Value::as_str) {
                    self.model = Some(self.models.index(name));
                }
            }
            (Some("event_msg"), Some("user_message")) => {
                *self.tasks.entry(ts.div_euclid(3600)).or_default() += 1;
                self.touch(ts);
            }
            (Some("response_item"), Some("message"))
                if payload.and_then(|p| p.get("role")).and_then(Value::as_str)
                    == Some("assistant") =>
            {
                let key = (ts.div_euclid(3600), self.codex_model());
                self.hours.entry(key).or_default().turns += 1;
                self.touch(ts);
            }
            (Some("event_msg"), Some("token_count")) => {
                let Some(u) = payload
                    .and_then(|p| p.get("info"))
                    .and_then(|i| i.get("last_token_usage"))
                else {
                    return;
                };
                let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                let key = (ts.div_euclid(3600), self.codex_model());
                self.hours.entry(key).or_default().add(&Tally {
                    input: n("input_tokens"),
                    cache: n("cached_input_tokens"),
                    output: n("output_tokens"),
                    turns: 0,
                });
            }
            _ => {}
        }
    }
}

fn has(line: &[u8], needle: &[u8]) -> bool {
    line.windows(needle.len()).any(|w| w == needle)
}

fn hash(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish() | 1
}

/// `2026-12-10T23:51:13.726Z` → segundos unix. Sin zona o con `Z`, UTC.
pub fn parse_ts(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[13] != b':' {
        return None;
    }
    let num = |a: usize, z: usize| s.get(a..z)?.parse::<i64>().ok();
    let (y, m, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (hh, mm, ss) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    // Días desde 1970-01-01 (algoritmo de Howard Hinnant).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

/// Nombres de modelo, cada uno con su índice.
#[derive(Default, Debug, Clone)]
pub struct Models(pub Vec<String>);

impl Models {
    fn index(&mut self, name: &str) -> u16 {
        if let Some(i) = self.0.iter().position(|m| m == name) {
            return i as u16;
        }
        self.0.push(name.to_string());
        (self.0.len() - 1) as u16
    }
}

/// Hilos para la primera lectura (la mitad de los núcleos rápidos, hasta 4): más no la
/// acorta mucho y dejaría al resto del Mac sin aire.
const WORKERS: usize = 4;

/// Todo lo leído, por archivo.
#[derive(Default)]
pub struct Store {
    pub files: HashMap<PathBuf, FileSum>,
}

impl FileSum {
    /// Lee lo nuevo de `path` (o entero, si se acortó).
    fn update(&mut self, path: &Path) {
        let Ok(meta) = std::fs::metadata(path) else {
            return;
        };
        let (len, modified) = (meta.len(), meta.modified().ok());
        if self.len == len && self.modified == modified {
            return;
        }
        if len < self.offset {
            *self = FileSum::new(self.agent);
        }
        let Ok(mut f) = std::fs::File::open(path) else {
            return;
        };
        if f.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        // Línea a línea, con un búfer que solo crece hasta la línea más larga: leer el archivo
        // entero llevaba la memoria a cientos de MB (hay transcripciones enormes y se leen
        // varias a la vez).
        let mut reader = std::io::BufReader::with_capacity(64 * 1024, f.take(len - self.offset));
        let mut buf = Vec::new();
        loop {
            buf.clear();
            let Ok(n) = reader.read_until(b'\n', &mut buf) else {
                return;
            };
            // Al final, una línea a medias (Claude escribiendo) se deja para la próxima vez.
            if n == 0 || buf.last() != Some(&b'\n') {
                break;
            }
            self.line(&buf[..n - 1]);
            self.offset += n as u64;
        }
        self.len = len;
        self.modified = modified;
    }
}

impl Store {
    /// Recorre las carpetas de los agentes y lee lo nuevo de cada archivo, varios a la vez;
    /// lo que ya no existe se olvida.
    pub fn scan(&mut self, roots: &[(PathBuf, Agent)]) {
        let mut work: Vec<(PathBuf, FileSum)> = Vec::new();
        for (root, agent) in roots {
            for path in jsonl_files(root) {
                let sum = self
                    .files
                    .remove(&path)
                    .unwrap_or_else(|| FileSum::new(*agent));
                work.push((path, sum));
            }
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        let slots: Vec<Mutex<&mut (PathBuf, FileSum)>> = work.iter_mut().map(Mutex::new).collect();
        let workers = std::thread::available_parallelism()
            .map_or(1, |n| n.get() / 2)
            .clamp(1, WORKERS);
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| {
                    while let Some(slot) =
                        slots.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                    {
                        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                        let (path, sum) = &mut **guard;
                        sum.update(path);
                    }
                });
            }
        });
        drop(slots);
        // Lo que no apareció (borrado) ya se quitó al sacar cada archivo del mapa.
        self.files = work.into_iter().collect();
    }

    /// Lo leído, aplanado, para calcular resúmenes sin el almacén; los modelos de cada
    /// archivo pasan a una sola lista.
    pub fn snapshot(&self) -> Snapshot {
        let mut models = Models::default();
        let mut snap = Snapshot::default();
        let mut paths: Vec<_> = self.files.keys().collect();
        // Siempre en el mismo orden: así dos lecturas iguales dan la misma foto.
        paths.sort();
        for path in paths {
            let sum = &self.files[path];
            // Codex lanzado desde su SDK deja sesiones con el mensaje y sin ninguna respuesta
            // (miles, de scripts): no son tareas de un agente que trabajó.
            if sum.agent == Agent::Codex && sum.hours.values().all(|t| t.turns == 0) {
                continue;
            }
            let map: Vec<u16> = sum.models.0.iter().map(|m| models.index(m)).collect();
            for (&(hour, model), t) in &sum.hours {
                snap.hours.push((hour, sum.agent, map[model as usize], *t));
            }
            for (&hour, &n) in &sum.tasks {
                snap.tasks.push((hour, sum.agent, n));
            }
            snap.spans
                .extend(sum.spans.iter().map(|&(a, b)| (sum.agent, a, b)));
        }
        snap.models = models.0;
        snap
    }
}

/// Los `.jsonl` bajo `root`, a cualquier profundidad (los subagentes van en subcarpetas).
fn jsonl_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let path = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(path),
                Ok(t) if t.is_file() && path.extension().is_some_and(|x| x == "jsonl") => {
                    out.push(path)
                }
                _ => {}
            }
        }
    }
    out
}

/// Lo leído, aplanado: (hora UTC, agente, modelo, totales), (hora, agente, tareas) y
/// (agente, inicio, fin) de cada tramo activo.
#[derive(Default, Clone, PartialEq, Debug)]
pub struct Snapshot {
    pub models: Vec<String>,
    pub hours: Vec<(i64, Agent, u16, Tally)>,
    pub tasks: Vec<(i64, Agent, u32)>,
    pub spans: Vec<(Agent, i64, i64)>,
}

/// Cuántos días mira el cuadro (`None`: todo).
pub type Period = Option<u32>;

/// Lo que enseña el cuadro para un periodo, con lo mismo del periodo anterior para comparar.
#[derive(Default, Clone, PartialEq, Debug)]
pub struct Summary {
    /// Primer día (local, días desde 1970) y cuántos.
    pub first_day: i64,
    pub days: usize,
    pub now: Totals,
    pub before: Option<Totals>,
    /// Por día: entrada, salida, tareas, segundos activos.
    pub daily: Vec<(u64, u64, u64, u64)>,
    /// Respuestas por día de la semana (0 = lunes) y hora local.
    pub heat: [[u64; 24]; 7],
    /// Por modelo: nombre, entrada, salida, respuestas; de más a menos entrada.
    pub models: Vec<(String, u64, u64, u64)>,
    /// Por agente: entrada, salida, segundos activos (aunque se filtre por uno).
    pub agents: Vec<(Agent, u64, u64, u64)>,
}

#[derive(Default, Clone, Copy, PartialEq, Debug)]
pub struct Totals {
    pub input: u64,
    pub cache: u64,
    pub output: u64,
    pub turns: u64,
    pub tasks: u64,
    /// Segundos activos sumando sesiones (dos a la vez cuentan doble, como en la imagen).
    pub secs: u64,
    /// Máximo de sesiones activas a la vez.
    pub peak: u32,
}

/// El resumen de los `period` días que acaban hoy (`today`, día local), solo de `agent` si
/// se da. `tz`: segundos respecto a UTC.
pub fn summarize(
    snap: &Snapshot,
    period: Period,
    agent: Option<Agent>,
    today: i64,
    tz: i64,
) -> Summary {
    let day_of = |secs: i64| (secs + tz).div_euclid(86_400);
    let keep = |a: Agent| agent.is_none_or(|x| x == a);
    let first_data = snap
        .hours
        .iter()
        .filter(|h| keep(h.1))
        .map(|h| day_of(h.0 * 3600))
        .chain(
            snap.tasks
                .iter()
                .filter(|t| keep(t.1))
                .map(|t| day_of(t.0 * 3600)),
        )
        .min()
        .unwrap_or(today);
    let days = match period {
        Some(n) => n.max(1) as i64,
        None => (today - first_data + 1).max(1),
    };
    let first_day = today - days + 1;
    let mut s = Summary {
        first_day,
        days: days as usize,
        daily: vec![(0, 0, 0, 0); days as usize],
        ..Default::default()
    };
    let slot = |d: i64| (d >= first_day && d <= today).then(|| (d - first_day) as usize);
    let mut models: HashMap<u16, (u64, u64, u64)> = HashMap::new();
    let mut agents: HashMap<Agent, (u64, u64, u64)> = HashMap::new();
    for &(hour, a, model, t) in &snap.hours {
        let local = hour * 3600 + tz;
        let Some(i) = slot(local.div_euclid(86_400)) else {
            continue;
        };
        let e = agents.entry(a).or_default();
        e.0 += t.input;
        e.1 += t.output;
        if !keep(a) {
            continue;
        }
        s.now.input += t.input;
        s.now.cache += t.cache;
        s.now.output += t.output;
        s.now.turns += t.turns;
        s.daily[i].0 += t.input;
        s.daily[i].1 += t.output;
        // 1970-01-01 fue jueves: (días + 3) % 7 con lunes = 0.
        let weekday = (local.div_euclid(86_400) + 3).rem_euclid(7) as usize;
        let h = (local.rem_euclid(86_400) / 3600) as usize;
        s.heat[weekday][h] += t.turns;
        let m = models.entry(model).or_default();
        m.0 += t.input;
        m.1 += t.output;
        m.2 += t.turns;
    }
    for &(hour, a, n) in &snap.tasks {
        if let Some(i) = slot(day_of(hour * 3600))
            && keep(a)
        {
            s.now.tasks += n as u64;
            s.daily[i].2 += n as u64;
        }
    }
    let (start, end) = (first_day * 86_400 - tz, (today + 1) * 86_400 - tz);
    let mut edges = Vec::new();
    for &(a, from, to) in &snap.spans {
        let (from, to) = (from.max(start), to.min(end));
        if to <= from {
            continue;
        }
        let secs = (to - from) as u64;
        agents.entry(a).or_default().2 += secs;
        if !keep(a) {
            continue;
        }
        s.now.secs += secs;
        if let Some(i) = slot(day_of(from)) {
            s.daily[i].3 += secs;
        }
        edges.push((from, 1i32));
        edges.push((to, -1));
    }
    s.now.peak = peak(edges);
    if period.is_some() {
        let mut prev = summarize_totals(snap, first_day - days, first_day - 1, agent, tz);
        prev.peak = 0;
        s.before = Some(prev);
    }
    let mut list: Vec<_> = models
        .into_iter()
        .map(|(m, (i, o, t))| {
            let name = snap.models.get(m as usize).cloned().unwrap_or_default();
            (name, i, o, t)
        })
        .collect();
    list.sort_by(|a, b| b.1.cmp(&a.1).then(b.3.cmp(&a.3)).then(a.0.cmp(&b.0)));
    s.models = list;
    let mut agents: Vec<_> = agents
        .into_iter()
        .filter(|(_, v)| *v != (0, 0, 0))
        .map(|(a, (i, o, t))| (a, i, o, t))
        .collect();
    agents.sort_by(|a, b| b.1.cmp(&a.1).then(b.3.cmp(&a.3)).then(a.0.cmp(&b.0)));
    s.agents = agents;
    s
}

/// Solo los totales de los días [from, to] (locales), para comparar con el periodo anterior.
fn summarize_totals(snap: &Snapshot, from: i64, to: i64, agent: Option<Agent>, tz: i64) -> Totals {
    let keep = |a: Agent| agent.is_none_or(|x| x == a);
    let inside = |secs: i64| (from..=to).contains(&(secs + tz).div_euclid(86_400));
    let mut t = Totals::default();
    for &(hour, a, _, x) in &snap.hours {
        if keep(a) && inside(hour * 3600) {
            t.input += x.input;
            t.cache += x.cache;
            t.output += x.output;
            t.turns += x.turns;
        }
    }
    for &(hour, a, n) in &snap.tasks {
        if keep(a) && inside(hour * 3600) {
            t.tasks += n as u64;
        }
    }
    let (start, end) = (from * 86_400 - tz, (to + 1) * 86_400 - tz);
    for &(a, f, e) in &snap.spans {
        let (f, e) = (f.max(start), e.min(end));
        if keep(a) && e > f {
            t.secs += (e - f) as u64;
        }
    }
    t
}

/// Máximo de tramos abiertos a la vez (+1 al empezar, −1 al acabar; en el mismo segundo,
/// antes los que acaban).
fn peak(mut edges: Vec<(i64, i32)>) -> u32 {
    edges.sort();
    let (mut now, mut max) = (0i32, 0i32);
    for (_, d) in edges {
        now += d;
        max = max.max(now);
    }
    max.max(0) as u32
}

/// Cambio respecto al periodo anterior, en %. `None` si antes no hubo nada.
pub fn change(now: u64, before: u64) -> Option<i64> {
    (before > 0).then(|| ((now as f64 - before as f64) / before as f64 * 100.0).round() as i64)
}

/// Proveedor de un modelo por su nombre.
pub fn provider(model: &str) -> &'static str {
    let m = model.to_lowercase();
    if ["claude", "opus", "sonnet", "haiku", "fable"]
        .iter()
        .any(|p| m.contains(p))
    {
        "Anthropic"
    } else if m.starts_with("gpt")
        || m.starts_with('o') && m[1..].starts_with(char::is_numeric)
        || m.contains("codex")
    {
        "OpenAI"
    } else if m.contains("gemini") {
        "Google"
    } else if m.contains("grok") {
        "xAI"
    } else {
        "—"
    }
}

/// Carpetas que se leen: las de Claude Code y Codex (o las de `COLIBRI_CLAUDE_PROJECTS` y
/// `COLIBRI_CODEX_SESSIONS`, para probar sin los datos de verdad).
#[cfg(test)]
fn recent_tz() -> i64 {
    crate::recent::utc_offset()
}

fn roots() -> Vec<(PathBuf, Agent)> {
    let home = dirs::home_dir().unwrap_or_default();
    let env = |k: &str, d: PathBuf| std::env::var_os(k).map_or(d, PathBuf::from);
    vec![
        (
            env("COLIBRI_CLAUDE_PROJECTS", home.join(".claude/projects")),
            Agent::Claude,
        ),
        (
            env("COLIBRI_CODEX_SESSIONS", home.join(".codex/sessions")),
            Agent::Codex,
        ),
    ]
}

/// Cuánto se guarda lo leído con el cuadro cerrado.
const KEEP: Duration = Duration::from_secs(5 * 60);

/// Hilo que lee el uso solo mientras el cuadro está abierto (y cada 30 s mientras siga
/// abierto, para lo que escriban las sesiones vivas).
pub struct Scanner {
    /// `None`: aún no terminó la primera lectura.
    pub data: Arc<Mutex<Option<Arc<Snapshot>>>>,
    pub switch: Arc<Switch>,
}

impl Scanner {
    pub fn start() -> Self {
        let data = Arc::new(Mutex::new(None));
        let switch = Arc::new(Switch::default());
        let (d, sw) = (data.clone(), switch.clone());
        std::thread::Builder::new()
            .name("colibri-usage".into())
            .spawn(move || {
                let mut store = Store::default();
                loop {
                    if sw.is_on() {
                        store.scan(&roots());
                        let snap = store.snapshot();
                        let mut guard = d.lock().unwrap_or_else(|e| e.into_inner());
                        if guard.as_deref() != Some(&snap) {
                            *guard = Some(Arc::new(snap));
                            drop(guard);
                            crate::shell::wake_all();
                        }
                        sw.wait(Duration::from_secs(30));
                    } else if store.files.is_empty() {
                        sw.wait(Duration::from_secs(3600));
                    } else {
                        // Cerrado: lo leído se guarda un rato (volver a abrir es inmediato)
                        // y luego se suelta, que son decenas de MB.
                        sw.wait_for(KEEP);
                        if !sw.is_on() {
                            store = Store::default();
                            *d.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        }
                    }
                }
            })
            .ok();
        Self { data, switch }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claude(lines: &[&str]) -> (FileSum, Models) {
        let mut f = FileSum::new(Agent::Claude);
        let text = lines.join("\n") + "\n";
        f.feed(text.as_bytes());
        let m = f.models.clone();
        (f, m)
    }

    const PROMPT: &str = r#"{"type":"user","timestamp":"2026-12-10T10:00:00Z","message":{"role":"user","content":"hola"}}"#;
    const TOOL: &str = r#"{"type":"user","timestamp":"2026-12-10T10:00:30Z","message":{"content":[{"type":"tool_result","content":"x"}]}}"#;

    fn answer(id: &str, at: &str, output: u64) -> String {
        format!(
            r#"{{"type":"assistant","timestamp":"2026-12-10T{at}Z","message":{{"id":"{id}","model":"claude-opus-5-5","usage":{{"input_tokens":2,"cache_creation_input_tokens":100,"cache_read_input_tokens":900,"output_tokens":{output}}}}}}}"#
        )
    }

    #[test]
    fn fecha_iso_a_segundos() {
        assert_eq!(parse_ts("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_ts("2026-12-10T23:51:13.726Z"), Some(1_796_946_673));
        assert_eq!(parse_ts("2000-03-01T00:00:00Z"), Some(951_868_800));
        assert_eq!(parse_ts("nada"), None);
    }

    #[test]
    fn claude_cuenta_cada_respuesta_una_vez() {
        let a1 = answer("m1", "10:00:05", 10);
        let a1b = answer("m1", "10:00:06", 40);
        let a2 = answer("m2", "10:01:00", 5);
        let (f, m) = claude(&[PROMPT, &a1, &a1b, TOOL, &a2]);
        assert_eq!(m.0, ["claude-opus-5-5"]);
        let t = f
            .hours
            .values()
            .copied()
            .fold(Tally::default(), |mut a, b| {
                a.add(&b);
                a
            });
        // m1 dos veces (bloques): cuenta una, con la salida de la última línea.
        assert_eq!(
            t,
            Tally {
                input: 2 * 1002,
                cache: 2 * 900,
                output: 45,
                turns: 2
            }
        );
        // Solo el mensaje escrito por la persona es tarea; el resultado de una herramienta no.
        assert_eq!(f.tasks.values().sum::<u32>(), 1);
        assert_eq!(
            f.spans,
            [(
                parse_ts("2026-12-10T10:00:00Z").unwrap(),
                parse_ts("2026-12-10T10:01:00Z").unwrap()
            )]
        );
    }

    #[test]
    fn pausa_larga_corta_el_tramo() {
        let a = answer("m1", "10:00:05", 1);
        let b = answer("m2", "10:30:00", 1);
        let (f, _) = claude(&[&a, &b]);
        assert_eq!(f.spans.len(), 2);
    }

    #[test]
    fn lectura_por_trozos_igual_que_entera() {
        let a1 = answer("m1", "10:00:05", 10);
        let a1b = answer("m1", "10:00:06", 40);
        let a2 = answer("m2", "10:01:00", 5);
        let whole = format!("{PROMPT}\n{a1}\n{a1b}\n{a2}\n");
        let (entera, _) = claude(&[PROMPT, &a1, &a1b, &a2]);
        // Cortado a media línea y justo entre las dos líneas de la misma respuesta.
        let cut = whole.find(&a1b).unwrap() + 7;
        let mut f = FileSum::new(Agent::Claude);
        let used = f.feed(&whole.as_bytes()[..cut]);
        assert_eq!(used, whole.find(&a1b).unwrap());
        f.feed(&whole.as_bytes()[used..]);
        assert_eq!(f.hours, entera.hours);
        assert_eq!(f.tasks, entera.tasks);
    }

    #[test]
    fn codex_tareas_respuestas_y_tokens() {
        let lines = [
            r#"{"timestamp":"2026-12-10T10:00:00Z","type":"session_meta","payload":{"id":"x"}}"#,
            r#"{"timestamp":"2026-12-10T10:00:00Z","type":"turn_context","payload":{"model":"gpt-5"}}"#,
            r#"{"timestamp":"2026-12-10T10:00:01Z","type":"event_msg","payload":{"type":"user_message","message":"hola"}}"#,
            r#"{"timestamp":"2026-12-10T10:00:09Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[]}}"#,
            r#"{"timestamp":"2026-12-10T10:00:10Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":500,"cached_input_tokens":300,"output_tokens":20}}}}"#,
        ];
        let mut f = FileSum::new(Agent::Codex);
        f.feed((lines.join("\n") + "\n").as_bytes());
        assert_eq!(f.models.0, ["gpt-5"]);
        assert_eq!(f.tasks.values().sum::<u32>(), 1);
        let t = *f.hours.values().next().unwrap();
        assert_eq!(
            t,
            Tally {
                input: 500,
                cache: 300,
                output: 20,
                turns: 1
            }
        );
    }

    #[test]
    fn codex_sin_respuestas_no_cuenta() {
        let dir = std::env::temp_dir().join(format!("colibri-usage-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let user = r#"{"timestamp":"2026-12-10T10:00:01Z","type":"event_msg","payload":{"type":"user_message","message":"hola"}}"#;
        let answer = r#"{"timestamp":"2026-12-10T10:00:09Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[]}}"#;
        std::fs::write(dir.join("sola.jsonl"), format!("{user}\n")).unwrap();
        std::fs::write(dir.join("con.jsonl"), format!("{user}\n{answer}\n")).unwrap();
        let mut store = Store::default();
        store.scan(&[(dir.clone(), Agent::Codex)]);
        let snap = store.snapshot();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(store.files.len(), 2);
        assert_eq!(snap.tasks.iter().map(|t| t.2).sum::<u32>(), 1);
        assert_eq!(snap.hours.len(), 1);
    }

    #[test]
    fn resumen_de_un_periodo() {
        // Día local 100 (tz = −5 h): 10:00 locales son las 15:00 UTC.
        let tz = -5 * 3600;
        let at = |day: i64, h: i64| day * 86_400 + h * 3600 - tz;
        let tally = |i, o| Tally {
            input: i,
            cache: i / 2,
            output: o,
            turns: 1,
        };
        let snap = Snapshot {
            models: vec!["claude-opus-5-5".into(), "gpt-5".into()],
            hours: vec![
                (at(100, 10) / 3600, Agent::Claude, 0, tally(1000, 10)),
                (at(99, 23) / 3600, Agent::Codex, 1, tally(500, 5)),
                // Fuera del periodo de 2 días: cuenta en el anterior.
                (at(97, 12) / 3600, Agent::Claude, 0, tally(750, 1)),
            ],
            tasks: vec![(at(100, 10) / 3600, Agent::Claude, 3)],
            spans: vec![
                (Agent::Claude, at(100, 10), at(100, 10) + 600),
                (Agent::Codex, at(100, 10) + 300, at(100, 10) + 900),
            ],
        };
        let s = summarize(&snap, Some(2), None, 100, tz);
        assert_eq!((s.first_day, s.days), (99, 2));
        assert_eq!((s.now.input, s.now.output, s.now.turns), (1500, 15, 2));
        assert_eq!((s.now.tasks, s.now.secs, s.now.peak), (3, 1200, 2));
        assert_eq!(s.daily[0].0, 500);
        assert_eq!(s.daily[1], (1000, 10, 3, 1200));
        assert_eq!(s.before.unwrap().input, 750);
        assert_eq!(change(1500, 750), Some(100));
        // Día 100 = 1970-01-01 + 100 días = sábado (lunes = 0 → 5); 10 h local.
        assert_eq!(s.heat[5][10], 1);
        assert_eq!(s.models[0].0, "claude-opus-5-5");
        assert_eq!(s.agents.len(), 2);
        // Filtrado por un agente: los totales son solo suyos, la lista de agentes no cambia.
        let c = summarize(&snap, Some(2), Some(Agent::Codex), 100, tz);
        assert_eq!((c.now.input, c.now.peak, c.now.secs), (500, 1, 600));
        assert_eq!(c.agents.len(), 2);
        // Todo: desde el primer día con datos.
        assert_eq!(summarize(&snap, None, None, 100, tz).days, 4);
    }

    #[test]
    fn proveedores() {
        assert_eq!(provider("claude-opus-5-5"), "Anthropic");
        assert_eq!(provider("gpt-5-codex"), "OpenAI");
        assert_eq!(provider("o3"), "OpenAI");
        assert_eq!(provider("gemini-2.5-pro"), "Google");
        assert_eq!(provider("otro"), "—");
    }
}

#[cfg(test)]
mod medir {
    /// `cargo test --release medir_lectura -- --ignored --nocapture`: cuánto tarda leer todo.
    #[test]
    #[ignore]
    fn medir_lectura() {
        let t = std::time::Instant::now();
        let mut store = super::Store::default();
        store.scan(&super::roots());
        let first = t.elapsed();
        let t = std::time::Instant::now();
        store.scan(&super::roots());
        let again = t.elapsed();
        let snap = store.snapshot();
        let today =
            (super::parse_ts("2026-12-10T12:00:00Z").unwrap() + super::recent_tz()) / 86_400;
        let s = super::summarize(&snap, Some(30), None, today, super::recent_tz());
        eprintln!(
            "archivos {} · primera {first:?} · otra vez {again:?} · 30 d: entrada {} salida {} respuestas {} tareas {} horas {} pico {}",
            store.files.len(),
            s.now.input,
            s.now.output,
            s.now.turns,
            s.now.tasks,
            s.now.secs / 3600,
            s.now.peak
        );
        eprintln!("modelos {:?}", &s.models[..s.models.len().min(6)]);
        eprintln!("agentes {:?}", s.agents);
    }
}
