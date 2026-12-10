//! Puntos de «trabajando» de las insignias de agente, animados por Core Animation.
//!
//! Con un agente trabajando, egui repintaba la ventana entera 20 veces por segundo (4 sin el
//! foco) solo para mover los ocho puntos de su insignia: con la ventana al frente y el agente
//! en otra pestaña eran 22 cuadros/s y 3,5 % de CPU (medido con `COLIBRI_FOCUSED`). Ahora
//! cada anillo es un `CAReplicatorLayer` en una capa encima de la de Metal: un punto con una
//! animación de opacidad, repetido ocho veces con un giro y un retraso de 1/8 de vuelta. La
//! anima el servidor de ventanas, así que la app no repinta nada mientras gira.
//!
//! egui sigue pintando los puntos (como antes, con su refresco) cuando la capa no quedaría
//! igual: la insignia se mueve (pestañas que se deslizan o se arrastran), está recortada o a
//! medio fundido, algo la tapa (menús, listas, ayudas, cuadros con el fondo oscurecido), hay
//! una captura pendiente (sale de la textura de Metal, donde la capa no está) o es la primera
//! pasada en ese sitio. Los dos pintan la misma curva de brillo (`dot_alpha`) con el mismo
//! reloj (`clock`), así que el relevo no se nota.
//!
//! Flujo por pasada: `begin` (antes de la pasada), `claim` en cada insignia (apunta dónde está
//! y dice si sus puntos los pone la capa), `cover` en lo que se pinte encima de las insignias
//! sin un `egui::Area`, y `Overlay::after` (después) decide con `plan` y toca las capas.

use std::collections::{HashMap, HashSet};
use std::f64::consts::TAU;

use egui::{Color32, Context, Id, Order, Pos2, Rect, Vec2};
use objc2::rc::Retained;
use objc2_app_kit::NSView;
use objc2_core_graphics::CGColor;
use objc2_foundation::{NSArray, NSNumber, NSPoint, NSRect, NSSize, ns_string};
use objc2_quartz_core::{
    CAAutoresizingMask, CACurrentMediaTime, CAFrameRateRange, CAKeyframeAnimation, CALayer,
    CAMediaTiming, CAReplicatorLayer, CATransaction, CATransform3D,
};

/// Distancia de los puntos al centro de la insignia, en radios de la insignia.
pub const RING: f32 = 0.62;
/// Radio de cada punto, en radios de la insignia.
pub const DOT: f32 = 0.18;

/// Reloj del giro: el de Core Animation (`CACurrentMediaTime`), para que los puntos que pinta
/// egui y los de la capa vayan en la misma fase.
pub fn clock() -> f64 {
    CACurrentMediaTime()
}

/// Una insignia de «trabajando» de esta pasada.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    /// Centro de la insignia, en puntos (los de egui son los de la vista).
    pub center: Pos2,
    /// Radio de la insignia.
    pub radius: f32,
    /// Color de los puntos.
    pub ink: Color32,
    /// Segundos por vuelta (`ring_period`).
    pub period: f64,
}

/// Sitio de una insignia (a octavos de punto): si cambia, la insignia se movió.
type Key = (i32, i32, i32);

impl Spot {
    fn key(&self) -> Key {
        let q = |v: f32| (v * 8.0).round() as i32;
        (q(self.center.x), q(self.center.y), q(self.radius))
    }

    /// El disco de la insignia (`badged_icon` lo pinta un punto más ancho que su radio).
    fn rect(&self) -> Rect {
        Rect::from_center_size(self.center, Vec2::splat(2.0 * (self.radius + 1.0)))
    }
}

/// Lo que apuntan las insignias en una pasada (en la memoria de egui de la ventana).
#[derive(Clone, Default)]
struct Pass {
    /// `cumulative_pass_nr` de la pasada: lo de una pasada descartada no cuenta.
    nr: u64,
    /// Insignias cuyos puntos podría poner la capa.
    spots: Vec<Spot>,
    /// Lo pintado encima de las insignias fuera de un `egui::Area` (`cover`).
    covers: Vec<Rect>,
    /// Algún anillo lo pintó egui: hace falta su refresco (`tick_for`).
    egui: bool,
}

/// Lo que la ventana guarda entre pasadas. Solo existe con capa de anillos (`Overlay`): sin
/// ella, egui lo pinta todo.
#[derive(Clone, Default)]
struct Shared {
    /// Insignias cuyos puntos pone la capa desde la última pasada.
    live: HashSet<Key>,
    /// Esta pasada acaba en una captura.
    capturing: bool,
}

fn pass_id() -> Id {
    Id::unique("colibri-ring-pass")
}

fn shared_id() -> Id {
    Id::unique("colibri-ring")
}

/// La lista de la pasada en curso (la de otra pasada se vacía antes).
fn with_pass<R>(ctx: &Context, f: impl FnOnce(&mut Pass) -> R) -> R {
    let nr = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let pass = d.get_temp_mut_or_default::<Pass>(pass_id());
        if pass.nr != nr {
            *pass = Pass {
                nr,
                ..Pass::default()
            };
        }
        f(pass)
    })
}

/// Apunta la insignia con centro `center` y radio `radius`, y dice si sus puntos los pone la
/// capa en esta pasada; si no (devuelve `false`), los tiene que pintar quien llama. La capa
/// solo se queda con una insignia pintada en el fondo (`Order::Background`), entera dentro
/// de su recorte, sin fundido y sin captura pendiente, y que en la pasada anterior ya estaba
/// en el mismo sitio sin nada encima (`plan`).
pub fn claim(p: &egui::Painter, center: Pos2, radius: f32, ink: Color32, period: f64) -> bool {
    let ctx = p.ctx();
    let spot = Spot {
        center,
        radius,
        ink,
        period,
    };
    let shared = ctx.data(|d| d.get_temp::<Shared>(shared_id()));
    let eligible = shared.as_ref().is_some_and(|s| !s.capturing)
        && p.layer_id().order == Order::Background
        && p.is_visible()
        && p.opacity() >= 1.0
        && p.clip_rect().contains_rect(spot.rect());
    let live = eligible && shared.is_some_and(|s| s.live.contains(&spot.key()));
    with_pass(ctx, |pass| {
        if eligible {
            pass.spots.push(spot);
        }
        pass.egui |= !live;
    });
    live
}

/// Antes de cada pasada de egui de una ventana con capa de anillos.
pub fn begin(ctx: &Context, capturing: bool) {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Shared>(shared_id()).capturing = capturing);
}

/// Algo se pinta encima de las insignias en `rect` fuera de un `egui::Area` (una capa de
/// `layer_painter`, como el fondo oscurecido de los cuadros o la pestaña que se arrastra):
/// ahí los puntos los pinta egui, debajo. Lo que va en un `Area` (menús, listas, ayudas) ya
/// se ve solo.
pub fn cover(ctx: &Context, rect: Rect) {
    with_pass(ctx, |pass| pass.covers.push(rect));
}

/// Si en esta pasada egui pintó algún anillo (y necesita su refresco).
pub fn painted_by_egui(ctx: &Context) -> bool {
    with_pass(ctx, |pass| pass.egui)
}

/// Qué insignias anima la capa tras esta pasada: las que ya estaban en el mismo sitio en la
/// pasada anterior (`seen`; una que se mueve la sigue pintando egui, que va en el mismo
/// cuadro que lo demás) y que nada tapa.
fn plan(seen: &HashSet<Key>, spots: &[Spot], covered: impl Fn(Rect) -> bool) -> Vec<Spot> {
    let mut taken = HashSet::new();
    spots
        .iter()
        .filter(|s| seen.contains(&s.key()) && !covered(s.rect()) && taken.insert(s.key()))
        .copied()
        .collect()
}

/// Rectángulos de lo que egui pinta encima del fondo en un `egui::Area` a la vista.
pub fn areas_above(ctx: &Context) -> Vec<Rect> {
    ctx.memory(|m| {
        m.areas()
            .visible_layer_ids()
            .into_iter()
            .filter(|l| l.order > Order::Background)
            .filter_map(|l| m.area_rect(l.id))
            .collect()
    })
}

/// Tras la pasada: qué insignias anima la capa (`plan`) y si hace falta otra pasada, porque
/// una que animaba la capa (y que egui no pintó en esta) ya no puede.
fn decide(ctx: &Context, seen: &mut HashSet<Key>) -> (Vec<Spot>, bool) {
    // La pasada que acaba de terminar (el contador sube al final de cada una).
    let last = ctx.cumulative_pass_nr().wrapping_sub(1);
    let pass = ctx
        .data(|d| d.get_temp::<Pass>(pass_id()))
        .filter(|p| p.nr == last)
        .unwrap_or_default();
    let mut covers = pass.covers;
    covers.extend(areas_above(ctx));
    let shown = plan(seen, &pass.spots, |r| {
        covers.iter().any(|c| c.intersects(r))
    });
    *seen = pass.spots.iter().map(Spot::key).collect();
    let live: HashSet<Key> = shown.iter().map(Spot::key).collect();
    let lost = ctx.data_mut(|d| {
        let shared = d.get_temp_mut_or_default::<Shared>(shared_id());
        let lost = pass
            .spots
            .iter()
            .any(|s| shared.live.contains(&s.key()) && !live.contains(&s.key()));
        shared.live = live;
        lost
    });
    (shown, lost)
}

/// Fotogramas clave (momento de la vuelta y brillo) de un punto: la curva de `dot_alpha`,
/// que es lineal a trozos. Encendido del todo con la cabeza encima, se apaga a medida que se
/// aleja hasta que el de detrás lo alcanza (`n / (n + 1)` de vuelta) y vuelve a encenderse
/// mientras ella llega.
fn keyframes() -> ([f64; 3], [f32; 3]) {
    let n = crate::BADGE_DOTS as f64;
    let times = [0.0, n / (n + 1.0), 1.0];
    let alpha = |t: f64| crate::dot_alpha(0, crate::BADGE_DOTS, (TAU * t) as f32);
    (times, [alpha(0.0), alpha(times[1]), 1.0])
}

/// Cuadros por segundo que pide la animación: los que pintaba egui (20 con la ventana al
/// frente; con el foco en otra app, la mitad). Sin pedirlo, el servidor de ventanas la
/// movería a la frecuencia de la pantalla (hasta 120 Hz en una ProMotion).
fn frame_rate(period: f64) -> CAFrameRateRange {
    let fps = (20.0 / period) as f32;
    CAFrameRateRange {
        minimum: fps / 2.0,
        maximum: fps * 1.5,
        preferred: fps,
    }
}

/// Un anillo: el punto que se repite y lo que tiene puesto.
struct Ring {
    layer: Retained<CAReplicatorLayer>,
    dot: Retained<CALayer>,
    ink: Color32,
    period: f64,
}

impl Ring {
    /// `zoom`: puntos de la vista por punto de egui (`Context::zoom_factor`).
    fn new(s: &Spot, scale: f64, zoom: f64) -> Self {
        let r = f64::from(s.radius) * zoom;
        let layer = CAReplicatorLayer::new();
        layer.setBounds(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(2.0 * r, 2.0 * r),
        ));
        layer.setPosition(NSPoint::new(
            f64::from(s.center.x) * zoom,
            f64::from(s.center.y) * zoom,
        ));
        layer.setInstanceCount(crate::BADGE_DOTS as isize);
        // Cada copia, 1/8 de vuelta más allá: con la y hacia abajo, en el sentido de las
        // agujas del reloj, como `badged_icon`.
        layer.setInstanceTransform(CATransform3D::new_rotation(
            TAU / crate::BADGE_DOTS as f64,
            0.0,
            0.0,
            1.0,
        ));
        let d = r * f64::from(DOT);
        let dot = CALayer::new();
        dot.setBounds(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(2.0 * d, 2.0 * d),
        ));
        // A la derecha del centro: el punto 0 de `badged_icon` (ángulo 0).
        dot.setPosition(NSPoint::new(r + r * f64::from(RING), r));
        dot.setCornerRadius(d);
        dot.setContentsScale(scale);
        layer.addSublayer(&dot);
        let ring = Self {
            layer,
            dot,
            ink: s.ink,
            period: s.period,
        };
        ring.paint();
        ring
    }

    /// El color de los puntos (`Color32` es sRGB, como la capa de Metal).
    fn paint(&self) {
        let [r, g, b, a] = self
            .ink
            .to_srgba_unmultiplied()
            .map(|c| f64::from(c) / 255.0);
        self.dot
            .setBackgroundColor(Some(&CGColor::new_srgb(r, g, b, a)));
    }

    /// La animación del brillo. Empieza una vuelta antes del último múltiplo de la vuelta en
    /// el reloj (`clock`): así va en la fase de `ring_angle` y, al ponerla, todas las copias
    /// (la última va 7/8 de vuelta por detrás) ya están en marcha.
    fn animate(&self) {
        let n = crate::BADGE_DOTS as f64;
        self.layer.setInstanceDelay(self.period / n);
        let (times, values) = keyframes();
        let values: Vec<Retained<NSNumber>> = values.map(NSNumber::new_f32).to_vec();
        let values = NSArray::from_retained_slice(&values);
        let times: Vec<Retained<NSNumber>> = times.map(NSNumber::new_f64).to_vec();
        let anim = CAKeyframeAnimation::animationWithKeyPath(Some(ns_string!("opacity")));
        // SAFETY: la opacidad se anima con números (`NSNumber`), que es lo que lleva.
        unsafe {
            anim.setValues(Some(&Retained::cast_unchecked::<NSArray>(values)));
        }
        anim.setKeyTimes(Some(&NSArray::from_retained_slice(&times)));
        anim.setDuration(self.period);
        anim.setRepeatCount(f32::INFINITY);
        let now = clock();
        let start = now - now.rem_euclid(self.period) - self.period;
        anim.setBeginTime(self.dot.convertTime_fromLayer(start, None));
        anim.setPreferredFrameRateRange(frame_rate(self.period));
        self.dot
            .addAnimation_forKey(&anim, Some(ns_string!("ring")));
    }

    fn update(&mut self, s: &Spot) {
        if self.ink != s.ink {
            self.ink = s.ink;
            self.paint();
        }
        if self.period != s.period {
            self.period = s.period;
            self.animate();
        }
    }
}

/// Los anillos de una ventana: una capa encima de la de Metal con un anillo por insignia que
/// anima Core Animation.
pub struct Overlay {
    layer: Retained<CALayer>,
    rings: HashMap<Key, Ring>,
    /// Insignias de la última pasada que podía animar la capa (`plan`).
    seen: HashSet<Key>,
    /// `zoom_factor` de egui con que se pusieron los anillos.
    zoom: f32,
}

impl Overlay {
    /// Pone la capa encima de la de Metal de `view` (que ya tiene capa: `Painter::new`).
    pub fn new(view: &NSView) -> Option<Self> {
        let root = view.layer()?;
        let layer = CALayer::new();
        layer.setFrame(root.bounds());
        layer.setAutoresizingMask(
            CAAutoresizingMask::LayerWidthSizable | CAAutoresizingMask::LayerHeightSizable,
        );
        // Encima de la de Metal aunque `Painter::shrink` la vuelva a añadir (al final).
        layer.setZPosition(1.0);
        // Con la y hacia abajo, como egui (la vista de winit ya está volteada).
        layer.setGeometryFlipped(!view.isFlipped());
        root.addSublayer(&layer);
        Some(Self {
            layer,
            rings: HashMap::new(),
            seen: HashSet::new(),
            zoom: 1.0,
        })
    }

    /// Antes de la pasada de egui. `capturing`: la pasada acaba en una captura.
    pub fn before(&self, ctx: &Context, capturing: bool) {
        begin(ctx, capturing);
    }

    /// Después de la pasada de egui: pone, mueve o quita los anillos. Devuelve si hace falta
    /// otra pasada (para que egui pinte los puntos que la capa ya no puede).
    pub fn after(&mut self, ctx: &Context, scale: f64) -> bool {
        let (shown, lost) = decide(ctx, &mut self.seen);
        // Con otro zoom, los anillos puestos están en otro sitio de la vista: de nuevo.
        let zoom = ctx.zoom_factor();
        let mut keep: HashSet<Key> = shown.iter().map(Spot::key).collect();
        if zoom != self.zoom {
            self.zoom = zoom;
            keep.clear();
        }
        let changed = self.rings.keys().any(|k| !keep.contains(k))
            || shown.iter().any(|s| {
                self.rings
                    .get(&s.key())
                    .is_none_or(|r| r.ink != s.ink || r.period != s.period)
            });
        if changed {
            // Sin las animaciones implícitas de Core Animation (un cuarto de segundo).
            CATransaction::begin();
            CATransaction::setDisableActions(true);
            self.rings.retain(|k, ring| {
                let stays = keep.contains(k);
                if !stays {
                    ring.layer.removeFromSuperlayer();
                }
                stays
            });
            for s in &shown {
                match self.rings.get_mut(&s.key()) {
                    Some(ring) => ring.update(s),
                    None => {
                        let ring = Ring::new(s, scale, f64::from(zoom));
                        self.layer.addSublayer(&ring.layer);
                        ring.animate();
                        self.rings.insert(s.key(), ring);
                    }
                }
            }
            CATransaction::commit();
            if crate::debug::fps_enabled() {
                eprintln!("anillos con Core Animation: {}", self.rings.len());
            }
        }
        lost
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        self.layer.removeFromSuperlayer();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;
    use std::f32::consts::TAU;

    /// Core Animation pinta en cada punto y en cada momento el mismo brillo que `dot_alpha`:
    /// la animación de un punto, repetida con un retraso de 1/8 de vuelta por punto
    /// (`instanceDelay`), interpolada en línea recta entre sus fotogramas clave.
    #[test]
    fn los_fotogramas_clave_dan_el_brillo_de_dot_alpha() {
        let (times, values) = keyframes();
        let at = |b: f64| -> f32 {
            let i = times
                .windows(2)
                .position(|w| b >= w[0] && b <= w[1])
                .expect("la vuelta entera tiene fotogramas");
            let f = ((b - times[i]) / (times[i + 1] - times[i])) as f32;
            values[i] + (values[i + 1] - values[i]) * f
        };
        let n = crate::BADGE_DOTS;
        for step in 0..720 {
            let head = TAU * step as f32 / 720.0;
            for k in 0..n {
                let behind = (f64::from(head / TAU) - k as f64 / n as f64).rem_euclid(1.0);
                let want = crate::dot_alpha(k, n, head);
                assert!(
                    (at(behind) - want).abs() < 1e-3,
                    "punto {k}, cabeza {head}: {} en vez de {want}",
                    at(behind)
                );
            }
        }
    }

    /// Core Animation se queda con un anillo cuando lleva dos pasadas en el mismo sitio y
    /// nada lo tapa; si se mueve o algo lo tapa, vuelve a pintarlo egui.
    #[test]
    fn el_anillo_pasa_a_core_animation_quieto_y_a_la_vista() {
        let s = Spot {
            center: pos2(20.0, 15.0),
            radius: 4.4,
            ink: Color32::WHITE,
            period: 1.0,
        };
        let nothing = |_: Rect| false;
        let mut seen = HashSet::new();
        assert!(plan(&seen, &[s], nothing).is_empty());
        seen.insert(s.key());
        assert_eq!(plan(&seen, &[s], nothing), vec![s]);
        let moved = Spot {
            center: pos2(21.0, 15.0),
            ..s
        };
        assert!(plan(&seen, &[moved], nothing).is_empty());
        let menu =
            |r: Rect| r.intersects(Rect::from_min_size(pos2(18.0, 10.0), [40.0, 40.0].into()));
        assert!(plan(&seen, &[s], menu).is_empty());
    }

    /// Una pasada de egui en la que la insignia se dibuja con `claim`.
    fn pass(ctx: &Context, capturing: bool, paint: impl Fn(&egui::Painter) -> bool) -> bool {
        begin(ctx, capturing);
        let mut got = false;
        ctx.run_ui(egui::RawInput::default(), |ui| got = paint(ui.painter()))
            .drop_without_applying_deltas();
        got
    }

    /// La insignia solo deja sus puntos a Core Animation entera, sin fundido y sin una
    /// captura pendiente (sale de la textura de Metal, donde la capa no está), y a partir de
    /// la segunda pasada en el mismo sitio. Mientras, los pinta egui.
    #[test]
    fn la_insignia_solo_cede_los_puntos_si_se_ve_entera() {
        let ctx = Context::default();
        let center = pos2(60.0, 40.0);
        let badge = |p: &egui::Painter| claim(p, center, 4.4, Color32::WHITE, 1.0);
        let mut seen = HashSet::new();
        assert!(!pass(&ctx, false, badge));
        assert!(decide(&ctx, &mut seen).0.is_empty());
        assert!(!pass(&ctx, false, badge));
        assert_eq!(decide(&ctx, &mut seen).0.len(), 1);
        assert!(pass(&ctx, false, badge));
        assert_eq!(decide(&ctx, &mut seen).0.len(), 1);

        // Recortada (una pestaña que nace o tapada a medias por la activa): egui.
        let clipped = |p: &egui::Painter| {
            let p = p.with_clip_rect(Rect::from_min_max(pos2(0.0, 0.0), pos2(62.0, 100.0)));
            claim(&p, center, 4.4, Color32::WHITE, 1.0)
        };
        assert!(!pass(&ctx, false, clipped));
        assert!(decide(&ctx, &mut seen).0.is_empty());

        // A medio fundido: egui.
        for _ in 0..2 {
            let fading = |p: &egui::Painter| {
                let mut p = p.clone();
                p.multiply_opacity(0.5);
                claim(&p, center, 4.4, Color32::WHITE, 1.0)
            };
            assert!(!pass(&ctx, false, fading));
            decide(&ctx, &mut seen);
        }

        // Con una captura pendiente: egui, aunque llevara pasadas quieta.
        for _ in 0..2 {
            pass(&ctx, false, badge);
            decide(&ctx, &mut seen);
        }
        assert!(pass(&ctx, false, badge));
        decide(&ctx, &mut seen);
        assert!(!pass(&ctx, true, badge));
        let (shown, lost) = decide(&ctx, &mut seen);
        assert!(shown.is_empty());
        // La pasada ya pintó los puntos con egui: no hace falta otra.
        assert!(!lost);
    }

    /// Si algo tapa una insignia que ya era de Core Animation (un menú que se abre encima),
    /// la capa se quita y hace falta otra pasada para que egui pinte los puntos debajo.
    #[test]
    fn si_algo_tapa_el_anillo_vuelve_egui_en_la_pasada_siguiente() {
        let ctx = Context::default();
        let center = pos2(60.0, 40.0);
        let badge = |p: &egui::Painter| claim(p, center, 4.4, Color32::WHITE, 1.0);
        let mut seen = HashSet::new();
        for _ in 0..2 {
            pass(&ctx, false, badge);
            decide(&ctx, &mut seen);
        }
        let covered = |p: &egui::Painter| {
            let live = claim(p, center, 4.4, Color32::WHITE, 1.0);
            cover(p.ctx(), Rect::from_center_size(center, [30.0, 30.0].into()));
            live
        };
        assert!(pass(&ctx, false, covered));
        let (shown, lost) = decide(&ctx, &mut seen);
        assert!(shown.is_empty());
        assert!(lost);
        // La siguiente la pinta egui, y pide su refresco (se pregunta al final de `ui()`).
        assert!(pass(&ctx, false, |p| !covered(p) && painted_by_egui(p.ctx())));
    }
}
