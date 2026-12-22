//! Diagnostica: bordi dei coni d'ombra (umbra + penombra) come linee Gizmo.
//!
//! Perché serve: la shader calcola l'ombra per-pixel e a schermo si vede solo
//! il risultato (un cono più largo, un bordo netto, un pianeta non oscurato).
//! Queste linee ridisegnano gli STESSI bordi con le STESSE formule di
//! `desmos_round_check` (`vendor/bevy_firefly/src/shaders/create_lightmap.wgsl`):
//!
//!   bordo cono (penombra): w_cone(t)  = r + t·r/d
//!   bordo umbra:           w_umbra(t) = max(r − t·(r_sun − r)/d, 0)
//!
//! con `t` misurata dal CENTRO del corpo lungo l'asse stella→corpo e
//! `r_sun = raggio stella × core_radius_factor` (il disco solare). Se il cono
//! che si vede a schermo non tocca queste linee, il problema sta nei DATI
//! (raggi, distanze, core_radius_factor) o nei gate della shader (stencil,
//! z-sorting, binning) — non nella formula.
//!
//! Le linee descrivono la **v2**: con `ShadowAlgo::v2 = false` la shader usa la
//! v1 e le linee NON corrispondono (voluto: il confronto ha senso a v2 attiva).
//!
//! Colori: umbra rossa, bordo del cono gialla. Sul punto di chiusura
//! dell'umbra (`t = r·d/(r_sun − r)`, il `P_intersect` del calcolatore) c'è
//! una croce: se la croce sta dove il nucleo buio si spegne, geometria e
//! shader concordano.

use bevy::prelude::*;

use crate::components::celestial::CelestialBody;
use crate::components::lighting::StarLightSettings;

/// Lunghezza diagnostica del cono disegnato (unità mondo). La shader non ha
/// una fine (il cono arriva al bordo dello schermo): qui serve un riferimento
/// fisso per confrontare le pendenze.
const GIZMO_CONE_LENGTH: f32 = 3000.0;
/// Corpi più piccoli non proiettano ombra (mirror del gate della shader, che
/// richiede `radius > 0`).
const GIZMO_MIN_RADIUS: f32 = 2.0;

fn umbra_color() -> Color {
    Color::srgb(1.0, 0.25, 0.2)
}

fn cone_color() -> Color {
    Color::srgb(1.0, 0.85, 0.25)
}

/// Toggle del pannello Impostazioni (sezione OMBRE).
#[derive(Resource, Default)]
pub struct ShadowGizmos {
    pub show: bool,
}

pub struct ShadowGizmoPlugin;

impl Plugin for ShadowGizmoPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ShadowGizmos>()
            .add_systems(Update, draw_shadow_cone_borders);
    }
}

/// Semilarghezza dei due bordi a distanza `t` dal centro del corpo: è la
/// trascrizione 1:1 delle due righe della shader. Funzione pura, così un test
/// può bloccarla; il sistema che la usa ha UNA sola query (nessun B0001).
pub(crate) fn cone_half_widths(r_body: f32, r_sun: f32, d: f32, t: f32) -> (f32, f32) {
    if d <= 0.0 {
        return (0.0, r_body);
    }
    let w_cone = r_body + t * r_body / d;
    let w_umbra = if r_sun > r_body {
        // UMBRA = TANGENTE INTERNA al corpo, non una secante che parte dal
        // terminatore. La retta attuale `r − t(r_sun−r)/d` cominciava a
        // (t=0, b=r) — il punto in cui il terminatore tocca il lembo — e
        // passava DENTRO il disco fino a uscirne a t ≈ 2r²/t_close: sul bordo
        // antialiasato (copertura < 1) quella fascia diventava una scheggia
        // nera che mordeva il lembo illuminato.
        // Geometria vera: l'apice è a `t_close = r·d/(r_sun − r)` dietro il
        // centro; la tangente lo unisce a un punto sul cerchio a
        //   t_tan = r² / t_close          (Beta: 40.3 unità; Rocky: 15.9)
        // con semilarghezza r·√(1 − (r/t_close)²) e pendenza r/√(t_close² − r²).
        // Per t < t_tan il corpo è ancora davanti al sole: nessuna umbra.
        let t_close = r_body * d / (r_sun - r_body);
        let t_tan = r_body * r_body / t_close;
        if t >= t_close {
            0.0
        } else if t < t_tan {
            // Sotto la tangenza il bordo interno dell'ombra e' la silhouette
            // del corpo (b = sqrt(r^2 - t^2)): l'ombra resta AGGANCIATA al
            // lembo dal terminatore fino al punto di tangenza, e li' si
            // innesta nel cono tangente.
            (r_body * r_body - t * t).max(0.0).sqrt()
        } else {
            let denom = (t_close * t_close - r_body * r_body).sqrt();
            (t_close - t) * r_body / denom
        }
    } else {
        // Sole più piccolo del corpo: l'umbra diverge (formula invariata).
        (r_body - t * (r_sun - r_body) / d).max(0.0)
    };
    (w_umbra, w_cone)
}

/// Distanza (dal centro del corpo) in cui l'umbra si chiude, se il disco
/// solare è più grande del corpo. `None` = umbra divergente (sole più piccolo).
pub(crate) fn umbra_closing_distance(r_body: f32, r_sun: f32, d: f32) -> Option<f32> {
    if r_sun > r_body && d > 0.0 {
        Some(r_body * d / (r_sun - r_body))
    } else {
        None
    }
}

/// Segmenti (mondo) da disegnare per il cono di un corpo:
/// `(gialli = bordo cono/penombra, rossi = bordo umbra + croce)`.
///
/// È l'UNICA fonte della geometria: la usa il gizmo nel gioco e la usa il test
/// della replica CPU (`render_cpu.rs`), così le linee coincidono per costruzione.
pub(crate) fn cone_gizmo_segments(
    center: Vec2,
    body_radius: f32,
    star_pos: Vec2,
    r_sun: f32,
    length: f32,
) -> (Vec<(Vec2, Vec2)>, Vec<(Vec2, Vec2)>) {
    let mut gialli: Vec<(Vec2, Vec2)> = Vec::new();
    let mut rossi: Vec<(Vec2, Vec2)> = Vec::new();
    let to_body = center - star_pos;
    let d = to_body.length();
    if d <= body_radius {
        return (gialli, rossi);
    }
    let axis = to_body / d;
    let perp = Vec2::new(-axis.y, axis.x);

    // Punti di TANGENZA (formula del calcolatore: o = asin(r/d)).
    let sin_o = (body_radius / d).clamp(-1.0, 1.0);
    let cos_o = (1.0 - sin_o * sin_o).max(0.0).sqrt();
    let tang_dist = d * cos_o;
    let along = tang_dist * cos_o;
    let aside = tang_dist * sin_o;
    let tangent_l = star_pos + axis * along + perp * aside;
    let tangent_r = star_pos + axis * along - perp * aside;
    let dir_l = axis * cos_o + perp * sin_o;
    let dir_r = axis * cos_o - perp * sin_o;
    let cone_end_l = tangent_l + dir_l * length;
    let cone_end_r = tangent_r + dir_r * length;
    gialli.push((tangent_l, cone_end_l));
    gialli.push((tangent_r, cone_end_r));
    gialli.push((cone_end_l, cone_end_r));

    // Umbra: poligono del calcolatore (P_intersect, o_umbra).
    let (umbra_start_l, umbra_start_r, umbra_end_l, umbra_end_r);
    match umbra_closing_distance(body_radius, r_sun, d) {
        Some(tc) => {
            let p_inter = center + axis * tc;
            let o_umbra = ((r_sun - body_radius) / d).clamp(-1.0, 1.0).asin();
            let c = o_umbra.cos();
            let s = o_umbra.sin();
            let d_tweak = tc * c;
            let back = d_tweak * c;
            let aside = d_tweak * s;
            let start_l = p_inter - axis * back + perp * aside;
            let start_r = p_inter - axis * back - perp * aside;
            let dl = (p_inter - start_l).normalize_or_zero();
            let dr = (p_inter - start_r).normalize_or_zero();
            let reach = (length - tc).max(0.0);
            let (end_l, end_r) = if tc < length {
                (p_inter + dl * reach, p_inter + dr * reach)
            } else {
                (start_l, start_r)
            };
            umbra_start_l = start_l;
            umbra_start_r = start_r;
            umbra_end_l = end_l;
            umbra_end_r = end_r;
            rossi.push((start_l, p_inter));
            rossi.push((start_r, p_inter));
            rossi.push((end_l, end_r));
        }
        None => {
            umbra_start_l = tangent_l;
            umbra_start_r = tangent_r;
            umbra_end_l = tangent_l + dir_l * length;
            umbra_end_r = tangent_r + dir_r * length;
            rossi.push((umbra_start_l, umbra_end_l));
            rossi.push((umbra_start_r, umbra_end_r));
        }
    }

    let t_cross = umbra_closing_distance(body_radius, r_sun, d)
        .filter(|c| *c < length)
        .unwrap_or(length);
    let (w_umbra_end, _) = cone_half_widths(body_radius, r_sun, d, t_cross);
    let u_end_l = center + axis * t_cross + perp * w_umbra_end;
    let u_end_r = center + axis * t_cross - perp * w_umbra_end;
    rossi.push((umbra_start_l, u_end_l));
    rossi.push((umbra_start_r, u_end_r));
    rossi.push((u_end_l, u_end_r));

    if t_cross < length {
        let p = center + axis * t_cross;
        let half = body_radius * 0.35;
        let dx = perp * half;
        let dy = axis * half;
        rossi.push((p - dx - dy, p + dx + dy));
        rossi.push((p - dx + dy, p + dx - dy));
    }
    (gialli, rossi)
}

fn draw_shadow_cone_borders(
    mut gizmos: Gizmos,
    show: Res<ShadowGizmos>,
    bodies: Query<(&CelestialBody, &GlobalTransform, Option<&StarLightSettings>)>,
) {
    if !show.show {
        return;
    }
    // UNA query per stelle e pianeti: due query che leggono `&CelestialBody`
    // sarebbero lecite (sola lettura), ma una sola mette al riparo dalla
    // classe B0001 se in futuro servisse una scrittura.
    let mut stars: Vec<(Vec2, f32)> = Vec::new();
    for (body, gt, settings) in bodies.iter() {
        if body.luminous {
            let factor = settings.map(|s| s.core_radius_factor).unwrap_or(1.0);
            stars.push((gt.translation().truncate(), body.radius * factor));
        }
    }
    if stars.is_empty() {
        return;
    }

    for (body, gt, _) in bodies.iter() {
        if body.luminous || body.radius < GIZMO_MIN_RADIUS {
            continue;
        }
        let center = gt.translation().truncate();
        for &(star_pos, r_sun) in stars.iter() {
            let (gialli, rossi) =
                cone_gizmo_segments(center, body.radius, star_pos, r_sun, GIZMO_CONE_LENGTH);
            for (a, b) in gialli {
                gizmos.line_2d(a, b, cone_color());
            }
            for (a, b) in rossi {
                gizmos.line_2d(a, b, umbra_color());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// v0.14.222: il bordo interno dell'umbra segue la SILHOUETTE del corpo
    /// (b = √(r²−t²)) dal terminatore (t=0, w=r) fino al punto di tangenza, poi
    /// prosegue come TANGENTE interna al corpo fino all'apice. I due tratti si
    /// innestano con la stessa pendenza (tangente → C1).
    #[test]
    fn umbra_follows_the_limb_until_the_tangent_then_the_line() {
        let (r, r_sun, d) = (120.0_f32, 450.0_f32, 3000.0_f32);
        let (w_umbra0, w_cone0) = cone_half_widths(r, r_sun, d, 0.0);
        assert!((w_umbra0 - r).abs() < 1e-3, "umbra a t=0 deve valere r: {w_umbra0}");
        assert!((w_cone0 - r).abs() < 1e-3, "cono {w_cone0}");

        let t_close = umbra_closing_distance(r, r_sun, d).expect("umbra convergente");
        let t_tan = r * r / t_close;
        assert!((t_tan - 13.2).abs() < 0.01, "t_tan {t_tan}");

        // per t < t_tan: silhouette del corpo
        for &t in &[t_tan * 0.25, t_tan * 0.5, t_tan * 0.9] {
            let (w, _) = cone_half_widths(r, r_sun, d, t);
            let atteso = (r * r - t * t).sqrt();
            assert!((w - atteso).abs() < 1e-3, "t {t}: w {w} != silhouette {atteso}");
        }
        // al punto di tangenza: semilarghezza r·√(1−(r/t_close)²)
        let atteso = r * (1.0 - (r / t_close) * (r / t_close)).sqrt();
        let w_tan = cone_half_widths(r, r_sun, d, t_tan).0;
        assert!((w_tan - atteso).abs() < 1e-3, "w(t_tan) {w_tan}, atteso {atteso}");
        // la retta (t_close,0)–(t_tan,w_tan) è TANGENTE: distanza della retta
        // dal centro == r
        let dirq = (t_close - t_tan).hypot(w_tan);
        let dist_centro = (t_close * w_tan) / dirq;
        assert!((dist_centro - r).abs() < 0.05, "distanza retta-centro {dist_centro}, r {r}");
        // continuità di pendenza al punto di innesto (accordo C1)
        let dw_limb = -t_tan / (r * r - t_tan * t_tan).sqrt();
        let dw_line = -r / (t_close * t_close - r * r).sqrt();
        assert!((dw_limb - dw_line).abs() < 1e-3, "pendenza {dw_limb} vs {dw_line}");
    }

    /// RETTA UMBRA: per t ≥ t_tan la semilarghezza è (t_close−t)·r/√(t_close²−r²),
    /// una retta che si annulla esattamente a t_close.
    #[test]
    fn umbra_is_a_tangent_line_to_the_apex() {
        let (r, r_sun, d) = (120.0_f32, 450.0_f32, 3000.0_f32);
        let t_close = umbra_closing_distance(r, r_sun, d).expect("convergente");
        let pendio = r / (t_close * t_close - r * r).sqrt();
        for &t in &[t_close * 0.2, t_close * 0.5, t_close * 0.9] {
            let (w, _) = cone_half_widths(r, r_sun, d, t);
            let atteso = (t_close - t) * pendio;
            assert!((w - atteso).abs() < 1e-3, "t {t}: w {w} atteso {atteso}");
        }
    }

    /// Le due rette del cono devono essere TANGENTI al corpo, non passare per
    /// l'equatore. La formula del calcolatore (d_listTweak = d·cos(o),
    /// o = asin(r/d)) dà, per ogni punto di partenza:
    ///   - distanza dal centro del corpo == r   (la retta tangente tocca il
    ///     cerchio, quindi il raggio nel punto di tangenza è perpendicolare);
    ///   - distanza dalla stella == √(d² − r²)  (il piede della tangente).
    /// Con il bug v0.14.187 entrambe erano sbagliate: partenza a `center ±
    /// perp*r`, cioè sull'equatore, dove la distanza dalla stella è d e quella
    /// dal centro è r ma la direzione NON è tangente (retta secante).
    #[test]
    fn tangent_points_touch_the_body_and_match_the_desmos_foot() {
        let (r, d) = (120.0_f32, 3000.0_f32);
        let star = Vec2::ZERO;
        let center = Vec2::new(d, 0.0); // corpo sull'asse +X
        let axis = (center - star).normalize();
        let perp = Vec2::new(-axis.y, axis.x);

        let sin_o = (r / d).clamp(-1.0, 1.0);
        let cos_o = (1.0 - sin_o * sin_o).max(0.0).sqrt();
        let tang_dist = d * cos_o;
        let along = tang_dist * cos_o;
        let aside = tang_dist * sin_o;
        let t_l = star + axis * along + perp * aside;
        let t_r = star + axis * along - perp * aside;

        for (name, p) in [("sinistra", t_l), ("destra", t_r)] {
            // 1) distanza dal CENTRO del corpo == r (punto sul cerchio)
            let dist_center = (p - center).length();
            assert!(
                (dist_center - r).abs() < 1e-2,
                "{name}: il punto di partenza deve stare SUL cerchio, \
                 distanza {dist_center} invece di {r}"
            );
            // 2) distanza dalla STELLA == sqrt(d² - r²) (piede della tangente)
            let expected = (d * d - r * r).sqrt();
            let dist_star = (p - star).length();
            assert!(
                (dist_star - expected).abs() < 1e-2,
                "{name}: distanza dalla stella {dist_star}, atteso {expected} \
                 (d·cos(o) del calcolatore)"
            );
            // 3) il raggio nel punto di tangenza è PERPENDICOLARE alla retta:
            //    la retta (dir) deve avere prodotto scalare nullo col raggio.
            let radius_dir = (p - center).normalize();
            let sign = if name == "sinistra" { 1.0 } else { -1.0 };
            let dir = axis * cos_o + perp * (sin_o * sign);
            assert!(
                radius_dir.dot(dir).abs() < 1e-4,
                "{name}: la retta NON è tangente (raggio·dir = {})",
                radius_dir.dot(dir)
            );
        }

        // Controllo del difetto: la partenza sull'EQUATORE non è tangente.
        // All'equatore il raggio è PERPENDICOLARE all'asse, quindi una retta
        // lungo l'asse è perpendicolare al raggio e sembrerebbe tangente: il
        // difetto vero è che il piede è a distanza `d` dalla stella (invece di
        // √(d²−r²)) e la retta da lì tocca il cerchio solo all'equatore, non
        // lungo la direzione di propagazione dell'ombra.
        let equator = center + perp * r;
        let dist_star_equator = (equator - star).length();
        let expected_equator = (d * d + r * r).sqrt();
        let tang_foot = (d * d - r * r).sqrt();
        assert!(
            (dist_star_equator - expected_equator).abs() < 1e-2,
            "l'equatore dista √(d²+r²) = {expected_equator:.1} dalla stella, \
             misurato {dist_star_equator:.1}"
        );
        assert!(
            dist_star_equator > tang_foot + 1.0,
            "il piede della tangente ({tang_foot:.1}) è più VICINO alla stella \
             dell'equatore ({dist_star_equator:.1}): partire dall'equatore \
             sposta la base del cono di oltre 4 unità (d·(1-cos o))"
        );
    }

    /// La retta rossa deve essere TANGENTE al pianeta: nel punto di partenza
    /// il raggio è perpendicolare alla retta, e la retta passa per
    /// P_intersect. È esattamente la proprietà che l'utente chiede guardando
    /// lo schermo ("tangente sia alla stella che al pianeta").
    #[test]
    fn umbra_line_is_tangent_to_the_body_and_passes_through_p_intersect() {
        let (r, d, r_sun) = (120.0_f32, 3000.0_f32, 450.0_f32);
        let center = Vec2::new(d, 0.0);
        let axis = Vec2::X;
        let perp = Vec2::Y;

        let tc = r * d / (r_sun - r);
        let p_inter = center + axis * tc;
        let o_umbra = ((r_sun - r) / d).asin();
        let (cos_o, sin_o) = (o_umbra.cos(), o_umbra.sin());
        let d_tweak = tc * cos_o;
        let back = d_tweak * cos_o;
        let aside = d_tweak * sin_o;

        let starts = [
            p_inter - axis * back + perp * aside,
            p_inter - axis * back - perp * aside,
        ];

        for (i, s) in starts.iter().enumerate() {
            // 1) il vertice sta sul cerchio del corpo
            let dist = (*s - center).length();
            assert!(
                (dist - r).abs() < 0.05,
                "vertice {i}: distanza dal centro {dist:.3}, deve essere r = {r}"
            );
            // 2) la retta vertice->P_intersect è TANGENTE: il raggio nel punto
            //    è perpendicolare alla direzione della retta
            let dir = (p_inter - *s).normalize();
            let radius_dir = (*s - center).normalize();
            assert!(
                radius_dir.dot(dir).abs() < 1e-3,
                "vertice {i}: raggio·direzione = {:.4}, la retta NON è tangente",
                radius_dir.dot(dir)
            );
        }
    }

    /// Le RETTE ROSSE dell'umbra: costruite come il poligono del calcolatore,
    /// a partire da P_intersect. L'estremo vicino deve stare ESATTAMENTE sulla
    /// superficie del pianeta (distanza dal centro = r): è ciò che vede
    /// l'utente ("tangenti anche al pianeta").
    /// Bug v0.14.187: partivano dal piede della tangente del CORPO, famiglia
    /// con pendenza r/d, e le rosse finivano staccate dal disco.
    #[test]
    fn umbra_lines_start_on_the_planet_surface() {
        let (r, d, r_sun) = (120.0_f32, 3000.0_f32, 450.0_f32);
        let star = Vec2::ZERO;
        let center = Vec2::new(d, 0.0);
        let axis = (center - star).normalize();
        let perp = Vec2::new(-axis.y, axis.x);

        let k = ((r_sun - r) / d).clamp(-1.0, 1.0);
        let root = (1.0 - k * k).max(0.0).sqrt();
        let tc = r * d / (r_sun - r); // P_intersect dal centro del corpo
        let p_inter = center + axis * tc;
        let d_tweak = tc * root;
        let back = d_tweak * root;
        let aside = d_tweak * k.abs();
        let s_l = p_inter - axis * back + perp * aside;
        let s_r = p_inter - axis * back - perp * aside;

        for (name, p) in [("sinistra", s_l), ("destra", s_r)] {
            // 1) il punto di partenza sta SULLA SUPERFICIE del pianeta
            let dist_center = (p - center).length();
            assert!(
                (dist_center - r).abs() < 0.5,
                "{name}: la linea rossa parte a {dist_center:.1} dal centro, \
                 deve partire sulla superficie (r = {r})"
            );
            // 2) la linea non deve attraversare il disco: il punto più vicino
            //    della retta al centro è il punto di partenza stesso (o più
            //    lontano), quindi distanza minima >= r - tolleranza.
            let dir = (p_inter - p).normalize();
            let to_center = center - p;
            let along = to_center.dot(dir).max(0.0);
            let closest = p + dir * along;
            let min_dist = (closest - center).length();
            assert!(
                min_dist > r - 1.0,
                "{name}: la linea rossa entra nel disco (distanza minima \
                 {min_dist:.1} < r = {r})"
            );
        }
    }

    /// L'umbra si chiude esattamente dove la formula del calcolatore mette
    /// `P_intersect`: t = r·d/(r_sun − r).
    #[test]
    fn umbra_closes_at_the_desmos_intersection_point() {
        let t = umbra_closing_distance(120.0, 450.0, 3000.0).expect("umbra convergente");
        assert!((t - 1090.909).abs() < 0.01, "t {t} (atteso 1090.9)");
        let (w_umbra, _) = cone_half_widths(120.0, 450.0, 3000.0, t);
        assert!(w_umbra < 1e-3, "umbra non chiusa: {w_umbra}");
    }

    /// Con un sole più piccolo del corpo l'umbra NON si chiude: il cono resta
    /// pieno e il caso non deve produrre una croce a distanza negativa.
    #[test]
    fn small_sun_keeps_the_umbra_open() {
        assert!(umbra_closing_distance(200.0, 60.0, 3000.0).is_none());
        let (w_umbra, w_cone) = cone_half_widths(200.0, 60.0, 3000.0, 1000.0);
        assert!(w_umbra > 200.0, "umbra deve divergere, got {w_umbra}");
        assert!(w_cone > w_umbra, "il cono deve contenere l'umbra");
    }
}
