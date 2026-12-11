//! Cuadro de uso de los agentes (⌘⇧U), a toda la ventana: tarjetas con los totales del
//! periodo y su cambio respecto al anterior, tokens por día, a qué horas se trabaja, modelos
//! y agentes. Los datos los lee `usage::Scanner` en su hilo; aquí solo se resumen (y el
//! resumen se guarda mientras no cambien los datos, el periodo, el agente o el día).

use crate::config::Palette;
use crate::i18n;
use crate::overlay::{Overlay, fade_in, pressed};
use crate::usage::{self, Agent, Snapshot, Summary};
use crate::{App, elided};
use egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, FontId, Id, Key, LayerId, Order, Pos2, Rect,
    Sense, Stroke, Vec2,
};
use std::sync::Arc;

/// Periodos que se pueden elegir, en días (`None`: todo).
pub const PERIODS: [usage::Period; 4] = [Some(7), Some(30), Some(90), None];
pub const DEFAULT_PERIOD: usize = 1;

/// Último resumen calculado y para qué datos, periodo, agente y día.
pub struct Cached {
    snap: Arc<Snapshot>,
    period: usize,
    agent: Option<Agent>,
    today: i64,
    summary: Arc<Summary>,
}

/// `1234` → «1.2K», `402_000_000` → «402M», `6_675_000_000` → «6.7B»: con decimal solo
/// por debajo de 100 de cada unidad.
pub fn compact(n: u64) -> String {
    const UNITS: [(f64, &str); 4] = [(1e12, "T"), (1e9, "B"), (1e6, "M"), (1e3, "K")];
    for (size, unit) in UNITS {
        let v = n as f64 / size;
        if v >= 1.0 {
            return if v < 100.0 {
                format!("{:.1}{unit}", (v * 10.0).floor() / 10.0)
            } else {
                format!("{}{unit}", v.floor())
            };
        }
    }
    n.to_string()
}

/// `2674` → «2.674» en español y «2,674» en inglés.
pub fn grouped(n: u64, sep: char) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(sep);
        }
        out.push(c);
    }
    out
}

/// Segundos como «45 min», «3.5 h» o «197 h».
pub fn hours(secs: u64) -> String {
    if secs < 3600 {
        format!("{} min", secs / 60)
    } else if secs < 36_000 {
        format!("{:.1} h", secs as f64 / 3600.0)
    } else {
        format!("{} h", secs / 3600)
    }
}

/// Día (desde 1970) como `2026-12-10`.
pub fn date(day: i64) -> String {
    // Inverso de `usage::parse_ts` (Howard Hinnant).
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

fn sep() -> char {
    match i18n::lang() {
        i18n::Lang::Es => '.',
        i18n::Lang::En => ',',
    }
}

fn provider_color(pal: &Palette, provider: &str) -> Color32 {
    match provider {
        "Anthropic" => pal.ansi[3],
        "OpenAI" => pal.ansi[2],
        "Google" => pal.ansi[4],
        "xAI" => pal.ansi[5],
        _ => pal.muted,
    }
}

/// Tarjeta: título, cifra, subtítulo, valor del periodo anterior y de este, serie diaria y
/// color de su línea.
type Card<'a> = (&'a str, String, String, Option<u64>, u64, Vec<u64>, Color32);

const PAD: f32 = 18.0;
const GAP: f32 = 12.0;

fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}

/// Caja de un apartado con su título en mayúsculas; devuelve el interior bajo el título.
fn section(p: &egui::Painter, pal: &Palette, r: Rect, title: &str, note: &str) -> Rect {
    p.rect(
        r,
        CornerRadius::same(8),
        pal.bg,
        Stroke::new(1.0, pal.border),
        egui::StrokeKind::Inside,
    );
    let t = p.text(
        Pos2::new(r.left() + 14.0, r.top() + 18.0),
        Align2::LEFT_CENTER,
        title.to_uppercase(),
        mono(11.0),
        pal.muted,
    );
    if !note.is_empty() {
        let g = elided(
            p.ctx(),
            note,
            &mono(11.0),
            pal.muted,
            (r.right() - 14.0 - t.right() - 16.0).max(0.0),
        );
        let w = g.size().x;
        p.galley(
            Pos2::new(r.right() - 14.0 - w, r.top() + 18.0 - g.size().y / 2.0),
            g,
            pal.muted,
        );
    }
    Rect::from_min_max(
        Pos2::new(r.left() + 14.0, r.top() + 36.0),
        Pos2::new(r.right() - 14.0, r.bottom() - 12.0),
    )
}

/// Línea fina con los valores de cada día, escalada a su máximo.
fn sparkline(p: &egui::Painter, r: Rect, values: &[u64], color: Color32) {
    let max = values.iter().copied().max().unwrap_or(0).max(1) as f32;
    let n = values.len();
    if n < 2 {
        return;
    }
    let points: Vec<Pos2> = values
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            Pos2::new(
                r.left() + r.width() * i as f32 / (n - 1) as f32,
                r.bottom() - r.height() * v as f32 / max,
            )
        })
        .collect();
    let mut area = points.clone();
    area.push(r.right_bottom());
    area.push(r.left_bottom());
    // Relleno suave bajo la línea, en franjas verticales (convexas, como pide egui).
    for w in points.windows(2) {
        p.add(egui::Shape::convex_polygon(
            vec![
                w[0],
                w[1],
                Pos2::new(w[1].x, r.bottom()),
                Pos2::new(w[0].x, r.bottom()),
            ],
            color.gamma_multiply(0.12),
            Stroke::NONE,
        ));
    }
    p.add(egui::Shape::line(points, Stroke::new(1.5, color)));
}

impl App {
    /// El resumen para lo que se ve: el guardado si sigue valiendo, si no uno nuevo.
    fn usage_summary(
        &mut self,
        snap: &Arc<Snapshot>,
        period: usize,
        agent: Option<Agent>,
    ) -> Arc<Summary> {
        let tz = crate::recent::utc_offset();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let today = (now + tz).div_euclid(86_400);
        if let Some(c) = &self.usage_summary
            && Arc::ptr_eq(&c.snap, snap)
            && c.period == period
            && c.agent == agent
            && c.today == today
        {
            return c.summary.clone();
        }
        let summary = Arc::new(usage::summarize(snap, PERIODS[period], agent, today, tz));
        self.usage_summary = Some(Cached {
            snap: snap.clone(),
            period,
            agent,
            today,
            summary: summary.clone(),
        });
        summary
    }

    pub fn usage_ui(&mut self, ctx: &egui::Context, mut period: usize, mut agent: Option<Agent>) {
        if pressed(ctx, Key::ArrowLeft) {
            period = period.saturating_sub(1);
        }
        if pressed(ctx, Key::ArrowRight) {
            period = (period + 1).min(PERIODS.len() - 1);
        }
        let pal = self.pal.clone();
        let snap = self
            .usage
            .data
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let summary = snap.as_ref().map(|s| self.usage_summary(s, period, agent));
        let t = &i18n::t().usage;

        let screen = ctx.content_rect();
        let id = Id::unique("usage-dashboard");
        let outer = screen.shrink(24.0);
        egui::Area::new(id)
            .order(Order::Foreground)
            .fixed_pos(outer.min)
            .show(ctx, |ui| {
                let (r, _) = ui.allocate_exact_size(outer.size(), Sense::hover());
                let p = ui.painter().with_clip_rect(r);
                p.rect(
                    r,
                    CornerRadius::same(10),
                    pal.panel,
                    Stroke::new(1.0, pal.border),
                    egui::StrokeKind::Inside,
                );
                let inner = r.shrink(PAD);

                // Cabecera: título (y el agente elegido) a la izquierda, periodos y esc a la
                // derecha.
                let head_y = inner.top() + 14.0;
                let title = p.text(
                    Pos2::new(inner.left(), head_y),
                    Align2::LEFT_CENTER,
                    t.title,
                    mono(15.0),
                    pal.fg,
                );
                if let Some(a) = agent {
                    let rr = p.text(
                        Pos2::new(title.right() + 16.0, head_y),
                        Align2::LEFT_CENTER,
                        (t.only)(a.name()),
                        mono(11.5),
                        pal.accent,
                    );
                    let resp = ui
                        .interact(rr.expand(4.0), id.with("only"), Sense::click())
                        .on_hover_cursor(CursorIcon::PointingHand);
                    if resp.clicked() {
                        agent = None;
                    }
                }
                let esc = Rect::from_center_size(
                    Pos2::new(inner.right() - 18.0, head_y),
                    Vec2::new(36.0, 22.0),
                );
                p.rect_stroke(
                    esc,
                    CornerRadius::same(5),
                    Stroke::new(1.0, pal.border),
                    egui::StrokeKind::Inside,
                );
                p.text(
                    esc.center(),
                    Align2::CENTER_CENTER,
                    "esc",
                    mono(11.0),
                    pal.muted,
                );
                let esc_resp = ui
                    .interact(esc, id.with("esc"), Sense::click())
                    .on_hover_cursor(CursorIcon::PointingHand);
                let close = esc_resp.clicked();
                let mut x = esc.left() - 12.0;
                for (i, per) in PERIODS.iter().enumerate().rev() {
                    let label = match per {
                        Some(n) => (t.days)(*n),
                        None => t.all.to_string(),
                    };
                    let w = label.chars().count() as f32 * 7.2 + 20.0;
                    let b = Rect::from_min_max(
                        Pos2::new(x - w, head_y - 11.0),
                        Pos2::new(x, head_y + 11.0),
                    );
                    x = b.left() - 4.0;
                    let resp = ui
                        .interact(b, id.with(("period", i)), Sense::click())
                        .on_hover_cursor(CursorIcon::PointingHand);
                    if resp.clicked() {
                        period = i;
                    }
                    let on = i == period;
                    if on {
                        p.rect_filled(b, CornerRadius::same(5), pal.accent.gamma_multiply(0.18));
                    } else if resp.hovered() {
                        p.rect_filled(b, CornerRadius::same(5), pal.border.gamma_multiply(0.5));
                    }
                    p.text(
                        b.center(),
                        Align2::CENTER_CENTER,
                        label,
                        mono(11.5),
                        if on { pal.fg } else { pal.muted },
                    );
                }
                p.text(
                    Pos2::new(inner.right(), inner.bottom()),
                    Align2::RIGHT_BOTTOM,
                    t.keys,
                    mono(10.5),
                    pal.muted,
                );

                let body = Rect::from_min_max(
                    Pos2::new(inner.left(), inner.top() + 40.0),
                    Pos2::new(inner.right(), inner.bottom() - 20.0),
                );
                let Some(s) = summary else {
                    p.text(
                        body.center(),
                        Align2::CENTER_CENTER,
                        t.loading,
                        mono(13.0),
                        pal.muted,
                    );
                    crate::shell::animating(ui.ctx());
                    if close {
                        self.w.overlay = Overlay::None;
                    }
                    return;
                };
                if s.agents.is_empty() {
                    p.text(
                        body.center(),
                        Align2::CENTER_CENTER,
                        t.empty,
                        mono(13.0),
                        pal.muted,
                    );
                } else if let Some(a) = self.usage_body(ui, &p, &pal, body, &s, agent) {
                    agent = if agent == Some(a) { None } else { Some(a) };
                }
                if close {
                    self.w.overlay = Overlay::None;
                }
            });
        // El fondo de la terminal, oscurecido, como en los demás cuadros.
        let shown = fade_in(ctx, id);
        ctx.layer_painter(LayerId::new(Order::Middle, Id::unique("overlay-dim")))
            .rect_filled(
                screen,
                0.0,
                Color32::from_black_alpha((140.0 * shown) as u8),
            );
        crate::ring::cover(ctx, screen);
        if matches!(self.w.overlay, Overlay::Usage { .. }) {
            self.w.overlay = Overlay::Usage { period, agent };
        }
    }

    /// Tarjetas y apartados. Devuelve el agente en el que se hizo clic.
    fn usage_body(
        &self,
        ui: &egui::Ui,
        p: &egui::Painter,
        pal: &Palette,
        body: Rect,
        s: &Summary,
        agent: Option<Agent>,
    ) -> Option<Agent> {
        let t = &i18n::t().usage;
        let sep = sep();
        let now = &s.now;
        let before = s.before;

        // Tarjetas.
        let card_h = 118.0;
        let card_w = (body.width() - GAP * 3.0) / 4.0;
        let per_turn = now.output.checked_div(now.turns).unwrap_or(0);
        let cache_pct = (now.cache * 100).checked_div(now.input).unwrap_or(0);
        let cards: [Card; 4] = [
            (
                t.input,
                compact(now.input),
                (t.from_cache)(cache_pct),
                before.map(|b| b.input),
                now.input,
                s.daily.iter().map(|d| d.0).collect(),
                pal.muted,
            ),
            (
                t.output,
                compact(now.output),
                (t.per_turn)(&compact(per_turn)),
                before.map(|b| b.output),
                now.output,
                s.daily.iter().map(|d| d.1).collect(),
                pal.accent,
            ),
            (
                t.tasks,
                grouped(now.tasks, sep),
                (t.turns)(&grouped(now.turns, sep)),
                before.map(|b| b.tasks),
                now.tasks,
                s.daily.iter().map(|d| d.2).collect(),
                pal.done,
            ),
            (
                t.agent_time,
                hours(now.secs),
                (t.at_once)(now.peak),
                before.map(|b| b.secs),
                now.secs,
                s.daily.iter().map(|d| d.3).collect(),
                pal.ansi[5],
            ),
        ];
        for (i, (label, value, sub, prev, cur, series, color)) in cards.into_iter().enumerate() {
            let r = Rect::from_min_size(
                Pos2::new(body.left() + i as f32 * (card_w + GAP), body.top()),
                Vec2::new(card_w, card_h),
            );
            p.rect(
                r,
                CornerRadius::same(8),
                pal.bg,
                Stroke::new(1.0, pal.border),
                egui::StrokeKind::Inside,
            );
            let l = r.left() + 14.0;
            p.text(
                Pos2::new(l, r.top() + 18.0),
                Align2::LEFT_CENTER,
                label.to_uppercase(),
                mono(11.0),
                pal.muted,
            );
            p.text(
                Pos2::new(l, r.top() + 46.0),
                Align2::LEFT_CENTER,
                value,
                mono(24.0),
                pal.fg,
            );
            let change = match prev.and_then(|b| usage::change(cur, b)) {
                Some(c) => (t.change)(c),
                None => t.no_before.to_string(),
            };
            p.text(
                Pos2::new(l, r.top() + 74.0),
                Align2::LEFT_CENTER,
                change,
                mono(11.0),
                pal.muted,
            );
            p.text(
                Pos2::new(l, r.top() + 94.0),
                Align2::LEFT_CENTER,
                sub,
                mono(11.0),
                pal.muted,
            );
            let spark = Rect::from_min_max(
                Pos2::new(
                    r.right() - (card_w * 0.42).min(150.0) - 14.0,
                    r.top() + 34.0,
                ),
                Pos2::new(r.right() - 14.0, r.top() + 66.0),
            );
            sparkline(p, spark, &series, color);
        }

        let rest_top = body.top() + card_h + GAP;
        let row_h = ((body.bottom() - rest_top - GAP) / 2.0).max(120.0);
        let left_w = ((body.width() - GAP) * 0.58).floor();
        let mid = Rect::from_min_size(Pos2::new(body.left(), rest_top), Vec2::new(left_w, row_h));
        let heat_r = Rect::from_min_max(
            Pos2::new(mid.right() + GAP, rest_top),
            Pos2::new(body.right(), rest_top + row_h),
        );
        let low_top = rest_top + row_h + GAP;
        let models_r = Rect::from_min_max(
            Pos2::new(body.left(), low_top),
            Pos2::new(body.left() + left_w, body.bottom()),
        );
        let agents_r = Rect::from_min_max(
            Pos2::new(models_r.right() + GAP, low_top),
            Pos2::new(body.right(), body.bottom()),
        );

        self.tokens_by_day(ui, p, pal, mid, s);
        heatmap(p, pal, heat_r, s);
        models(p, pal, models_r, s);
        agents_list(ui, p, pal, agents_r, s, agent)
    }

    /// Entrada hacia arriba (gris) y salida hacia abajo (acento), cada una a su escala.
    fn tokens_by_day(&self, ui: &egui::Ui, p: &egui::Painter, pal: &Palette, r: Rect, s: &Summary) {
        let t = &i18n::t().usage;
        let with = s.daily.iter().filter(|d| d.0 + d.1 > 0).count();
        let per_day = s.now.input / with.max(1) as u64;
        let note = (t.by_day_note)(with, s.days, &compact(per_day));
        let area = section(p, pal, r, t.by_day, &note);
        let n = s.daily.len().max(1);
        let max_in = s.daily.iter().map(|d| d.0).max().unwrap_or(0).max(1) as f32;
        let max_out = s.daily.iter().map(|d| d.1).max().unwrap_or(0).max(1) as f32;
        let chart = Rect::from_min_max(area.min, Pos2::new(area.right(), area.bottom() - 16.0));
        let axis = chart.top() + chart.height() * 0.62;
        let slot = chart.width() / n as f32;
        let bar = (slot * 0.7).clamp(1.0, 14.0);
        let hover = ui
            .ctx()
            .pointer_hover_pos()
            .filter(|h| chart.contains(*h))
            .map(|h| (((h.x - chart.left()) / slot) as usize).min(n - 1));
        for (i, d) in s.daily.iter().enumerate() {
            let cx = chart.left() + slot * (i as f32 + 0.5);
            let up = (axis - chart.top() - 2.0) * d.0 as f32 / max_in;
            let down = (chart.bottom() - axis - 2.0) * d.1 as f32 / max_out;
            let lit = hover == Some(i);
            let a = if hover.is_some() && !lit { 0.45 } else { 1.0 };
            if d.0 > 0 {
                p.rect_filled(
                    Rect::from_min_max(
                        Pos2::new(cx - bar / 2.0, axis - up.max(1.0)),
                        Pos2::new(cx + bar / 2.0, axis - 1.0),
                    ),
                    CornerRadius::same(2),
                    pal.muted.gamma_multiply(0.8 * a),
                );
            }
            if d.1 > 0 {
                p.rect_filled(
                    Rect::from_min_max(
                        Pos2::new(cx - bar / 2.0, axis + 1.0),
                        Pos2::new(cx + bar / 2.0, axis + down.max(1.0)),
                    ),
                    CornerRadius::same(2),
                    pal.accent.gamma_multiply(a),
                );
            }
        }
        p.line_segment(
            [
                Pos2::new(chart.left(), axis),
                Pos2::new(chart.right(), axis),
            ],
            Stroke::new(1.0, pal.border),
        );
        // Debajo: leyenda, o el día bajo el puntero con sus cifras.
        let y = area.bottom() - 4.0;
        let text = match hover {
            Some(i) => {
                let d = s.daily[i];
                format!(
                    "{} · {} {} · {} {}",
                    date(s.first_day + i as i64),
                    t.input_short,
                    compact(d.0),
                    t.output_short,
                    compact(d.1)
                )
            }
            None => format!(
                "■ {}   {}",
                t.input_short,
                date(s.first_day) + " → " + &date(s.first_day + s.days as i64 - 1)
            ),
        };
        p.text(
            Pos2::new(area.left(), y),
            Align2::LEFT_BOTTOM,
            text,
            mono(10.5),
            pal.muted,
        );
        if hover.is_none() {
            p.text(
                Pos2::new(area.right(), y),
                Align2::RIGHT_BOTTOM,
                format!("■ {}", t.output_short),
                mono(10.5),
                pal.accent,
            );
        }
    }
}

/// Respuestas por día de la semana y hora (local), más intenso cuantas más.
fn heatmap(p: &egui::Painter, pal: &Palette, r: Rect, s: &Summary) {
    let t = &i18n::t().usage;
    let max = s.heat.iter().flatten().copied().max().unwrap_or(0);
    let busiest = (0..7)
        .flat_map(|d| (0..24).map(move |h| (d, h)))
        .max_by_key(|&(d, h)| (s.heat[d][h], std::cmp::Reverse((d, h))))
        .filter(|_| max > 0);
    let note = busiest.map_or(String::new(), |(d, h)| (t.busiest)(t.weekdays[d], h));
    let area = section(p, pal, r, t.when, &note);
    let label_w = 34.0;
    let grid = Rect::from_min_max(
        Pos2::new(area.left() + label_w, area.top()),
        Pos2::new(area.right(), area.bottom() - 16.0),
    );
    let cw = grid.width() / 24.0;
    let ch = (grid.height() / 7.0).min(cw * 1.6);
    for (d, row) in s.heat.iter().enumerate() {
        let y = grid.top() + d as f32 * ch;
        p.text(
            Pos2::new(area.left(), y + ch / 2.0),
            Align2::LEFT_CENTER,
            t.weekdays[d],
            mono(10.5),
            pal.muted,
        );
        for (h, &v) in row.iter().enumerate() {
            let cell =
                Rect::from_min_size(Pos2::new(grid.left() + h as f32 * cw, y), Vec2::new(cw, ch))
                    .shrink(1.5);
            let color = if v == 0 || max == 0 {
                pal.border.gamma_multiply(0.45)
            } else {
                // Raíz: unas pocas horas muy ocupadas no apagan todas las demás.
                let k = (v as f32 / max as f32).sqrt();
                pal.accent.gamma_multiply(0.15 + 0.85 * k)
            };
            p.rect_filled(cell, CornerRadius::same(2), color);
        }
    }
    for h in [0, 6, 12, 18] {
        p.text(
            Pos2::new(
                grid.left() + h as f32 * cw + 1.5,
                grid.top() + ch * 7.0 + 4.0,
            ),
            Align2::LEFT_TOP,
            format!("{h}"),
            mono(10.0),
            pal.muted,
        );
    }
}

/// Barra con el reparto entre proveedores y la lista de modelos que quepa.
fn models(p: &egui::Painter, pal: &Palette, r: Rect, s: &Summary) {
    let t = &i18n::t().usage;
    let area = section(p, pal, r, t.models, "");
    let total: u64 = s.models.iter().map(|m| m.1.max(m.3)).sum::<u64>().max(1);
    // Por proveedor (por tokens de entrada; sin tokens, por respuestas).
    let mut providers: Vec<(&str, u64)> = Vec::new();
    for m in &s.models {
        let prov = usage::provider(&m.0);
        let w = m.1.max(m.3);
        match providers.iter_mut().find(|(n, _)| *n == prov) {
            Some(e) => e.1 += w,
            None => providers.push((prov, w)),
        }
    }
    providers.sort_by_key(|a| std::cmp::Reverse(a.1));
    let bar = Rect::from_min_size(area.min, Vec2::new(area.width(), 8.0));
    let mut x = bar.left();
    for (prov, w) in &providers {
        let width = bar.width() * *w as f32 / total as f32;
        p.rect_filled(
            Rect::from_min_size(Pos2::new(x, bar.top()), Vec2::new(width.max(1.0), 8.0)),
            CornerRadius::same(2),
            provider_color(pal, prov),
        );
        x += width;
    }
    let mut lx = area.left();
    let ly = bar.bottom() + 14.0;
    for (prov, w) in &providers {
        let pct = (*w as f64 * 100.0 / total as f64).round();
        let rr = p.text(
            Pos2::new(lx, ly),
            Align2::LEFT_CENTER,
            format!("● {prov} {pct} %"),
            mono(10.5),
            provider_color(pal, prov),
        );
        lx = rr.right() + 14.0;
    }
    // Columnas: nombre · entrada · salida · respuestas.
    let cols = [area.right() - 150.0, area.right() - 75.0, area.right()];
    let head_y = ly + 22.0;
    for (x, label) in cols.iter().zip([t.col_input, t.col_output, t.col_turns]) {
        p.text(
            Pos2::new(*x, head_y),
            Align2::RIGHT_CENTER,
            label,
            mono(10.5),
            pal.muted,
        );
    }
    let row_h = 20.0;
    let fit = ((area.bottom() - head_y - 10.0) / row_h).floor().max(0.0) as usize;
    let shown = if s.models.len() > fit {
        fit.saturating_sub(1)
    } else {
        s.models.len()
    };
    for (k, m) in s.models.iter().take(shown).enumerate() {
        let y = head_y + row_h * (k as f32 + 1.0);
        let color = provider_color(pal, usage::provider(&m.0));
        p.circle_filled(Pos2::new(area.left() + 4.0, y), 3.0, color);
        let g = elided(
            p.ctx(),
            &m.0,
            &mono(12.0),
            pal.fg,
            cols[0] - 80.0 - area.left() - 16.0,
        );
        p.galley(
            Pos2::new(area.left() + 16.0, y - g.size().y / 2.0),
            g,
            pal.fg,
        );
        let tokens = |n: u64| {
            if n == 0 {
                "—".to_string()
            } else {
                compact(n)
            }
        };
        for (x, v) in cols
            .iter()
            .zip([tokens(m.1), tokens(m.2), grouped(m.3, sep())])
        {
            p.text(
                Pos2::new(*x, y),
                Align2::RIGHT_CENTER,
                v,
                mono(12.0),
                pal.fg,
            );
        }
    }
    if shown < s.models.len() {
        let y = head_y + row_h * (shown as f32 + 1.0);
        p.text(
            Pos2::new(area.left() + 16.0, y),
            Align2::LEFT_CENTER,
            (t.more)(s.models.len() - shown),
            mono(11.0),
            pal.muted,
        );
    }
}

/// Un renglón por agente, con barra por tokens (o por tiempo si no guarda tokens). Un clic
/// filtra todo el cuadro por él; otro, lo quita.
fn agents_list(
    ui: &egui::Ui,
    p: &egui::Painter,
    pal: &Palette,
    r: Rect,
    s: &Summary,
    agent: Option<Agent>,
) -> Option<Agent> {
    let t = &i18n::t().usage;
    let area = section(p, pal, r, t.agents, "");
    let cols = [area.right() - 150.0, area.right() - 75.0, area.right()];
    let head_y = area.top() + 4.0;
    for (x, label) in cols.iter().zip([t.col_input, t.col_output, t.col_time]) {
        p.text(
            Pos2::new(*x, head_y),
            Align2::RIGHT_CENTER,
            label,
            mono(10.5),
            pal.muted,
        );
    }
    let max_in = s.agents.iter().map(|a| a.1).max().unwrap_or(0).max(1);
    let max_t = s.agents.iter().map(|a| a.3).max().unwrap_or(0).max(1);
    let mut clicked = None;
    let row_h = 40.0;
    for (k, &(a, input, output, secs)) in s.agents.iter().enumerate() {
        let row = Rect::from_min_size(
            Pos2::new(area.left() - 6.0, head_y + 12.0 + k as f32 * row_h),
            Vec2::new(area.width() + 12.0, row_h - 4.0),
        );
        let resp = ui
            .interact(row, Id::unique(("usage-agent", a)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let picked = agent == Some(a);
        if picked {
            p.rect_filled(row, CornerRadius::same(5), pal.accent.gamma_multiply(0.16));
        } else if resp.hovered() {
            p.rect_filled(row, CornerRadius::same(5), pal.border.gamma_multiply(0.4));
        }
        if resp.clicked() {
            clicked = Some(a);
        }
        let dim = agent.is_some() && !picked;
        let fg = if dim { pal.muted } else { pal.fg };
        let y = row.top() + 13.0;
        p.text(
            Pos2::new(area.left(), y),
            Align2::LEFT_CENTER,
            a.name(),
            mono(12.5),
            fg,
        );
        let frac = if max_in > 1 {
            input as f32 / max_in as f32
        } else {
            secs as f32 / max_t as f32
        };
        let track = Rect::from_min_size(
            Pos2::new(area.left(), row.top() + 25.0),
            Vec2::new(cols[0] - area.left() - 70.0, 4.0),
        );
        p.rect_filled(track, CornerRadius::same(2), pal.border.gamma_multiply(0.6));
        p.rect_filled(
            Rect::from_min_size(track.min, Vec2::new(track.width() * frac.max(0.01), 4.0)),
            CornerRadius::same(2),
            if dim { pal.muted } else { pal.accent },
        );
        let tokens = |n: u64| {
            if n == 0 {
                "—".to_string()
            } else {
                compact(n)
            }
        };
        for (x, v) in cols
            .iter()
            .zip([tokens(input), tokens(output), hours(secs)])
        {
            p.text(Pos2::new(*x, y), Align2::RIGHT_CENTER, v, mono(12.0), fg);
        }
    }
    let codex_without = s
        .agents
        .iter()
        .any(|&(a, i, o, _)| a == Agent::Codex && i == 0 && o == 0);
    let hint = if codex_without {
        format!("{} · {}", t.agents_hint, t.no_tokens)
    } else {
        t.agents_hint.to_string()
    };
    let g = elided(p.ctx(), &hint, &mono(10.5), pal.muted, area.width());
    p.galley(
        Pos2::new(area.left(), area.bottom() - g.size().y),
        g,
        pal.muted,
    );
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cifras_compactas() {
        assert_eq!(compact(0), "0");
        assert_eq!(compact(999), "999");
        assert_eq!(compact(1234), "1.2K");
        assert_eq!(compact(22_950), "22.9K");
        assert_eq!(compact(402_400_000), "402M");
        assert_eq!(compact(6_675_367_390), "6.6B");
        assert_eq!(grouped(2674, ','), "2,674");
        assert_eq!(grouped(1_234_567, '.'), "1.234.567");
        assert_eq!(grouped(12, '.'), "12");
        assert_eq!(hours(59), "0 min");
        assert_eq!(hours(45 * 60), "45 min");
        assert_eq!(hours(3 * 3600 + 1800), "3.5 h");
        assert_eq!(hours(710_976), "197 h");
    }

    #[test]
    fn fechas() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(
            date(usage::parse_ts("2026-12-10T00:00:00Z").unwrap() / 86_400),
            "2026-12-10"
        );
        assert_eq!(date(11_016), "2000-02-29");
    }
}
